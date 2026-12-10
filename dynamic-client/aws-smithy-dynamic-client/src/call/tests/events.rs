/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::event_sender;
use super::object;
use super::streaming::{collect, OneShot};
use crate::call::EventSender;
use crate::config::{BehaviorVersion, Config};
use crate::DynamicClient;
use aws_smithy_async::test_util::instant_time_and_sleep;
use aws_smithy_eventstream::frame::{
    read_message_from, write_message_to, DecodedFrame, MessageFrameDecoder,
};
use aws_smithy_http_client::test_util::{capture_request, infallible_client_fn};
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_runtime_api::shared::IntoShared;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use aws_smithy_types::{DateTime, DocumentV2, Number};
use bytes::{Buf, Bytes, BytesMut};
use http_body_util::BodyExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const TOPICS: &str = "example.events#Topics";

// Returns a client for `service` of the events test model, with `config` layered over the test
// config.
fn topics_client(service: &str, config: crate::config::Builder) -> DynamicClient {
    let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
    DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/events.json"))
        .service(ShapeId::new(service).unwrap())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .endpoint_url("https://example.com")
                .sleep_impl(sleep),
        )
        .config(config)
        .build()
        .unwrap()
}

// Returns a client for the `Topics` service. Each response has `status`, an `x-tag` header, and
// a one-shot body of `body`. Polling a body sets the returned flag.
fn responding_client(status: u16, body: Vec<u8>) -> (DynamicClient, Arc<AtomicBool>) {
    let polled = Arc::new(AtomicBool::new(false));
    let flag = polled.clone();
    let http_client = infallible_client_fn(move |_| {
        let body = SdkBody::from_body_1_x(OneShot {
            data: Some(Bytes::from(body.clone())),
            polled: flag.clone(),
        });
        http::Response::builder()
            .status(status)
            .header("x-tag", "blue")
            .header("content-type", "application/vnd.amazon.eventstream")
            .body(body)
            .unwrap()
    });
    let client = topics_client(TOPICS, Config::builder().http_client(http_client));
    (client, polled)
}

fn string(value: &'static str) -> HeaderValue {
    HeaderValue::String(value.into())
}

fn event(event_type: &'static str, content_type: &'static str, payload: &'static [u8]) -> Message {
    Message::new(Bytes::from_static(payload))
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string(event_type)))
        .add_header(Header::new(":content-type", string(content_type)))
}

fn exception(exception_type: &'static str, payload: &'static [u8]) -> Message {
    Message::new(Bytes::from_static(payload))
        .add_header(Header::new(":message-type", string("exception")))
        .add_header(Header::new(":exception-type", string(exception_type)))
        .add_header(Header::new(":content-type", string("application/json")))
}

// Returns the frames of `messages`, as a response body.
fn frames(messages: Vec<Message>) -> Vec<u8> {
    let mut body = Vec::new();
    for message in messages {
        write_message_to(&message, &mut body).unwrap();
    }
    body
}

// Returns a client for the `XmlTopics` service. Its response body is the frames of `body`.
fn xml_topics_client(body: Vec<u8>) -> DynamicClient {
    let http_client = infallible_client_fn(move |_| {
        let body = SdkBody::from_body_1_x(OneShot {
            data: Some(Bytes::from(body.clone())),
            polled: Arc::default(),
        });
        http::Response::builder().status(200).body(body).unwrap()
    });
    topics_client(
        "example.events#XmlTopics",
        Config::builder().http_client(http_client),
    )
}

fn topic(topic: &str) -> DocumentV2 {
    object([("topic", DocumentV2::String(topic.to_owned()))])
}

// Sends `events` to `operation` and returns the request headers and the decoded frames.
async fn publish_frames(
    service: &str,
    operation: &str,
    input: DocumentV2,
    events: Vec<DocumentV2>,
) -> (aws_smithy_runtime_api::http::Headers, Vec<Message>) {
    let (http_client, request) = capture_request(None);
    let client = topics_client(service, Config::builder().http_client(http_client));
    client
        .call(operation)
        .input(input)
        .events(event_sender(events))
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    let headers = request.headers().clone();
    let mut body = collect(request.into_body()).await;
    let mut messages = Vec::new();
    while !body.is_empty() {
        messages.push(read_message_from(&mut body).unwrap());
    }
    (headers, messages)
}

