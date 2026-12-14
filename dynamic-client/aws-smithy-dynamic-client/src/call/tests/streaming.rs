/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::event_sender;
use super::object;
use crate::call::{MissingEvents, UnexpectedEvents, UnexpectedPayload};
use crate::config::{BehaviorVersion, Config, RetryConfig};
use crate::error::{InputError, InputErrorKind};
use crate::DynamicClient;
use aws_smithy_async::test_util::instant_time_and_sleep;
use aws_smithy_eventstream::frame::read_message_from;
use aws_smithy_http_client::test_util::{
    capture_request, infallible_client_fn, CaptureRequestReceiver,
};
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::{DocumentV2, Number};
use bytes::Bytes;
use http_body::{Body, Frame};
use std::convert::Infallible;
use std::error::Error;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::UNIX_EPOCH;

// Returns a client for the streams test model, with `config` layered over the test config.
fn streams_client(config: crate::config::Builder) -> DynamicClient {
    let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
    DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/streams.json"))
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

// Returns a client for the streams test model. The HTTP client captures the request and
// returns an empty 200 response.
fn capturing_client() -> (DynamicClient, CaptureRequestReceiver) {
    let (http_client, request) = capture_request(None);
    (
        streams_client(Config::builder().http_client(http_client)),
        request,
    )
}

fn key(key: &str) -> DocumentV2 {
    object([("key", DocumentV2::String(key.to_owned()))])
}

// `OneShot` is a one-shot body of unknown length. The orchestrator can't clone it for a retry.
// Polling it sets `polled`.
pub(super) struct OneShot {
    pub(super) data: Option<Bytes>,
    pub(super) polled: Arc<AtomicBool>,
}

impl OneShot {
    fn body(data: &'static [u8], polled: Arc<AtomicBool>) -> SdkBody {
        SdkBody::from_body_1_x(OneShot {
            data: Some(Bytes::from_static(data)),
            polled,
        })
    }
}

impl Body for OneShot {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let this = self.get_mut();
        this.polled.store(true, Ordering::SeqCst);
        Poll::Ready(this.data.take().map(|data| Ok(Frame::data(data))))
    }
}

pub(super) async fn collect(body: impl Into<ByteStream>) -> Bytes {
    body.into().collect().await.unwrap().into_bytes()
}

#[tokio::test]
async fn an_upload_sends_the_payload_with_its_length_and_the_default_content_type() {
    let (client, request) = capturing_client();
    client
        .call("PutObject")
        .input(key("a"))
        .payload(b"hello".to_vec())
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    assert_eq!("https://example.com/objects/a", request.uri());
    let headers = request.headers();
    assert_eq!(
        Some("application/octet-stream"),
        headers.get("content-type")
    );
    assert_eq!(Some("5"), headers.get("content-length"));
    assert_eq!(Some(&b"hello"[..]), request.body().bytes());
}

#[tokio::test]
async fn an_upload_sends_the_media_type_of_the_blob_as_the_content_type() {
    let (client, request) = capturing_client();
    client
        .call("PutImage")
        .input(key("a"))
        .payload(b"png".to_vec())
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    assert_eq!(Some("image/png"), request.headers().get("content-type"));
}

#[tokio::test]
async fn header_bound_members_set_the_content_headers() {
    let (client, request) = capturing_client();
    let input = object([
        ("key", DocumentV2::String("a".to_owned())),
        ("contentType", DocumentV2::String("text/plain".to_owned())),
        ("contentLength", DocumentV2::Number(Number::PosInt(5))),
    ]);
    // The payload has no known length, as in an upload from a stream, so only the member sets
    // `Content-Length`.
    client
        .call("PutObject")
        .input(input)
        .payload(OneShot::body(b"hello", Arc::default()))
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    let headers = request.headers();
    assert_eq!(Some("text/plain"), headers.get("content-type"));
    assert_eq!(Some("5"), headers.get("content-length"));
}

#[tokio::test]
async fn an_upload_without_a_payload_sends_an_empty_body() {
    let (client, request) = capturing_client();
    client
        .call("PutObject")
        .input(key("a"))
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    let headers = request.headers();
    assert_eq!(
        Some("application/octet-stream"),
        headers.get("content-type")
    );
    assert_eq!(Some("0"), headers.get("content-length"));
    assert_eq!(Some(&b""[..]), request.body().bytes());
}

