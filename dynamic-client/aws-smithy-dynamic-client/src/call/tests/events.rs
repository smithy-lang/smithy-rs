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
use http_body_util::{BodyExt, StreamBody};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, UNIX_EPOCH};

const TOPICS: &str = "example.events#Topics";

// Builds a client for `service` in the events model, with `config` over the default settings.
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

// Builds a `Topics` client. Responses carry `status`, `x-tag`, and `body`. Polling `body` sets
// the returned flag.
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

fn initial_response(payload: &'static [u8], content_type: &'static str) -> Message {
    Message::new(Bytes::from_static(payload))
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string("initial-response")))
        .add_header(Header::new(":content-type", string(content_type)))
}

// Returns a client for `service` whose response body is the frames of `body`.
fn rpc_client(service: &str, body: Vec<u8>) -> DynamicClient {
    let http_client = infallible_client_fn(move |_| {
        http::Response::builder()
            .status(200)
            .header("content-type", "application/vnd.amazon.eventstream")
            .body(SdkBody::from(body.clone()))
            .unwrap()
    });
    topics_client(service, Config::builder().http_client(http_client))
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

// This connector sends decoded request frames to `frames` on a background task and returns
// `response`.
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

// This connector waits for the first input event. It then sends a response body with one `note`
// event and no `initial-response` message.
#[derive(Clone, Debug)]
struct InputTriggeredResponse {
    content_type: &'static str,
    body_polled: Arc<AtomicBool>,
}

impl HttpConnector for InputTriggeredResponse {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (response_tx, mut response_rx) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();
        tokio::spawn(forward_frames(request.into_parts().body, frame_tx));
        let content_type = self.content_type;
        tokio::spawn(async move {
            while let Some(message) = frame_rx.recv().await {
                if header(&message, ":event-type") == Some(&string("initial-request")) {
                    continue;
                }
                let payload: &'static [u8] = if content_type == "application/cbor" {
                    &[0xbf, 0x64, b't', b'e', b'x', b't', 0x62, b'h', b'i', 0xff]
                } else {
                    br#"{"text":"hi"}"#
                };
                let mut bytes = Vec::new();
                write_message_to(&event("note", content_type, payload), &mut bytes).unwrap();
                let _ = response_tx.send(Bytes::from(bytes));
                break;
            }
        });
        let body_polled = self.body_polled.clone();
        let stream = futures_util::stream::poll_fn(
            move |cx| -> Poll<Option<Result<http_body::Frame<Bytes>, Infallible>>> {
                body_polled.store(true, Ordering::SeqCst);
                match response_rx.poll_recv(cx) {
                    Poll::Ready(Some(bytes)) => {
                        Poll::Ready(Some(Ok(http_body::Frame::data(bytes))))
                    }
                    Poll::Ready(None) => Poll::Ready(None),
                    Poll::Pending => Poll::Pending,
                }
            },
        );
        let response = http::Response::builder()
            .status(200)
            .header("content-type", "application/vnd.amazon.eventstream")
            .body(SdkBody::from_body_1_x(StreamBody::new(stream)))
            .unwrap();
        HttpConnectorFuture::ready(Ok(HttpResponse::try_from(response).unwrap()))
    }
}

impl HttpClient for InputTriggeredResponse {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        self.clone().into_shared()
    }
}

fn input_gated_client(
    service: &str,
    content_type: &'static str,
) -> (DynamicClient, Arc<AtomicBool>) {
    let body_polled = Arc::new(AtomicBool::new(false));
    let connector = InputTriggeredResponse {
        content_type,
        body_polled: body_polled.clone(),
    };
    (
        topics_client(service, Config::builder().http_client(connector)),
        body_polled,
    )
}