// Returns the value of the header `name` of `message`.
fn header<'a>(message: &'a Message, name: &str) -> Option<&'a HeaderValue> {
    message
        .headers()
        .iter()
        .find(|header| header.name().as_str() == name)
        .map(Header::value)
}

// An HTTP client that returns `response` immediately and sends the decoded request frames to
// `frames` on a background task.
#[derive(Clone, Debug)]
struct DuplexConnector {
    frames: tokio::sync::mpsc::UnboundedSender<Message>,
    response: Arc<Vec<u8>>,
}

// Decodes the frames of an event stream request body and sends them to `frames`.
async fn forward_frames(body: SdkBody, frames: tokio::sync::mpsc::UnboundedSender<Message>) {
    let mut body = body;
    let mut decoder = MessageFrameDecoder::new();
    let mut buffer = BytesMut::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.unwrap();
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buffer.extend_from_slice(&data);
        loop {
            let before = buffer.len();
            let mut slice = &buffer[..];
            let decoded = decoder.decode_frame(&mut slice).unwrap();
            let consumed = before - slice.len();
            buffer.advance(consumed);
            match decoded {
                DecodedFrame::Complete(message) => {
                    if frames.send(message).is_err() {
                        return;
                    }
                }
                DecodedFrame::Incomplete => break,
            }
        }
    }
}

impl HttpConnector for DuplexConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let body = request.into_parts().body;
        let frames = self.frames.clone();
        tokio::spawn(async move {
            forward_frames(body, frames).await;
        });
        let response = http::Response::builder()
            .status(200)
            .header("content-type", "application/vnd.amazon.eventstream")
            .body(SdkBody::from(self.response.as_ref().clone()))
            .unwrap();
        HttpConnectorFuture::ready(Ok(HttpResponse::try_from(response).unwrap()))
    }
}

impl HttpClient for DuplexConnector {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        self.clone().into_shared()
    }
}

// Calls `WatchTopic` on a client whose response body is `body`, and returns the output.
async fn watch(body: Vec<u8>) -> crate::DynamicOutput {
    let (client, _polled) = responding_client(200, body);
    client
        .call("WatchTopic")
        .input(topic("a"))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn an_event_stream_has_the_output_members_and_its_events_in_order() {
    // Only an `@eventHeader` member takes its value from a header.
    let note = event("note", "application/json", br#"{"text":"hi"}"#)
        .add_header(Header::new("text", string("ignored")));
    let body = frames(vec![note, event("ping", "application/json", b"")]);
    let mut output = watch(body).await;
    let members = object([("tag", DocumentV2::String("blue".to_owned()))]);
    assert_eq!(&members, output.members());
    let mut events = output.take_events().expect("the output has events");
    let note = object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )]);
    assert_eq!(Some(note), events.recv().await.unwrap());
    assert_eq!(
        Some(object([("ping", object([]))])),
        events.recv().await.unwrap()
    );
    assert_eq!(None, events.recv().await.unwrap());
}

