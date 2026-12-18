/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{client_with, object, sprocket};
use crate::config::{BehaviorVersion, Config, StalledStreamProtectionConfig};
use crate::DynamicClient;
use aws_smithy_async::test_util::tick_advance_sleep::{
    tick_advance_time_and_sleep, TickAdvanceTime,
};
use aws_smithy_http_client::test_util::{infallible_client_fn, NeverClient};
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::client::http::HttpClient;
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::RuntimePlugin;
use aws_smithy_types::body::SdkBody;
use bytes::Bytes;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

// Returns whether the operation plugin of `operation` adds the stalled-stream interceptor.
fn has_stalled_stream_protection(client: &DynamicClient, operation: &str) -> bool {
    let index = client.operation_index(operation).unwrap();
    let plugin = client.operation_plugin(index);
    let current = RuntimeComponentsBuilder::new("Test");
    let components = plugin.runtime_components(&current);
    let found = components
        .interceptors()
        .any(|interceptor| interceptor.name() == "StalledStreamProtectionInterceptor");
    found
}

// Returns a client for `service` of the model `model`, with no transport.
fn model_client(model: &str, service: &str) -> DynamicClient {
    DynamicClient::builder()
        .model_file(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/models")
                .join(model),
        )
        .service(ShapeId::new(service).unwrap())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(NeverClient::new())
                .endpoint_url("https://example.com")
                .runtime_plugin(crate::client::customization::test_claims(
                    &ShapeId::new(service).unwrap(),
                )),
        )
        .build()
        .unwrap()
}

// Returns a response body that stays pending until the test sends it data.
fn channel_body() -> (
    SdkBody,
    tokio::sync::mpsc::Sender<Bytes>,
    tokio::sync::mpsc::UnboundedReceiver<()>,
) {
    let (body_tx, mut body_rx) = tokio::sync::mpsc::channel::<Bytes>(1);
    let (first_poll_tx, first_poll_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut first_poll = Some(first_poll_tx);
    let stream = futures_util::stream::poll_fn(
        move |cx| -> Poll<Option<Result<http_body::Frame<Bytes>, Infallible>>> {
            if let Some(tx) = first_poll.take() {
                let _ = tx.send(());
            }
            match body_rx.poll_recv(cx) {
                Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(http_body::Frame::data(bytes)))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            }
        },
    );
    (
        SdkBody::from_body_1_x(http_body_util::StreamBody::new(stream)),
        body_tx,
        first_poll_rx,
    )
}

// Returns a client for `Normal` of the stalled test model and its time source, with a one-second
// stall grace period.
fn stalled_test_client(http_client: impl HttpClient + 'static) -> (DynamicClient, TickAdvanceTime) {
    let (time, sleep) = tick_advance_time_and_sleep();
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/stalled.json"))
        .service(ShapeId::new("example.stalled#Stalled").unwrap())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .endpoint_url("https://example.com")
                .time_source(time.clone())
                .sleep_impl(sleep)
                .stalled_stream_protection(
                    StalledStreamProtectionConfig::enabled()
                        .grace_period(Duration::from_secs(1))
                        .build(),
                ),
        )
        .build()
        .unwrap();
    (client, time)
}

// Returns whether the operation plugin of `operation` stores `SensitiveOutput`.
fn has_sensitive_output(client: &DynamicClient, operation: &str) -> bool {
    use aws_smithy_runtime_api::client::orchestrator::SensitiveOutput;
    use aws_smithy_runtime_api::client::runtime_plugin::RuntimePlugin;
    let index = client.operation_index(operation).unwrap();
    let layer = client.operation_plugin(index).config().unwrap();
    layer.load::<SensitiveOutput>().is_some()
}

#[test]
fn an_output_that_reaches_a_sensitive_shape_hides_the_response_body() {
    let client = client_with(Config::builder());
    assert!(has_sensitive_output(&client, "GetSprocketSecret"));
}

#[test]
fn an_output_with_no_sensitive_shape_keeps_the_response_body() {
    let client = client_with(Config::builder());
    assert!(!has_sensitive_output(&client, "GetSprocket"));
}