#[tokio::test]
async fn a_payload_of_unknown_length_streams_without_a_content_length() {
    let (client, request) = capturing_client();
    let polled = Arc::new(AtomicBool::new(false));
    client
        .call("PutObject")
        .input(key("a"))
        .payload(OneShot::body(b"hello", polled.clone()))
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    assert_eq!(None, request.headers().get("content-length"));
    assert!(!polled.load(Ordering::SeqCst), "the body was buffered");
    assert_eq!(&b"hello"[..], collect(request.into_body()).await);
}

#[tokio::test]
async fn a_payload_for_an_operation_without_a_streaming_blob_fails_and_sends_nothing() {
    for (operation, input) in [("DeleteObject", key("a")), ("PublishEvents", object([]))] {
        let (client, request) = capturing_client();
        let err = client
            .call(operation)
            .input(input)
            .payload(b"hello".to_vec())
            .send()
            .await
            .unwrap_err();
        assert!(matches!(err, SdkError::ConstructionFailure(_)), "{err:?}");
        let unexpected = err
            .source()
            .and_then(|source| source.downcast_ref::<UnexpectedPayload>())
            .expect("the source is `UnexpectedPayload`");
        assert_eq!(
            format!("example.streams#{operation}"),
            unexpected.0.as_str()
        );
        request.expect_no_request();
    }
}

#[tokio::test]
async fn a_streaming_member_in_the_input_document_fails() {
    let body = object([
        ("key", DocumentV2::String("a".to_owned())),
        ("body", DocumentV2::Blob(b"hi".to_vec())),
    ]);
    let note = object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )]);
    let events = object([("events", note)]);
    for (operation, member, input) in [
        ("PutObject", "body", body),
        ("PublishEvents", "events", events),
    ] {
        let (client, request) = capturing_client();
        let err = client
            .call(operation)
            .input(input)
            .send()
            .await
            .unwrap_err();
        let source = err.source().expect("the error has a source");
        let input_error = source
            .downcast_ref::<InputError>()
            .expect("the source is `InputError`");
        assert_eq!(format!("/{member}"), input_error.path());
        assert_eq!(&InputErrorKind::Unsupported, input_error.kind());
        request.expect_no_request();
    }
}

// Returns a client for the streams test model. Each response has `status`, `headers`, and a
// one-shot body of `body`. Polling a body sets the returned flag.
fn responding_client(
    status: u16,
    headers: &'static [(&'static str, &'static str)],
    body: &'static [u8],
) -> (DynamicClient, Arc<AtomicBool>) {
    let polled = Arc::new(AtomicBool::new(false));
    let flag = polled.clone();
    let http_client = infallible_client_fn(move |_| {
        let mut response = http::Response::builder().status(status);
        for (name, value) in headers {
            response = response.header(*name, *value);
        }
        response.body(OneShot::body(body, flag.clone())).unwrap()
    });
    (
        streams_client(Config::builder().http_client(http_client)),
        polled,
    )
}

#[tokio::test]
async fn a_download_has_the_output_members_and_the_payload() {
    let headers = &[("content-type", "text/plain")];
    let (client, _polled) = responding_client(200, headers, b"hello");
    let mut output = client
        .call("GetObject")
        .input(key("a"))
        .send()
        .await
        .unwrap();
    assert!(output.take_events().is_none());
    let payload = output.take_payload().expect("the output has a payload");
    assert_eq!(&b"hello"[..], collect(payload).await);
    assert!(output.take_payload().is_none());
    let members = object([("contentType", DocumentV2::String("text/plain".to_owned()))]);
    assert_eq!(&members, output.members());
}

#[tokio::test]
async fn a_download_returns_before_the_body_is_read() {
    let (client, polled) = responding_client(200, &[], b"hello");
    let mut output = client
        .call("GetObject")
        .input(key("a"))
        .send()
        .await
        .unwrap();
    assert!(!polled.load(Ordering::SeqCst), "the body was read");
    let payload = output.take_payload().expect("the output has a payload");
    assert_eq!(&b"hello"[..], collect(payload).await);
}