#[tokio::test]
async fn an_event_reads_its_header_and_payload_members() {
    let at = DateTime::from_secs(1_700_000_000);
    let tick = event("tick", "application/octet-stream", b"hey")
        .add_header(Header::new("count", HeaderValue::Int32(3)))
        .add_header(Header::new("at", HeaderValue::Timestamp(at)))
        .add_header(Header::new("on", HeaderValue::Bool(true)))
        .add_header(Header::new("level", HeaderValue::Byte(-1)))
        .add_header(Header::new("small", HeaderValue::Int16(7)))
        .add_header(Header::new("big", HeaderValue::Int64(1 << 40)))
        .add_header(Header::new("label", string("red")))
        .add_header(Header::new(
            "raw",
            HeaderValue::ByteArray(Bytes::from_static(b"ab")),
        ));
    let mut output = watch(frames(vec![tick])).await;
    let mut events = output.take_events().unwrap();
    let tick = object([
        ("count", DocumentV2::Number(Number::PosInt(3))),
        ("at", DocumentV2::Timestamp(at)),
        ("on", DocumentV2::Bool(true)),
        ("level", DocumentV2::Number(Number::NegInt(-1))),
        ("small", DocumentV2::Number(Number::PosInt(7))),
        ("big", DocumentV2::Number(Number::PosInt(1 << 40))),
        ("label", DocumentV2::String("red".to_owned())),
        ("raw", DocumentV2::Blob(b"ab".to_vec())),
        ("data", DocumentV2::Blob(b"hey".to_vec())),
    ]);
    assert_eq!(Some(object([("tick", tick)])), events.recv().await.unwrap());
}