async fn assert_send_waits_for_input(service: &str, operation: &str, content_type: &'static str) {
    let (client, body_polled) = input_gated_client(service, content_type);
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel::<DocumentV2>();
    let events = EventSender::unfold(input_rx, |mut rx| async move {
        rx.recv().await.map(|event| (event, rx))
    });
    let mut send = Box::pin(
        client
            .call(operation)
            .input(object([("topic", DocumentV2::String("a".to_owned()))]))
            .events(events)
            .send(),
    );
    let mut polls = 0;
    while !body_polled.load(Ordering::SeqCst) {
        assert!(
            futures_util::poll!(&mut send).is_pending(),
            "{service}: send() returned before any input"
        );
        tokio::task::yield_now().await;
        polls += 1;
        assert!(
            polls < 10_000,
            "{service}: send() did not reach the response body"
        );
    }
    assert!(
        futures_util::poll!(&mut send).is_pending(),
        "{service}: send() returned before any input"
    );
    input_tx
        .send(object([(
            "note",
            object([("text", DocumentV2::String("hi".to_owned()))]),
        )]))
        .unwrap();
    send.await.unwrap();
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
async fn an_event_reads_only_its_body_members_from_the_body() {
    // `count` is a header member, so a body key of that name sets nothing. A wrong value type
    // also causes no error.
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
async fn an_event_named_like_an_error_member_is_an_empty_object() {
    let body = frames(vec![event(
        "throttled",
        "application/json",
        br#"{"message":"slow down"}"#,
    )]);
    let mut output = watch(body).await;
    let mut events = output.take_events().unwrap();
    assert_eq!(Some(object([])), events.recv().await.unwrap());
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
async fn an_exception_with_a_payload_the_protocol_cannot_read_is_unhandled() {
    let mut output = watch(frames(vec![exception("throttled", b"not json")])).await;
    let mut events = output.take_events().unwrap();
    let err = events.recv().await.unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    assert_eq!(None, err.shape_id(), "{err:?}");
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
async fn an_unknown_message_type_is_a_response_error() {
    let unknown_type = Message::new(Bytes::from_static(b""))
        .add_header(Header::new(":message-type", string("weird")))
        .add_header(Header::new(":event-type", string("note")));
    let mut output = watch(frames(vec![unknown_type])).await;
    let mut events = output.take_events().unwrap();
    let err = events.recv().await.unwrap_err();
    assert!(matches!(err, SdkError::ResponseError(_)), "{err:?}");
}

#[tokio::test]
async fn an_error_status_is_an_operation_error() {
    for (code, shape) in [
        ("NoSuchTopic", "example.events#NoSuchTopic"),
        ("Throttled", "example.events#Throttled"),
    ] {
        let http_client = infallible_client_fn(move |_| {
            http::Response::builder()
                .status(500)
                .header("x-amzn-errortype", code)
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
        assert_eq!(Some(shape), err.shape_id().map(|id| id.as_str()), "{code}");
    }

    // The input event stream also carries the `Throttled` error.
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(500)
            .header("x-amzn-errortype", "Throttled")
            .body(SdkBody::from(r#"{"message":"slow down"}"#))
            .unwrap()
    });
    let client = topics_client(TOPICS, Config::builder().http_client(http_client));
    let err = client
        .call("PublishTopic")
        .input(topic("a"))
        .events(event_sender(vec![]))
        .send()
        .await
        .unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    assert_eq!(
        Some("example.events#Throttled"),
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
async fn an_input_blob_payload_event_writes_its_payload() {
    let event = object([(
        "tick",
        object([("data", DocumentV2::Blob(b"hello, world!".to_vec()))]),
    )]);
    let (_, frames) = publish_frames(TOPICS, "PublishTopic", topic("a"), vec![event]).await;
    assert_eq!(1, frames.len());
    let frame = &frames[0];
    assert_eq!(Some(&string("event")), header(frame, ":message-type"));
    assert_eq!(Some(&string("tick")), header(frame, ":event-type"));
    assert_eq!(
        Some(&string("application/octet-stream")),
        header(frame, ":content-type")
    );
    assert_eq!(b"hello, world!", frame.payload().as_ref());
}

#[tokio::test]
async fn an_input_event_with_no_members_writes_an_empty_structure() {
    let cases: [(&str, &str, &str, &[u8]); 4] = [
        (TOPICS, "PublishTopic", "application/json", b"{}"),
        (
            "example.events#SyncJson",
            "SyncJsonTopic",
            "application/json",
            b"{}",
        ),
        (
            "example.events#CborTopics",
            "SyncCbor",
            "application/cbor",
            &[0xbf, 0xff],
        ),
        (
            "example.events#XmlTopics",
            "PublishXmlTopic",
            "application/xml",
            b"<Ping></Ping>",
        ),
    ];
    for (service, operation, content_type, payload) in cases {
        let events = vec![object([("ping", object([]))])];
        let (_, frames) = publish_frames(service, operation, topic("a"), events).await;
        let ping = frames.last().expect("an event frame");
        assert_eq!(Some(&string("ping")), header(ping, ":event-type"));
        assert_eq!(
            Some(&HeaderValue::String(content_type.into())),
            header(ping, ":content-type"),
            "{service}"
        );
        assert_eq!(payload, ping.payload().as_ref(), "{service}");
    }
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
    let error_member = object([(
        "throttled",
        object([("message", DocumentV2::String("slow down".to_owned()))]),
    )]);
    for event in [
        two_members,
        unknown_event,
        unknown_member,
        wrong_header_type,
        two_payload_members,
        error_member,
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
async fn an_rpc_initial_request_is_signed_before_the_events() {
    use crate::config::{BehaviorVersion, Config, Region};
    use aws_credential_types::Credentials;
    use aws_sigv4::event_stream::{sign_empty_message, sign_message, SigningParams};
    use aws_sigv4::http_request::{sign, SignableBody, SignableRequest};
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
        seen.lock()
            .unwrap()
            .push((parts.method, parts.uri, parts.headers, body));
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
        .service(ShapeId::new("smithy.example#SignedRpcEvents").unwrap())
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
        .call("PublishRpc")
        .input(object([("topic", DocumentV2::String("a".to_owned()))]))
        .events(event_sender(events))
        .send()
        .await
        .unwrap();

    let (method, uri, headers, body) = sent.lock().unwrap().pop().unwrap();
    let authorization = headers.get("authorization").unwrap().to_str().unwrap();
    let mut last_signature = authorization.split("Signature=").nth(1).unwrap().to_owned();

    // The request uses the empty payload hash. Re-signing the same headers with an empty body
    // must give the same signature.
    let identity: Identity = Credentials::for_tests().into();
    let signed_headers: Vec<&str> = authorization
        .split("SignedHeaders=")
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .split(';')
        .collect();
    let request_headers: Vec<(&str, &str)> = signed_headers
        .iter()
        .filter(|name| **name != "host")
        .map(|name| (*name, headers.get(*name).unwrap().to_str().unwrap()))
        .collect();
    let request_params = aws_sigv4::sign::v4::SigningParams::builder()
        .identity(&identity)
        .region("us-west-2")
        .name("gizmo")
        .time(time)
        .settings(Default::default())
        .build()
        .unwrap()
        .into();
    let signable = SignableRequest::new(
        method.as_str(),
        uri.to_string(),
        request_headers.into_iter(),
        SignableBody::Bytes(&[]),
    )
    .unwrap();
    let (_, expected_signature) = sign(signable, &request_params).unwrap().into_parts();
    assert_eq!(expected_signature, last_signature);
    let mut body = ByteStream::new(body).collect().await.unwrap().into_bytes();
    let mut frames = Vec::new();
    while !body.is_empty() {
        frames.push(read_message_from(&mut body).unwrap());
    }
    assert_eq!(
        3,
        frames.len(),
        "initial-request, one event, and the empty end frame"
    );

    let params = SigningParams::builder()
        .identity(&identity)
        .region("us-west-2")
        .name("gizmo")
        .time(time)
        .settings(())
        .build()
        .unwrap();
    for (index, frame) in frames.iter().enumerate() {
        let (expected, signature) = if index < 2 {
            let inner = read_message_from(frame.payload().as_ref()).unwrap();
            let expected_type = if index == 0 {
                "initial-request"
            } else {
                "note"
            };
            assert_eq!(Some(&string(expected_type)), header(&inner, ":event-type"));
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
    // `TOPICS` uses restJson1, so `send()` returns before the service sends any events.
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

#[tokio::test]
async fn a_rest_bidirectional_send_returns_before_any_input() {
    let (client, body_polled) = input_gated_client(TOPICS, "application/json");
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel::<DocumentV2>();
    let events = EventSender::unfold(input_rx, |mut rx| async move {
        rx.recv().await.map(|event| (event, rx))
    });
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        client
            .call("SyncTopic")
            .input(topic("a"))
            .events(events)
            .send(),
    )
    .await
    .expect("send() waited for the response body")
    .unwrap();
    assert!(!body_polled.load(Ordering::SeqCst));
    drop(input_tx);
}

#[tokio::test]
async fn an_aws_json_bidirectional_send_waits_for_input() {
    assert_send_waits_for_input(
        "example.events#SyncJson",
        "SyncJsonTopic",
        "application/json",
    )
    .await;
}

#[tokio::test]
async fn an_rpc_v2_cbor_bidirectional_send_waits_for_input() {
    assert_send_waits_for_input("example.events#CborTopics", "SyncCbor", "application/cbor").await;
}

#[tokio::test]
async fn an_rpc_input_sends_the_initial_request_before_the_events() {
    const CBOR: &[u8] = &[0xbf, 0x65, b't', b'o', b'p', b'i', b'c', 0x61, b'a', 0xff];
    let cases: [(&str, &str, &str, &[u8]); 2] = [
        (
            "example.events#SyncJson",
            "SyncJsonTopic",
            "application/json",
            br#"{"topic":"a"}"#,
        ),
        (
            "example.events#CborTopics",
            "SyncCbor",
            "application/cbor",
            CBOR,
        ),
    ];
    for (service, operation, content_type, payload) in cases {
        let input = object([("topic", DocumentV2::String("a".to_owned()))]);
        let events = vec![object([(
            "note",
            object([("text", DocumentV2::String("hi".to_owned()))]),
        )])];
        let (_, frames) = publish_frames(service, operation, input, events).await;
        assert_eq!(2, frames.len(), "{service}");

        let initial = &frames[0];
        assert_eq!(Some(&string("event")), header(initial, ":message-type"));
        assert_eq!(
            Some(&string("initial-request")),
            header(initial, ":event-type")
        );
        assert_eq!(
            Some(&HeaderValue::String(content_type.into())),
            header(initial, ":content-type"),
            "{service}"
        );
        assert_eq!(payload, initial.payload().as_ref(), "{service}");

        let event = &frames[1];
        assert_eq!(Some(&string("note")), header(event, ":event-type"));
    }
}

#[tokio::test]
async fn an_rpc_input_with_only_the_event_stream_has_no_initial_request() {
    let events = vec![object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )])];
    let (_, frames) = publish_frames(
        "example.events#CborTopics",
        "StreamOnly",
        DocumentV2::Object(Default::default()),
        events,
    )
    .await;
    assert_eq!(1, frames.len());
    assert_eq!(Some(&string("note")), header(&frames[0], ":event-type"));
}

#[tokio::test]
async fn an_rpc_input_sends_an_empty_initial_request_when_its_members_are_unset() {
    let events = vec![object([("ping", object([]))])];
    let (_, frames) = publish_frames(
        "example.events#SyncJson",
        "SyncJsonTopic",
        DocumentV2::Object(Default::default()),
        events,
    )
    .await;
    assert_eq!(2, frames.len());
    let initial = &frames[0];
    assert_eq!(
        Some(&string("initial-request")),
        header(initial, ":event-type")
    );
    assert_eq!(b"{}", initial.payload().as_ref());
}

#[tokio::test]
async fn an_rpc_output_reads_its_initial_response_members() {
    const CBOR_TAG: &[u8] = &[
        0xbf, 0x63, b't', b'a', b'g', 0x64, b'b', b'l', b'u', b'e', 0xff,
    ];
    const CBOR_NOTE: &[u8] = &[0xbf, 0x64, b't', b'e', b'x', b't', 0x62, b'h', b'i', 0xff];
    let json_body = frames(vec![
        initial_response(br#"{"tag":"blue"}"#, "application/json"),
        event("note", "application/json", br#"{"text":"hi"}"#),
    ]);
    let cbor_body = frames(vec![
        initial_response(CBOR_TAG, "application/cbor"),
        event("note", "application/cbor", CBOR_NOTE),
    ]);
    let members = object([("tag", DocumentV2::String("blue".to_owned()))]);
    let note = object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )]);
    for (service, operation, body) in [
        ("example.events#SyncJson", "SyncJsonTopic", json_body),
        ("example.events#CborTopics", "SyncCbor", cbor_body),
    ] {
        let client = rpc_client(service, body);
        let mut output = client
            .call(operation)
            .input(object([("topic", DocumentV2::String("a".to_owned()))]))
            .events(event_sender(vec![]))
            .send()
            .await
            .unwrap();
        assert_eq!(&members, output.members(), "{service}");

        let mut events = output.take_events().unwrap();
        assert_eq!(
            Some(note.clone()),
            events.recv().await.unwrap(),
            "{service}"
        );
        assert_eq!(None, events.recv().await.unwrap(), "{service}");
    }
}

#[tokio::test]
async fn an_rpc_output_without_an_initial_response_keeps_the_first_event_first() {
    let body = frames(vec![event("note", "application/json", br#"{"text":"hi"}"#)]);
    let client = rpc_client("example.events#SyncJson", body);
    let mut output = client
        .call("SyncJsonTopic")
        .input(object([("topic", DocumentV2::String("a".to_owned()))]))
        .events(event_sender(vec![]))
        .send()
        .await
        .unwrap();
    assert_eq!(&DocumentV2::Object(Default::default()), output.members());

    let mut events = output.take_events().unwrap();
    let note = object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )]);
    assert_eq!(Some(note), events.recv().await.unwrap());
}

#[tokio::test]
async fn an_unexpected_initial_response_with_no_members_is_ignored() {
    let message = Message::new(Bytes::from_static(b"not cbor"))
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string("initial-response")));
    let client = rpc_client("example.events#CborTopics", frames(vec![message]));
    let mut output = client.call("Subscribe").send().await.unwrap();
    assert_eq!(&DocumentV2::Object(Default::default()), output.members());

    let mut events = output.take_events().unwrap();
    assert_eq!(None, events.recv().await.unwrap());
}

#[tokio::test]
async fn an_initial_response_does_not_read_the_event_stream_member() {
    let body = frames(vec![initial_response(
        br#"{"tag":"blue","events":{"note":{"text":"hi"}}}"#,
        "application/json",
    )]);
    let client = rpc_client("example.events#SyncJson", body);
    let output = client
        .call("SyncJsonTopic")
        .input(object([("topic", DocumentV2::String("a".to_owned()))]))
        .events(event_sender(vec![]))
        .send()
        .await
        .unwrap();
    let members = object([("tag", DocumentV2::String("blue".to_owned()))]);
    assert_eq!(&members, output.members());
}

#[tokio::test]
async fn an_rpc_output_with_an_empty_stream_has_no_initial_response() {
    let client = rpc_client("example.events#SyncJson", Vec::new());
    let mut output = client
        .call("SyncJsonTopic")
        .input(object([("topic", DocumentV2::String("a".to_owned()))]))
        .events(event_sender(vec![]))
        .send()
        .await
        .unwrap();
    assert_eq!(&DocumentV2::Object(Default::default()), output.members());
    let mut events = output.take_events().unwrap();
    assert_eq!(None, events.recv().await.unwrap());
}

#[tokio::test]
async fn a_malformed_initial_response_is_a_response_error() {
    let body = frames(vec![initial_response(b"not json", "application/json")]);
    let client = rpc_client("example.events#SyncJson", body);
    let err = client
        .call("SyncJsonTopic")
        .input(object([("topic", DocumentV2::String("a".to_owned()))]))
        .events(event_sender(vec![]))
        .send()
        .await
        .unwrap_err();
    match err {
        SdkError::ResponseError(error) => assert_eq!(200, error.raw().status().as_u16()),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn an_input_string_payload_event_writes_its_payload() {
    let event = object([(
        "line",
        object([("text", DocumentV2::String("hello, world!".to_owned()))]),
    )]);
    let (_, frames) = publish_frames(TOPICS, "PublishTopic", topic("a"), vec![event]).await;
    assert_eq!(1, frames.len());
    let frame = &frames[0];
    assert_eq!(Some(&string("event")), header(frame, ":message-type"));
    assert_eq!(Some(&string("line")), header(frame, ":event-type"));
    assert_eq!(Some(&string("text/plain")), header(frame, ":content-type"));
    assert_eq!(b"hello, world!", frame.payload().as_ref());
}

#[tokio::test]
async fn an_input_struct_payload_event_follows_the_protocol() {
    let event = object([(
        "boxed",
        object([(
            "note",
            object([("text", DocumentV2::String("hello".to_owned()))]),
        )]),
    )]);
    let cbor: &[u8] = &[
        0xbf, 0x64, b't', b'e', b'x', b't', 0x65, b'h', b'e', b'l', b'l', b'o', 0xff,
    ];
    let cases: [(&str, &str, &str, &str, &[u8]); 4] = [
        (
            TOPICS,
            "PublishTopic",
            "application/json",
            "boxed",
            br#"{"text":"hello"}"#,
        ),
        (
            "example.events#SyncJson",
            "SyncJsonTopic",
            "application/json",
            "boxed",
            br#"{"text":"hello"}"#,
        ),
        (
            "example.events#CborTopics",
            "SyncCbor",
            "application/cbor",
            "boxed",
            cbor,
        ),
        (
            "example.events#XmlTopics",
            "PublishXmlTopic",
            "application/xml",
            "boxed",
            b"<Note><text>hello</text></Note>",
        ),
    ];
    for (service, operation, content_type, event_type, payload) in cases {
        let (_, frames) = publish_frames(service, operation, topic("a"), vec![event.clone()]).await;
        let frame = frames.last().expect("an event frame");
        assert_eq!(Some(&string("event")), header(frame, ":message-type"));
        assert_eq!(Some(&string(event_type)), header(frame, ":event-type"));
        assert_eq!(
            Some(&HeaderValue::String(content_type.into())),
            header(frame, ":content-type"),
            "{service}"
        );
        assert_eq!(payload, frame.payload().as_ref(), "{service}");
    }
}

#[tokio::test]
async fn an_input_union_payload_event_follows_the_protocol() {
    let event = object([(
        "boxedUnion",
        object([(
            "value",
            object([("text", DocumentV2::String("hello".to_owned()))]),
        )]),
    )]);
    let cbor: &[u8] = &[
        0xbf, 0x64, b't', b'e', b'x', b't', 0x65, b'h', b'e', b'l', b'l', b'o', 0xff,
    ];
    let cases: [(&str, &str, &str, &[u8]); 4] = [
        (
            TOPICS,
            "PublishTopic",
            "application/json",
            br#"{"text":"hello"}"#,
        ),
        (
            "example.events#SyncJson",
            "SyncJsonTopic",
            "application/json",
            br#"{"text":"hello"}"#,
        ),
        (
            "example.events#CborTopics",
            "SyncCbor",
            "application/cbor",
            cbor,
        ),
        (
            "example.events#XmlTopics",
            "PublishXmlTopic",
            "application/xml",
            b"<PayloadUnion><text>hello</text></PayloadUnion>",
        ),
    ];
    for (service, operation, content_type, payload) in cases {
        let (_, frames) = publish_frames(service, operation, topic("a"), vec![event.clone()]).await;
        let frame = frames.last().expect("an event frame");
        assert_eq!(Some(&string("event")), header(frame, ":message-type"));
        assert_eq!(Some(&string("boxedUnion")), header(frame, ":event-type"));
        assert_eq!(
            Some(&HeaderValue::String(content_type.into())),
            header(frame, ":content-type"),
            "{service}"
        );
        assert_eq!(payload, frame.payload().as_ref(), "{service}");
    }
}

#[tokio::test]
async fn an_input_event_with_only_headers_writes_each_header_type() {
    let event = object([(
        "allHeaders",
        object([
            ("blob", DocumentV2::Blob(b"test".to_vec())),
            ("boolean", DocumentV2::Bool(true)),
            ("byte", DocumentV2::Number(Number::PosInt(55))),
            ("int", DocumentV2::Number(Number::PosInt(100_000))),
            ("long", DocumentV2::Number(Number::PosInt(9_000_000_000))),
            ("short", DocumentV2::Number(Number::PosInt(16_000))),
            ("string", DocumentV2::String("test".to_owned())),
            ("timestamp", DocumentV2::Timestamp(DateTime::from_secs(5))),
        ]),
    )]);
    let (_, frames) = publish_frames(TOPICS, "PublishTopic", topic("a"), vec![event]).await;
    assert_eq!(1, frames.len());
    let expected = Message::new(Bytes::new())
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string("allHeaders")))
        .add_header(Header::new(
            "blob",
            HeaderValue::ByteArray(Bytes::from_static(b"test")),
        ))
        .add_header(Header::new("boolean", HeaderValue::Bool(true)))
        .add_header(Header::new("byte", HeaderValue::Byte(55)))
        .add_header(Header::new("int", HeaderValue::Int32(100_000)))
        .add_header(Header::new("long", HeaderValue::Int64(9_000_000_000)))
        .add_header(Header::new("short", HeaderValue::Int16(16_000)))
        .add_header(Header::new("string", string("test")))
        .add_header(Header::new(
            "timestamp",
            HeaderValue::Timestamp(DateTime::from_secs(5)),
        ));
    assert_eq!(expected, frames[0]);
}

#[tokio::test]
async fn an_input_event_with_a_header_and_a_payload_writes_both() {
    let event = object([(
        "tick",
        object([
            ("label", DocumentV2::String("header".to_owned())),
            ("data", DocumentV2::Blob(b"payload".to_vec())),
        ]),
    )]);
    let (_, frames) = publish_frames(TOPICS, "PublishTopic", topic("a"), vec![event]).await;
    assert_eq!(1, frames.len());
    let expected = Message::new(Bytes::from_static(b"payload"))
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string("tick")))
        .add_header(Header::new("label", string("header")))
        .add_header(Header::new(
            ":content-type",
            string("application/octet-stream"),
        ));
    assert_eq!(expected, frames[0]);
}

#[tokio::test]
async fn an_input_event_with_only_body_members_follows_the_protocol() {
    let event = object([(
        "note",
        object([("text", DocumentV2::String("hello".to_owned()))]),
    )]);
    let cbor: &[u8] = &[
        0xbf, 0x64, b't', b'e', b'x', b't', 0x65, b'h', b'e', b'l', b'l', b'o', 0xff,
    ];
    let cases: [(&str, &str, &str, &[u8]); 4] = [
        (
            TOPICS,
            "PublishTopic",
            "application/json",
            br#"{"text":"hello"}"#,
        ),
        (
            "example.events#SyncJson",
            "SyncJsonTopic",
            "application/json",
            br#"{"text":"hello"}"#,
        ),
        (
            "example.events#CborTopics",
            "SyncCbor",
            "application/cbor",
            cbor,
        ),
        (
            "example.events#XmlTopics",
            "PublishXmlTopic",
            "application/xml",
            b"<Note><text>hello</text></Note>",
        ),
    ];
    for (service, operation, content_type, payload) in cases {
        let (_, frames) = publish_frames(service, operation, topic("a"), vec![event.clone()]).await;
        let frame = frames.last().expect("an event frame");
        assert_eq!(Some(&string("event")), header(frame, ":message-type"));
        assert_eq!(Some(&string("note")), header(frame, ":event-type"));
        assert_eq!(
            Some(&HeaderValue::String(content_type.into())),
            header(frame, ":content-type"),
            "{service}"
        );
        assert_eq!(payload, frame.payload().as_ref(), "{service}");
    }
}

// Calls the event stream operation for `service`, with `frames` as the response body.
async fn protocol_events(service: &str, frames: Vec<Message>) -> crate::call::EventReceiver {
    let client = rpc_client(service, self::frames(frames));
    let output = match service {
        "example.events#CborTopics" => client.call("Subscribe").send().await,
        "example.events#SyncJson" => {
            client
                .call("SyncJsonTopic")
                .input(topic("a"))
                .events(event_sender(vec![]))
                .send()
                .await
        }
        "example.events#XmlTopics" => client.call("WatchXmlTopic").input(topic("a")).send().await,
        _ => client.call("WatchTopic").input(topic("a")).send().await,
    };
    output
        .unwrap()
        .take_events()
        .expect("the output has events")
}

#[tokio::test]
async fn an_output_blob_payload_event_reads_its_payload() {
    let message = event("tick", "application/octet-stream", b"hello, world!");
    let mut events = protocol_events(TOPICS, vec![message]).await;
    let tick = object([("data", DocumentV2::Blob(b"hello, world!".to_vec()))]);
    assert_eq!(Some(object([("tick", tick)])), events.recv().await.unwrap());
}

#[tokio::test]
async fn an_output_string_payload_event_reads_its_payload() {
    let message = event("line", "text/plain", b"hello, world!");
    let mut events = protocol_events(TOPICS, vec![message]).await;
    let line = object([("text", DocumentV2::String("hello, world!".to_owned()))]);
    assert_eq!(Some(object([("line", line)])), events.recv().await.unwrap());
}

#[tokio::test]
async fn an_output_struct_payload_event_follows_the_protocol() {
    const CBOR: &[u8] = &[
        0xbf, 0x64, b't', b'e', b'x', b't', 0x65, b'h', b'e', b'l', b'l', b'o', 0xff,
    ];
    let cases: [(&str, &str, &'static [u8]); 4] = [
        (TOPICS, "application/json", br#"{"text":"hello"}"#),
        (
            "example.events#SyncJson",
            "application/json",
            br#"{"text":"hello"}"#,
        ),
        ("example.events#CborTopics", "application/cbor", CBOR),
        (
            "example.events#XmlTopics",
            "application/xml",
            b"<Note><text>hello</text></Note>",
        ),
    ];
    let note = object([("text", DocumentV2::String("hello".to_owned()))]);
    let expected = object([("boxed", object([("note", note)]))]);
    for (service, content_type, payload) in cases {
        let message = event("boxed", content_type, payload);
        let mut events = protocol_events(service, vec![message]).await;
        assert_eq!(
            Some(expected.clone()),
            events.recv().await.unwrap(),
            "{service}"
        );
    }
}

#[tokio::test]
async fn an_output_union_payload_event_follows_the_protocol() {
    const CBOR: &[u8] = &[
        0xbf, 0x64, b't', b'e', b'x', b't', 0x65, b'h', b'e', b'l', b'l', b'o', 0xff,
    ];
    let cases: [(&str, &str, &'static [u8]); 4] = [
        (TOPICS, "application/json", br#"{"text":"hello"}"#),
        (
            "example.events#SyncJson",
            "application/json",
            br#"{"text":"hello"}"#,
        ),
        ("example.events#CborTopics", "application/cbor", CBOR),
        (
            "example.events#XmlTopics",
            "application/xml",
            b"<PayloadUnion><text>hello</text></PayloadUnion>",
        ),
    ];
    let value = object([("text", DocumentV2::String("hello".to_owned()))]);
    let expected = object([("boxedUnion", object([("value", value)]))]);
    for (service, content_type, payload) in cases {
        let message = event("boxedUnion", content_type, payload);
        let mut events = protocol_events(service, vec![message]).await;
        assert_eq!(
            Some(expected.clone()),
            events.recv().await.unwrap(),
            "{service}"
        );
    }
}

#[tokio::test]
async fn an_output_event_with_only_headers_reads_each_header_type() {
    let message = event("allHeaders", "application/octet-stream", b"")
        .add_header(Header::new(
            "blob",
            HeaderValue::ByteArray(Bytes::from_static(b"test")),
        ))
        .add_header(Header::new("boolean", HeaderValue::Bool(true)))
        .add_header(Header::new("byte", HeaderValue::Byte(55)))
        .add_header(Header::new("int", HeaderValue::Int32(100_000)))
        .add_header(Header::new("long", HeaderValue::Int64(9_000_000_000)))
        .add_header(Header::new("short", HeaderValue::Int16(16_000)))
        .add_header(Header::new("string", string("test")))
        .add_header(Header::new(
            "timestamp",
            HeaderValue::Timestamp(DateTime::from_secs(5)),
        ));
    let mut events = protocol_events(TOPICS, vec![message]).await;
    let all_headers = object([
        ("blob", DocumentV2::Blob(b"test".to_vec())),
        ("boolean", DocumentV2::Bool(true)),
        ("byte", DocumentV2::Number(Number::PosInt(55))),
        ("int", DocumentV2::Number(Number::PosInt(100_000))),
        ("long", DocumentV2::Number(Number::PosInt(9_000_000_000))),
        ("short", DocumentV2::Number(Number::PosInt(16_000))),
        ("string", DocumentV2::String("test".to_owned())),
        ("timestamp", DocumentV2::Timestamp(DateTime::from_secs(5))),
    ]);
    assert_eq!(
        Some(object([("allHeaders", all_headers)])),
        events.recv().await.unwrap()
    );
}

#[tokio::test]
async fn an_output_event_with_a_header_and_a_payload_reads_both() {
    let message = event("tick", "application/octet-stream", b"payload")
        .add_header(Header::new("label", string("header")));
    let mut events = protocol_events(TOPICS, vec![message]).await;
    let tick = object([
        ("label", DocumentV2::String("header".to_owned())),
        ("data", DocumentV2::Blob(b"payload".to_vec())),
    ]);
    assert_eq!(Some(object([("tick", tick)])), events.recv().await.unwrap());
}

#[tokio::test]
async fn an_output_event_with_only_body_members_follows_the_protocol() {
    const CBOR: &[u8] = &[
        0xbf, 0x64, b't', b'e', b'x', b't', 0x65, b'h', b'e', b'l', b'l', b'o', 0xff,
    ];
    let cases: [(&str, &str, &'static [u8]); 4] = [
        (TOPICS, "application/json", br#"{"text":"hello"}"#),
        (
            "example.events#SyncJson",
            "application/json",
            br#"{"text":"hello"}"#,
        ),
        ("example.events#CborTopics", "application/cbor", CBOR),
        (
            "example.events#XmlTopics",
            "application/xml",
            b"<Note><text>hello</text></Note>",
        ),
    ];
    let note = object([("text", DocumentV2::String("hello".to_owned()))]);
    let expected = object([("note", note)]);
    for (service, content_type, payload) in cases {
        let message = event("note", content_type, payload);
        let mut events = protocol_events(service, vec![message]).await;
        assert_eq!(
            Some(expected.clone()),
            events.recv().await.unwrap(),
            "{service}"
        );
    }
}

#[tokio::test]
async fn a_modeled_exception_follows_the_protocol() {
    const CBOR: &[u8] = b"\xbf\x67message\x6asome error\xff";
    const XML: &[u8] = b"<ErrorResponse><Error><Type>Receiver</Type><Code>Throttled</Code><Message>some error</Message></Error><RequestId>r1</RequestId></ErrorResponse>";
    let cases: [(&str, &str, &'static [u8]); 4] = [
        (TOPICS, "application/json", br#"{"message":"some error"}"#),
        (
            "example.events#SyncJson",
            "application/json",
            br#"{"message":"some error"}"#,
        ),
        ("example.events#CborTopics", "application/cbor", CBOR),
        ("example.events#XmlTopics", "application/xml", XML),
    ];
    let members = object([("message", DocumentV2::String("some error".to_owned()))]);
    for (service, content_type, payload) in cases {
        let message = Message::new(Bytes::from_static(payload))
            .add_header(Header::new(":message-type", string("exception")))
            .add_header(Header::new(":exception-type", string("throttled")))
            .add_header(Header::new(":content-type", string(content_type)));
        let mut events = protocol_events(service, vec![message]).await;
        let err = events.recv().await.unwrap_err();
        let err = err
            .as_service_error()
            .expect("the error is a service error");
        assert_eq!(
            Some("example.events#Throttled"),
            err.shape_id().map(|id| id.as_str()),
            "{service}"
        );
        assert_eq!(Some(&members), err.members(), "{service}");
    }
}

#[tokio::test]
async fn an_output_blob_payload_event_with_a_wrong_content_type_is_a_response_error() {
    let message = event("tick", "wrong-content-type", br#"{"text":"hello"}"#);
    let mut events = protocol_events(TOPICS, vec![message]).await;
    let err = events.recv().await.unwrap_err();
    assert!(matches!(err, SdkError::ResponseError(_)), "{err:?}");
}

#[tokio::test]
async fn an_output_event_the_model_does_not_have_is_an_empty_object_for_every_protocol() {
    for service in [
        TOPICS,
        "example.events#SyncJson",
        "example.events#CborTopics",
        "example.events#XmlTopics",
    ] {
        let message = event(
            "NewUnmodeledMessageType",
            "application/octet-stream",
            b"hello, world!",
        );
        let mut events = protocol_events(service, vec![message]).await;
        assert_eq!(Some(object([])), events.recv().await.unwrap(), "{service}");
    }
}

#[tokio::test]
async fn an_unmodeled_exception_is_an_unhandled_error_with_its_message() {
    use aws_smithy_types::error::metadata::ProvideErrorMetadata;

    let message = exception("UnmodeledError", br#"{"Message":"unmodeled error"}"#);
    let mut events = protocol_events(TOPICS, vec![message]).await;
    let err = events.recv().await.unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    assert_eq!(None, err.shape_id());
    assert_eq!(Some("unmodeled error"), err.message());
}

#[tokio::test]
async fn an_input_event_content_type_follows_the_selected_protocol() {
    use aws_smithy_cbor::protocol::RpcV2CborProtocol;
    use aws_smithy_json::protocol::aws_json_rpc::AwsJsonRpcProtocol;
    use aws_smithy_json::protocol::aws_rest_json_1::AwsRestJsonProtocol;
    use aws_smithy_xml::protocol::aws_rest_xml::AwsRestXmlProtocol;

    // The model is restJson1. The protocol set in the config decides the event content type.
    let event = object([(
        "note",
        object([("text", DocumentV2::String("v".to_owned()))]),
    )]);
    let cases = [
        ("application/cbor", "application/vnd.amazon.eventstream"),
        ("application/json", "application/x-amz-json-1.0"),
        ("application/json", "application/x-amz-json-1.1"),
        ("application/json", "application/vnd.amazon.eventstream"),
        ("application/xml", "application/vnd.amazon.eventstream"),
    ];
    for (index, (frame_content_type, http_content_type)) in cases.into_iter().enumerate() {
        let (http_client, request) = capture_request(None);
        let config = Config::builder().http_client(http_client);
        let config = match index {
            0 => config.protocol(RpcV2CborProtocol::new()),
            1 => config.protocol(
                AwsJsonRpcProtocol::aws_json_1_0().with_default_namespace("example.events"),
            ),
            2 => config.protocol(
                AwsJsonRpcProtocol::aws_json_1_1().with_default_namespace("example.events"),
            ),
            3 => config.protocol(AwsRestJsonProtocol::new()),
            _ => config.protocol(AwsRestXmlProtocol::new()),
        };
        let client = topics_client(TOPICS, config);
        client
            .call("PublishTopic")
            .input(topic("a"))
            .events(event_sender(vec![event.clone()]))
            .send()
            .await
            .unwrap();
        let request = request.expect_request();
        let headers = request.headers();
        assert_eq!(
            Some(http_content_type),
            headers.get("content-type"),
            "HTTP content-type of protocol {index}"
        );
        assert_eq!(
            None,
            headers.get("content-length"),
            "HTTP content-length of protocol {index}"
        );
        let mut body = collect(request.into_body()).await;
        let mut frames = Vec::new();
        while !body.is_empty() {
            frames.push(read_message_from(&mut body).unwrap());
        }
        let frame = frames.last().expect("an event frame");
        assert_eq!(Some(&string("note")), header(frame, ":event-type"));
        assert_eq!(
            Some(&HeaderValue::String(frame_content_type.into())),
            header(frame, ":content-type"),
            "frame content-type of protocol {index}"
        );
    }
}

#[tokio::test]
async fn an_event_error_envelope_is_parsed_by_the_selected_protocol() {
    use aws_smithy_json::protocol::aws_rest_json_1::AwsRestJsonProtocol;
    use aws_smithy_types::error::metadata::ProvideErrorMetadata;

    // The model is rpcv2Cbor, and the config sets restJson1. The JSON envelope has the error code in
    // `__type`.
    let message = Message::new(Bytes::from_static(
        br#"{"__type":"BadEvent","message":"went wrong"}"#,
    ))
    .add_header(Header::new(":message-type", string("exception")))
    .add_header(Header::new(":exception-type", string("BadEvent")))
    .add_header(Header::new(":content-type", string("application/json")));
    let body = frames(vec![message]);
    let http_client = infallible_client_fn(move |_| {
        http::Response::builder()
            .status(200)
            .header("content-type", "application/vnd.amazon.eventstream")
            .body(SdkBody::from(body.clone()))
            .unwrap()
    });
    let client = topics_client(
        "example.events#CborTopics",
        Config::builder()
            .http_client(http_client)
            .protocol(AwsRestJsonProtocol::new()),
    );
    let mut output = client.call("Subscribe").send().await.unwrap();
    let mut events = output.take_events().unwrap();
    let err = events.recv().await.unwrap_err();
    let err = err
        .as_service_error()
        .expect("the error is a service error");
    assert_eq!(Some("BadEvent"), err.code());
}

#[tokio::test]
async fn an_output_event_stream_request_framing_follows_the_selected_protocol() {
    use aws_smithy_cbor::protocol::RpcV2CborProtocol;
    use aws_smithy_json::protocol::aws_json_rpc::AwsJsonRpcProtocol;
    use aws_smithy_json::protocol::aws_rest_json_1::AwsRestJsonProtocol;
    use aws_smithy_query::protocol::AwsQueryProtocol;
    use aws_smithy_xml::protocol::aws_rest_xml::AwsRestXmlProtocol;

    // The model is restJson1. Only the selected protocol decides `smithy-protocol` and `accept`,
    // and a protocol that sets no `accept` gets none.
    let expected: [(Option<&str>, Option<&str>); 5] = [
        (
            Some("application/vnd.amazon.eventstream, application/cbor"),
            Some("rpc-v2-cbor"),
        ),
        (None, None),
        (None, None),
        (None, None),
        (None, None),
    ];
    for (index, (accept, smithy_protocol)) in expected.into_iter().enumerate() {
        let (http_client, request) = capture_request(None);
        let config = Config::builder().http_client(http_client);
        let config = match index {
            0 => config.protocol(RpcV2CborProtocol::new()),
            1 => config.protocol(
                AwsJsonRpcProtocol::aws_json_1_0().with_default_namespace("example.events"),
            ),
            2 => config.protocol(AwsRestJsonProtocol::new()),
            3 => config.protocol(AwsRestXmlProtocol::new()),
            _ => config.protocol(AwsQueryProtocol::new()),
        };
        let client = topics_client(TOPICS, config);
        let _ = client.call("WatchTopic").input(topic("a")).send().await;
        let request = request.expect_request();
        assert_eq!(
            accept,
            request.headers().get("accept"),
            "accept of protocol {index}"
        );
        assert_eq!(
            smithy_protocol,
            request.headers().get("smithy-protocol"),
            "smithy-protocol of protocol {index}"
        );
    }
}

#[tokio::test]
async fn an_input_event_writes_big_document_values_under_the_modeled_member() {
    use aws_smithy_types::BigInteger;
    use std::str::FromStr;

    const BIG: &str = "123456789012345678901234567890";
    let big = || DocumentV2::BigInteger(BigInteger::from_str(BIG).unwrap());
    let events = vec![
        // `docEvent` holds a document, first a big number and then 1.
        object([("docEvent", object([("doc", big())]))]),
        object([(
            "docEvent",
            object([("doc", DocumentV2::Number(Number::PosInt(1)))]),
        )]),
        // `docUnionEvent` uses a union payload whose member holds a list of documents.
        object([(
            "docUnionEvent",
            object([("choice", object([("docs", DocumentV2::Array(vec![big()]))]))]),
        )]),
    ];
    let (_, frames) = publish_frames(TOPICS, "SyncDocs", topic("a"), events).await;
    assert_eq!(3, frames.len());
    assert_eq!(
        format!(r#"{{"doc":{BIG}}}"#).as_bytes(),
        frames[0].payload().as_ref()
    );
    assert_eq!(br#"{"doc":1}"#, frames[1].payload().as_ref());
    assert_eq!(
        format!(r#"{{"docs":[{BIG}]}}"#).as_bytes(),
        frames[2].payload().as_ref()
    );
}

#[tokio::test]
async fn an_output_event_reads_big_document_values_under_the_modeled_member() {
    use aws_smithy_types::BigInteger;
    use std::str::FromStr;

    let big =
        DocumentV2::BigInteger(BigInteger::from_str("123456789012345678901234567890").unwrap());
    let message = event(
        "docEvent",
        "application/json",
        br#"{"doc":123456789012345678901234567890}"#,
    );
    let union_message = event(
        "docUnionEvent",
        "application/json",
        br#"{"docs":[123456789012345678901234567890]}"#,
    );
    let client = rpc_client(TOPICS, frames(vec![message, union_message]));
    let mut output = client
        .call("SyncDocs")
        .input(topic("a"))
        .events(event_sender(vec![]))
        .send()
        .await
        .unwrap();
    let mut events = output.take_events().unwrap();
    assert_eq!(
        Some(object([("docEvent", object([("doc", big.clone())]))])),
        events.recv().await.unwrap()
    );
    let choice = object([("docs", DocumentV2::Array(vec![big]))]);
    assert_eq!(
        Some(object([("docUnionEvent", object([("choice", choice)]))])),
        events.recv().await.unwrap()
    );
}