// The orchestrator logs a response body before the response deserializer reads it, for a success
// or an error. Without `SensitiveOutput`, a `@sensitive` value in an output structure or an error
// reaches the trace log. Generated clients have the same bug, because `SensitiveIndex` also skips
// the output structure itself and never follows errors.
// TODO(aws-smithy-lang): Enable this test once `operation_plugin` reads a `SensitiveIndex` from
// aws-smithy-lang that covers the three cases below.
#[ignore]
#[test]
fn a_sensitive_output_structure_or_error_hides_the_response_body() {
    let client = |service: &str| {
        DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/sensitive.json"),
            )
            .service(ShapeId::new(service).unwrap())
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(NeverClient::new())
                    .endpoint_url("https://example.com"),
            )
            .build()
            .unwrap()
    };
    let cases = [
        // The output structure has `@sensitive`.
        ("smithy.example#Vaults", "GetVault"),
        // An operation error reaches a `@sensitive` shape.
        ("smithy.example#Vaults", "OpenVault"),
        // A service error reaches a `@sensitive` shape.
        ("smithy.example#Lockers", "GetLocker"),
    ];
    let logged: Vec<_> = cases
        .into_iter()
        .filter(|(service, operation)| !has_sensitive_output(&client(service), operation))
        .collect();
    assert!(logged.is_empty(), "{logged:?}");
}

#[tokio::test]
async fn an_operation_plugin_is_built_on_the_first_call_and_kept() {
    let client = client_with(Config::builder());
    let get = client.operation_index("GetSprocket").unwrap();
    let create = client.operation_index("CreateSprocket").unwrap();
    assert!(client.state.operation_plugins[get].get().is_none());
    client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap();
    assert!(client.state.operation_plugins[get].get().is_some());
    assert!(client.state.operation_plugins[create].get().is_none());
}

#[test]
fn an_ordinary_operation_has_stalled_stream_protection() {
    let client = client_with(Config::builder());
    assert!(has_stalled_stream_protection(&client, "GetSprocket"));
}

#[test]
fn an_event_stream_operation_has_no_stalled_stream_protection() {
    let client = model_client("events.json", "example.events#Topics");
    assert!(!has_stalled_stream_protection(&client, "PublishTopic"));
    assert!(!has_stalled_stream_protection(&client, "WatchTopic"));
    assert!(!has_stalled_stream_protection(&client, "SyncTopic"));
}

#[test]
fn a_long_running_operation_has_no_stalled_stream_protection() {
    let lambda = model_client("stalled.json", "com.amazonaws.lambda#Lambda");
    assert!(!has_stalled_stream_protection(&lambda, "Invoke"));
    assert!(!has_stalled_stream_protection(&lambda, "InvokeAsync"));

    let s3 = model_client("stalled.json", "com.amazonaws.s3#AmazonS3");
    assert!(!has_stalled_stream_protection(&s3, "CopyObject"));
}

#[tokio::test]
async fn a_stalled_response_body_fails_the_call() {
    let (body, body_tx, mut first_poll) = channel_body();
    let body = Arc::new(Mutex::new(Some(body)));
    let http_client = infallible_client_fn(move |_| {
        let body = body.lock().unwrap().take().unwrap();
        http::Response::builder().status(200).body(body).unwrap()
    });
    let (client, time) = stalled_test_client(http_client);
    let ticker = tokio::spawn(async move {
        first_poll.recv().await;
        time.tick(Duration::from_secs(10)).await;
        time.tick(Duration::from_secs(1)).await;
        let _ = body_tx
            .send(Bytes::from_static(b"{\"value\":\"ok\"}"))
            .await;
    });
    let err = client
        .call("Normal")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap_err();
    ticker.await.unwrap();
    assert!(matches!(err, SdkError::ResponseError(_)), "{err:?}");
}

#[tokio::test]
async fn a_response_body_within_the_grace_period_succeeds() {
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(r#"{"value":"ok"}"#))
            .unwrap()
    });
    let (client, _) = stalled_test_client(http_client);
    let output = client
        .call("Normal")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap();
    let members = object([("value", "ok".into())]);
    assert_eq!(&members, output.members());
}
