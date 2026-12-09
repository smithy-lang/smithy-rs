/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::object;
use super::streaming::OneShot;
use crate::config::{BehaviorVersion, Config};
use crate::DynamicClient;
use aws_smithy_async::test_util::instant_time_and_sleep;
use aws_smithy_eventstream::frame::write_message_to;
use aws_smithy_http_client::test_util::{capture_request, infallible_client_fn};
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use aws_smithy_types::{DateTime, DocumentV2, Number};
use bytes::Bytes;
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