#[tokio::test]
async fn an_error_response_to_a_download_is_a_modeled_error() {
    let headers = &[("x-amzn-errortype", "NoSuchKey")];
    let (client, _polled) = responding_client(404, headers, br#"{"message":"no key"}"#);
    let err = client
        .call("GetObject")
        .input(key("a"))
        .send()
        .await
        .unwrap_err();
    let err = err
        .as_service_error()
        .expect("the response is a service error");
    assert_eq!(Some("NoSuchKey"), err.code());
    assert_eq!(Some("no key"), err.message());
}

// Returns the bodies of the requests that one upload of `payload` sends, when each request gets
// a 503 response. The client makes at most 2 attempts.
async fn retried_bodies(payload: ByteStream) -> Vec<Option<Vec<u8>>> {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let sent = bodies.clone();
    let http_client = infallible_client_fn(move |request: http::Request<SdkBody>| {
        let body = request.body().bytes().map(<[u8]>::to_vec);
        sent.lock().unwrap().push(body);
        http::Response::builder()
            .status(503)
            .body(SdkBody::empty())
            .unwrap()
    });
    let config = Config::builder()
        .http_client(http_client)
        .retry_config(RetryConfig::standard().with_max_attempts(2));
    streams_client(config)
        .call("PutObject")
        .input(key("a"))
        .payload(payload)
        .send()
        .await
        .unwrap_err();
    let bodies = bodies.lock().unwrap().clone();
    bodies
}

#[tokio::test]
async fn a_retry_resends_a_payload_that_can_be_cloned() {
    let hello = Some(b"hello".to_vec());
    let bodies = retried_bodies(ByteStream::from(b"hello".to_vec())).await;
    assert_eq!(vec![hello.clone(), hello], bodies);
}

#[tokio::test]
async fn a_call_with_a_one_shot_payload_makes_one_attempt() {
    let bodies = retried_bodies(OneShot::body(b"hello", Arc::default()).into()).await;
    assert_eq!(vec![None], bodies);
}

#[tokio::test]
async fn an_input_event_stream_sends_its_frames_without_a_content_length() {
    let (client, request) = capturing_client();
    let events = vec![
        object([(
            "note",
            object([("text", DocumentV2::String("hi".to_owned()))]),
        )]),
        object([(
            "note",
            object([("text", DocumentV2::String("bye".to_owned()))]),
        )]),
    ];
    client
        .call("PublishEvents")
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
    let body = collect(request.into_body()).await;
    let mut body = body;
    let first = read_message_from(&mut body).unwrap();
    assert_eq!(br#"{"text":"hi"}"#, first.payload().as_ref());
    let second = read_message_from(&mut body).unwrap();
    assert_eq!(br#"{"text":"bye"}"#, second.payload().as_ref());
    assert!(body.is_empty(), "an unsigned stream has no end frame");
}

#[tokio::test]
async fn an_input_event_stream_needs_events() {
    let (client, request) = capturing_client();
    let err = client.call("PublishEvents").send().await.unwrap_err();
    assert!(matches!(err, SdkError::ConstructionFailure(_)), "{err:?}");
    let source = err.source().expect("the error has a source");
    assert!(source.downcast_ref::<MissingEvents>().is_some());
    request.expect_no_request();
}

#[tokio::test]
async fn events_for_an_operation_without_an_input_event_stream_fail() {
    let (client, request) = capturing_client();
    let events = vec![object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )])];
    let err = client
        .call("PutObject")
        .input(key("a"))
        .events(event_sender(events))
        .send()
        .await
        .unwrap_err();
    assert!(matches!(err, SdkError::ConstructionFailure(_)), "{err:?}");
    let source = err.source().expect("the error has a source");
    assert!(source.downcast_ref::<UnexpectedEvents>().is_some());
    request.expect_no_request();
}

#[tokio::test]
async fn an_input_event_stream_makes_one_attempt() {
    let attempts = Arc::new(Mutex::new(0));
    let seen = attempts.clone();
    let http_client = infallible_client_fn(move |_| {
        *seen.lock().unwrap() += 1;
        http::Response::builder()
            .status(503)
            .body(SdkBody::empty())
            .unwrap()
    });
    let client = streams_client(
        Config::builder()
            .http_client(http_client)
            .retry_config(RetryConfig::standard().with_max_attempts(2)),
    );
    let events = vec![object([(
        "note",
        object([("text", DocumentV2::String("hi".to_owned()))]),
    )])];
    client
        .call("PublishEvents")
        .events(event_sender(events))
        .send()
        .await
        .unwrap_err();
    assert_eq!(1, *attempts.lock().unwrap());
}