#[tokio::test]
async fn an_event_payload_can_be_a_string_or_a_structure() {
    let body = frames(vec![
        event("line", "text/plain", b"hello"),
        event("boxed", "application/json", br#"{"text":"hi"}"#),
    ]);
    let mut output = watch(body).await;
    let mut events = output.take_events().unwrap();
    let line = object([("text", DocumentV2::String("hello".to_owned()))]);
    assert_eq!(Some(object([("line", line)])), events.recv().await.unwrap());
    let note = object([("text", DocumentV2::String("hi".to_owned()))]);
    let boxed = object([("note", note)]);
    assert_eq!(
        Some(object([("boxed", boxed)])),
        events.recv().await.unwrap()
    );
}

#[tokio::test]
async fn an_event_reads_only_its_body_members_from_the_body() {
    // The body has a key named like the header member `count`. The key is not a body member, so
    // it sets nothing and, with the wrong type, fails nothing.
    let from_body_only = event("mixed", "application/json", br#"{"text":"hi","count":9}"#);
    let mut output = watch(frames(vec![from_body_only])).await;
    let mut events = output.take_events().unwrap();
    let mixed = object([("text", DocumentV2::String("hi".to_owned()))]);
    assert_eq!(
        Some(object([("mixed", mixed)])),
        events.recv().await.unwrap()
    );

    let with_header = event(
        "mixed",
        "application/json",
        br#"{"text":"hi","count":"nine"}"#,
    )
    .add_header(Header::new("count", HeaderValue::Int32(3)));
    let mut output = watch(frames(vec![with_header])).await;
    let mut events = output.take_events().unwrap();
    let mixed = object([
        ("count", DocumentV2::Number(Number::PosInt(3))),
        ("text", DocumentV2::String("hi".to_owned())),
    ]);
    assert_eq!(
        Some(object([("mixed", mixed)])),
        events.recv().await.unwrap()
    );
}

#[tokio::test]
async fn an_unknown_event_is_an_empty_object() {
    // An event named like an error member of the union is unknown too.
    let body = frames(vec![
        event("sparkle", "application/json", br#"{"glow":1}"#),
        event(
            "throttled",
            "application/json",
            br#"{"message":"slow down"}"#,
        ),
        event("ping", "application/json", b""),
    ]);
    let mut output = watch(body).await;
    let mut events = output.take_events().unwrap();
    assert_eq!(Some(object([])), events.recv().await.unwrap());
    assert_eq!(Some(object([])), events.recv().await.unwrap());
    assert_eq!(
        Some(object([("ping", object([]))])),
        events.recv().await.unwrap()
    );
}

#[tokio::test]
async fn a_modeled_exception_is_a_modeled_service_error() {
    let body = frames(vec![exception("throttled", br#"{"message":"slow down"}"#)]);
    let mut output = watch(body).await;
    let mut events = output.take_events().unwrap();
    let err = events.recv().await.unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    assert_eq!(
        Some("example.events#Throttled"),
        err.shape_id().map(|id| id.as_str())
    );
    let members = object([("message", DocumentV2::String("slow down".to_owned()))]);
    assert_eq!(Some(&members), err.members());
}

#[tokio::test]
async fn a_modeled_exception_ends_the_event_stream() {
    let body = frames(vec![
        exception("throttled", br#"{"message":"slow down"}"#),
        event("note", "application/json", br#"{"text":"hi"}"#),
    ]);
    let mut output = watch(body).await;
    let mut events = output.take_events().unwrap();
    assert!(events.recv().await.is_err());
    assert_eq!(None, events.recv().await.unwrap());
}

#[tokio::test]
async fn an_unknown_exception_is_an_unhandled_service_error() {
    // An exception named like an event member of the union is unknown too, and so is an
    // exception whose payload the protocol can't read.
    for exception in [
        exception("melted", br#"{"message":"too hot"}"#),
        exception("note", br#"{"message":"too hot"}"#),
        exception("throttled", b"not json"),
    ] {
        let mut output = watch(frames(vec![exception])).await;
        let mut events = output.take_events().unwrap();
        let err = events.recv().await.unwrap_err();
        let err = err
            .as_service_error()
            .expect("the error is a service error");
        assert_eq!(None, err.shape_id(), "{err:?}");
    }
}

#[tokio::test]
async fn a_rest_xml_exception_reads_the_members_inside_the_error_envelope() {
    let payload = br#"<ErrorResponse><Error><Type>Receiver</Type><Code>Throttled</Code><Message>too hot</Message>
        <temp>90</temp></Error><RequestId>r1</RequestId></ErrorResponse>"#;
    let client = xml_topics_client(frames(vec![exception("throttled", payload)]));
    let mut output = client
        .call("WatchXmlTopic")
        .input(topic("a"))
        .send()
        .await
        .unwrap();
    let mut events = output.take_events().unwrap();
    let err = events.recv().await.unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    assert_eq!(
        Some("example.events#Throttled"),
        err.shape_id().map(|id| id.as_str())
    );
    let members = object([
        ("message", DocumentV2::String("too hot".to_owned())),
        ("temp", DocumentV2::Number(Number::PosInt(90))),
    ]);
    assert_eq!(Some(&members), err.members());
}

#[tokio::test]
async fn a_rest_xml_exception_without_an_envelope_keeps_its_members() {
    let payload = br#"<Throttled><message>too hot</message><temp>90</temp></Throttled>"#;
    let client = xml_topics_client(frames(vec![exception("throttled", payload)]));
    let mut output = client
        .call("WatchXmlTopic")
        .input(topic("a"))
        .send()
        .await
        .unwrap();
    let mut events = output.take_events().unwrap();
    let err = events.recv().await.unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    let members = object([
        ("message", DocumentV2::String("too hot".to_owned())),
        ("temp", DocumentV2::Number(Number::PosInt(90))),
    ]);
    assert_eq!(Some(&members), err.members());
}

#[tokio::test]
async fn a_message_the_client_cannot_read_is_a_response_error() {
    let unknown_type = Message::new(Bytes::from_static(b""))
        .add_header(Header::new(":message-type", string("weird")))
        .add_header(Header::new(":event-type", string("note")));
    // A blob payload needs the content type `application/octet-stream`.
    let wrong_content_type = event("tick", "application/json", b"hey");
    for message in [unknown_type, wrong_content_type] {
        let mut output = watch(frames(vec![message])).await;
        let mut events = output.take_events().unwrap();
        let err = events.recv().await.unwrap_err();
        assert!(matches!(err, SdkError::ResponseError(_)), "{err:?}");
    }
}

#[tokio::test]
async fn an_error_status_is_an_operation_error() {
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(404)
            .header("x-amzn-errortype", "NoSuchTopic")
            .body(SdkBody::from(r#"{"message":"no topic"}"#))
            .unwrap()
    });
    let client = topics_client(TOPICS, Config::builder().http_client(http_client));
    let err = client
        .call("WatchTopic")
        .input(topic("a"))
        .send()
        .await
        .unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    assert_eq!(
        Some("example.events#NoSuchTopic"),
        err.shape_id().map(|id| id.as_str())
    );
}

#[tokio::test]
async fn take_events_is_none_for_other_operations_and_after_the_first_take() {
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(r#"{"name":"a"}"#))
            .unwrap()
    });
    let client = topics_client(TOPICS, Config::builder().http_client(http_client));
    let mut output = client
        .call("GetTopic")
        .input(topic("a"))
        .send()
        .await
        .unwrap();
    assert!(output.take_events().is_none());

    let mut output = watch(frames(vec![])).await;
    assert!(output.take_payload().is_none());
    assert!(output.take_events().is_some());
    assert!(output.take_events().is_none());
}

#[tokio::test]
async fn send_returns_before_the_events_are_read() {
    let body = frames(vec![event("note", "application/json", br#"{"text":"hi"}"#)]);
    let (client, polled) = responding_client(200, body);
    let mut output = client
        .call("WatchTopic")
        .input(topic("a"))
        .send()
        .await
        .unwrap();
    assert!(!polled.load(Ordering::SeqCst), "the body was read");
    let mut events = output.take_events().unwrap();
    assert!(events.recv().await.unwrap().is_some());
}

#[tokio::test]
async fn an_input_event_writes_its_headers_and_payload() {
    let at = DateTime::from_secs(1_700_000_000);
    let tick = object([(
        "tick",
        object([
            ("count", DocumentV2::Number(Number::PosInt(3))),
            ("at", DocumentV2::Timestamp(at)),
            ("on", DocumentV2::Bool(true)),
            ("level", DocumentV2::Number(Number::NegInt(-1))),
            ("small", DocumentV2::Number(Number::PosInt(7))),
            ("big", DocumentV2::Number(Number::PosInt(1 << 40))),
            ("label", DocumentV2::String("red".to_owned())),
            ("raw", DocumentV2::Blob(b"ab".to_vec())),
            ("data", DocumentV2::Blob(b"hey".to_vec())),
        ]),
    )]);
    let (headers, frames) = publish_frames(TOPICS, "PublishTopic", topic("a"), vec![tick]).await;
    assert_eq!(
        Some("application/vnd.amazon.eventstream"),
        headers.get("content-type")
    );
    assert_eq!(None, headers.get("content-length"));
    assert_eq!(1, frames.len());
    let frame = &frames[0];
    assert_eq!(Some(&string("event")), header(frame, ":message-type"));
    assert_eq!(Some(&string("tick")), header(frame, ":event-type"));
    assert_eq!(Some(&HeaderValue::Int32(3)), header(frame, "count"));
    assert_eq!(Some(&HeaderValue::Timestamp(at)), header(frame, "at"));
    assert_eq!(Some(&HeaderValue::Bool(true)), header(frame, "on"));
    assert_eq!(Some(&HeaderValue::Byte(-1)), header(frame, "level"));
    assert_eq!(Some(&HeaderValue::Int16(7)), header(frame, "small"));
    assert_eq!(Some(&HeaderValue::Int64(1 << 40)), header(frame, "big"));
    assert_eq!(Some(&string("red")), header(frame, "label"));
    assert_eq!(
        Some(&HeaderValue::ByteArray(Bytes::from_static(b"ab"))),
        header(frame, "raw")
    );
    assert_eq!(
        Some(&string("application/octet-stream")),
        header(frame, ":content-type")
    );
    assert_eq!(b"hey", frame.payload().as_ref());
}

#[tokio::test]
async fn an_input_event_writes_its_body_members_and_no_headers() {
    let events = vec![
        object([(
            "note",
            object([("text", DocumentV2::String("hi".to_owned()))]),
        )]),
        object([("ping", object([]))]),
        object([(
            "line",
            object([("text", DocumentV2::String("hello".to_owned()))]),
        )]),
        object([(
            "boxed",
            object([(
                "note",
                object([("text", DocumentV2::String("hi".to_owned()))]),
            )]),
        )]),
        object([(
            "mixed",
            object([
                ("count", DocumentV2::Number(Number::PosInt(3))),
                ("text", DocumentV2::String("hi".to_owned())),
            ]),
        )]),
        object([(
            "headerOnly",
            object([("count", DocumentV2::Number(Number::PosInt(3)))]),
        )]),
        object([(
            "boxedUnion",
            object([(
                "value",
                object([("text", DocumentV2::String("hi".to_owned()))]),
            )]),
        )]),
    ];
    let (_, frames) = publish_frames(TOPICS, "PublishTopic", topic("a"), events).await;
    assert_eq!(7, frames.len());

    let note = &frames[0];
    assert_eq!(
        Some(&string("application/json")),
        header(note, ":content-type")
    );
    assert_eq!(br#"{"text":"hi"}"#, note.payload().as_ref());

    let ping = &frames[1];
    assert_eq!(
        Some(&string("application/json")),
        header(ping, ":content-type")
    );
    assert_eq!(b"{}", ping.payload().as_ref());

    let line = &frames[2];
    assert_eq!(Some(&string("text/plain")), header(line, ":content-type"));
    assert_eq!(b"hello", line.payload().as_ref());

    let boxed = &frames[3];
    assert_eq!(
        Some(&string("application/json")),
        header(boxed, ":content-type")
    );
    assert_eq!(br#"{"text":"hi"}"#, boxed.payload().as_ref());

    let mixed = &frames[4];
    assert_eq!(Some(&HeaderValue::Int32(3)), header(mixed, "count"));
    assert_eq!(
        Some(&string("application/json")),
        header(mixed, ":content-type")
    );
    assert_eq!(br#"{"text":"hi"}"#, mixed.payload().as_ref());

    let header_only = &frames[5];
    assert_eq!(Some(&HeaderValue::Int32(3)), header(header_only, "count"));
    assert_eq!(None, header(header_only, ":content-type"));
    assert!(header_only.payload().is_empty());

    let boxed_union = &frames[6];
    assert_eq!(
        Some(&string("application/json")),
        header(boxed_union, ":content-type")
    );
    assert_eq!(br#"{"text":"hi"}"#, boxed_union.payload().as_ref());
}

#[tokio::test]
async fn an_input_event_uses_the_protocols_payload_encoding() {
    let events = vec![object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )])];
    let (_, frames) = publish_frames(
        "example.events#XmlTopics",
        "PublishXmlTopic",
        topic("a"),
        events,
    )
    .await;
    assert_eq!(1, frames.len());
    let frame = &frames[0];
    assert_eq!(
        Some(&string("application/xml")),
        header(frame, ":content-type")
    );
    assert_eq!(b"<Note><text>hi</text></Note>", frame.payload().as_ref());
}

#[tokio::test]
async fn an_event_payload_can_be_a_union_and_an_event_can_have_only_headers() {
    let body = frames(vec![
        event("boxedUnion", "application/json", br#"{"text":"hi"}"#),
        event("headerOnly", "application/json", b"")
            .add_header(Header::new("count", HeaderValue::Int32(3))),
    ]);
    let mut output = watch(body).await;
    let mut events = output.take_events().unwrap();
    let boxed_union = object([(
        "boxedUnion",
        object([(
            "value",
            object([("text", DocumentV2::String("hi".to_owned()))]),
        )]),
    )]);
    assert_eq!(Some(boxed_union), events.recv().await.unwrap());
    let header_only = object([(
        "headerOnly",
        object([("count", DocumentV2::Number(Number::PosInt(3)))]),
    )]);
    assert_eq!(Some(header_only), events.recv().await.unwrap());
}

#[tokio::test]
async fn a_bad_input_event_fails_the_request_body() {
    let two_members = object([
        (
            "note",
            object([("text", DocumentV2::String("hi".to_owned()))]),
        ),
        ("ping", object([])),
    ]);
    let unknown_event = object([("sparkle", object([]))]);
    let unknown_member = object([(
        "note",
        object([
            ("text", DocumentV2::String("hi".to_owned())),
            ("extra", 1.into()),
        ]),
    )]);
    let wrong_header_type = object([(
        "tick",
        object([("count", DocumentV2::String("three".to_owned()))]),
    )]);
    let two_payload_members = object([(
        "boxedUnion",
        object([(
            "value",
            object([
                ("text", DocumentV2::String("hi".to_owned())),
                ("count", DocumentV2::Number(Number::PosInt(1))),
            ]),
        )]),
    )]);
    for event in [
        two_members,
        unknown_event,
        unknown_member,
        wrong_header_type,
        two_payload_members,
    ] {
        let (http_client, request) = capture_request(None);
        let client = topics_client(TOPICS, Config::builder().http_client(http_client));
        client
            .call("PublishTopic")
            .input(topic("a"))
            .events(event_sender(vec![event]))
            .send()
            .await
            .unwrap();
        let body = request.expect_request().into_body();
        assert!(ByteStream::new(body).collect().await.is_err());
    }
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn an_input_event_stream_signs_each_frame() {
    use crate::config::{BehaviorVersion, Config, Region};
    use aws_credential_types::Credentials;
    use aws_sigv4::event_stream::{sign_empty_message, sign_message, SigningParams};
    use aws_smithy_async::time::StaticTimeSource;
    use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
    use aws_smithy_runtime_api::client::identity::Identity;
    use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
    use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
    use std::sync::Mutex;
    use std::time::{Duration, UNIX_EPOCH};

    let time = UNIX_EPOCH + Duration::from_secs(1_704_067_200);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let http_client = infallible_client_fn(move |request| {
        let (parts, body) = request.into_parts();
        seen.lock().unwrap().push((parts.headers, body));
        http::Response::builder()
            .status(200)
            .body(SdkBody::from("{}"))
            .unwrap()
    });
    let endpoint = StaticRuntimePlugin::new().with_runtime_components(
        RuntimeComponentsBuilder::new("TestEndpoint")
            .with_endpoint_resolver(Some(StaticUriEndpointResolver::uri("https://example.com"))),
    );
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/sigv4.json"))
        .service(ShapeId::new("smithy.example#SignedEvents").unwrap())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .time_source(StaticTimeSource::new(time))
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests())
                .runtime_plugin(endpoint),
        )
        .build()
        .unwrap();
    let events = vec![object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )])];
    client
        .call("Publish")
        .events(event_sender(events))
        .send()
        .await
        .unwrap();

    let (headers, body) = sent.lock().unwrap().pop().unwrap();
    let authorization = headers.get("authorization").unwrap().to_str().unwrap();
    let mut last_signature = authorization.split("Signature=").nth(1).unwrap().to_owned();
    let mut body = ByteStream::new(body).collect().await.unwrap().into_bytes();
    let mut frames = Vec::new();
    while !body.is_empty() {
        frames.push(read_message_from(&mut body).unwrap());
    }
    assert_eq!(2, frames.len(), "one event and the empty end frame");

    let identity: Identity = Credentials::for_tests().into();
    let params = SigningParams::builder()
        .identity(&identity)
        .region("us-west-2")
        .name("gizmo")
        .time(time)
        .settings(())
        .build()
        .unwrap();
    for (index, frame) in frames.iter().enumerate() {
        let (expected, signature) = if index == 0 {
            let inner = read_message_from(frame.payload().as_ref()).unwrap();
            sign_message(&inner, &last_signature, &params)
                .unwrap()
                .into_parts()
        } else {
            assert!(frame.payload().is_empty());
            sign_empty_message(&last_signature, &params)
                .unwrap()
                .into_parts()
        };
        assert_eq!(
            header(&expected, ":chunk-signature"),
            header(frame, ":chunk-signature")
        );
        assert_eq!(header(&expected, ":date"), header(frame, ":date"));
        last_signature = signature;
    }
}

#[tokio::test]
async fn a_call_with_an_output_event_stream_also_accepts_event_stream_messages() {
    let (http_client, request) = capture_request(None);
    let client = topics_client(
        "example.events#CborTopics",
        Config::builder().http_client(http_client),
    );
    client.call("Subscribe").send().await.unwrap();
    let request = request.expect_request();
    assert_eq!(
        Some("application/vnd.amazon.eventstream, application/cbor"),
        request.headers().get("accept")
    );
}

#[tokio::test]
async fn a_bidirectional_call_carries_input_and_output_events() {
    let response = http::Response::builder()
        .status(200)
        .header("content-type", "application/vnd.amazon.eventstream")
        .body(SdkBody::from(frames(vec![
            event("note", "application/json", br#"{"text":"hi"}"#),
            event("ping", "application/json", b""),
        ])))
        .unwrap();
    let (http_client, request) = capture_request(Some(response));
    let client = topics_client(TOPICS, Config::builder().http_client(http_client));
    let events = vec![
        object([(
            "note",
            object([("text", DocumentV2::String("hi".to_owned()))]),
        )]),
        object([("ping", object([]))]),
    ];
    let mut output = client
        .call("SyncTopic")
        .input(topic("a"))
        .events(event_sender(events))
        .send()
        .await
        .unwrap();

    let request = request.expect_request();
    let headers = request.headers();
    assert_eq!(
        Some("application/vnd.amazon.eventstream"),
        headers.get("content-type")
    );
    assert_eq!(None, headers.get("content-length"));
    let accept = headers.get("accept");
    assert!(
        accept.is_none_or(|accept| accept.starts_with("application/vnd.amazon.eventstream")),
        "{accept:?}"
    );
    let mut body = collect(request.into_body()).await;
    let note = read_message_from(&mut body).unwrap();
    assert_eq!(br#"{"text":"hi"}"#, note.payload().as_ref());
    let ping = read_message_from(&mut body).unwrap();
    assert_eq!(b"{}", ping.payload().as_ref());
    assert!(body.is_empty(), "an unsigned stream has no end frame");

    let mut events = output.take_events().expect("the output has events");
    let note = object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )]);
    assert_eq!(Some(note), events.recv().await.unwrap());
    assert_eq!(
        Some(object([("ping", object([]))])),
        events.recv().await.unwrap()
    );
    assert_eq!(None, events.recv().await.unwrap());
}

#[tokio::test]
async fn a_bidirectional_call_can_send_input_after_output_arrives() {
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel::<DocumentV2>();
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();
    let connector = DuplexConnector {
        frames: frame_tx,
        response: Arc::new(frames(vec![
            event("note", "application/json", br#"{"text":"first"}"#),
            event("note", "application/json", br#"{"text":"second"}"#),
        ])),
    };
    let client = topics_client(TOPICS, Config::builder().http_client(connector));
    let events = EventSender::unfold(input_rx, |mut rx| async move {
        rx.recv().await.map(|event| (event, rx))
    });
    let mut output = client
        .call("SyncTopic")
        .input(topic("a"))
        .events(events)
        .send()
        .await
        .unwrap();
    let mut output_events = output.take_events().expect("the output has events");

    let first = object([(
        "note",
        object([("text", DocumentV2::String("first".to_owned()))]),
    )]);
    assert_eq!(Some(first), output_events.recv().await.unwrap());

    input_tx
        .send(object([(
            "note",
            object([("text", DocumentV2::String("after".to_owned()))]),
        )]))
        .unwrap();
    let frame = frame_rx.recv().await.expect("an input frame");
    assert_eq!(Some(&string("note")), header(&frame, ":event-type"));
    assert_eq!(br#"{"text":"after"}"#, frame.payload().as_ref());

    input_tx.send(object([("ping", object([]))])).unwrap();
    let frame = frame_rx.recv().await.expect("the second input frame");
    assert_eq!(Some(&string("ping")), header(&frame, ":event-type"));
    drop(input_tx);
    drop(client);
    assert!(frame_rx.recv().await.is_none());

    let second = object([(
        "note",
        object([("text", DocumentV2::String("second".to_owned()))]),
    )]);
    assert_eq!(Some(second), output_events.recv().await.unwrap());
    assert_eq!(None, output_events.recv().await.unwrap());
}
