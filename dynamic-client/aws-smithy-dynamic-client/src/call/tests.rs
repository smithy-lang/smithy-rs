/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::*;
use crate::config::{BehaviorVersion, Config};
use crate::error::{InputError, InputErrorKind, OperationNotFound};
use aws_smithy_async::test_util::instant_time_and_sleep;
use aws_smithy_http_client::test_util::{
    capture_request, infallible_client_fn, CaptureRequestReceiver,
};
use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::{BigDecimal, BigInteger, DateTime, DocumentV2, Number};
use std::error::Error;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::UNIX_EPOCH;

mod aws_sdk;
#[cfg(feature = "aws")]
mod checksum;
mod compression;
mod config_override;
mod errors;
mod events;
mod idempotency;
mod input;
mod operation_plugin;
mod retries;
mod streaming;
mod struct_value;

// Returns a client for the Sprockets test model. The HTTP client captures the request and
// returns one response.
fn client(status: u16, body: &'static str) -> (DynamicClient, CaptureRequestReceiver) {
    let response = http::Response::builder()
        .status(status)
        .body(SdkBody::from(body))
        .unwrap();
    let (http_client, request) = capture_request(Some(response));
    let client = client_with(Config::builder().http_client(http_client));
    (client, request)
}

// Returns a client for the Sprockets test model, with `config` layered over the test
// config. The test config has an HTTP client that returns `{"id":"1"}` to every request.
fn client_with(config: crate::config::Builder) -> DynamicClient {
    let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(r#"{"id":"1"}"#))
            .unwrap()
    });
    // TODO(dynamic-client): Remove this plugin once the endpoint comes from the model.
    let endpoint = StaticRuntimePlugin::new().with_runtime_components(
        RuntimeComponentsBuilder::new("TestEndpoint")
            .with_endpoint_resolver(Some(StaticUriEndpointResolver::uri("https://example.com"))),
    );
    DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/sprockets.json"))
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .sleep_impl(sleep)
                .runtime_plugin(endpoint),
        )
        .config(config)
        .build()
        .unwrap()
}

fn sprocket(id: &str) -> DocumentV2 {
    DocumentV2::Object([("id".to_owned(), DocumentV2::String(id.to_owned()))].into())
}

// Returns an input event stream over `events`.
pub(super) fn event_sender(events: Vec<DocumentV2>) -> EventSender {
    EventSender::unfold(events.into_iter(), |mut events| async move {
        events.next().map(|event| (event, events))
    })
}
fn object<const N: usize>(members: [(&str, DocumentV2); N]) -> DocumentV2 {
    DocumentV2::Object(
        members
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}

#[tokio::test]
async fn a_call_with_no_input_returns_the_output_members() {
    let (client, request) = client(200, r#"{"id":"1"}"#);
    let output = client.call("CreateSprocket").send().await.unwrap();
    assert_eq!(&sprocket("1"), output.members());
    let request = request.expect_request();
    assert_eq!(
        Some("Sprockets.CreateSprocket"),
        request.headers().get("x-amz-target")
    );
    assert_eq!(Some(&b"{}"[..]), request.body().bytes());
}

#[tokio::test]
async fn a_call_sends_the_input_members() {
    let (client, request) = client(200, r#"{"id":"1"}"#);
    let output = client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap();
    assert_eq!(sprocket("1"), output.into_members());
    let request = request.expect_request();
    assert_eq!(Some(&br#"{"id":"1"}"#[..]), request.body().bytes());
}

#[tokio::test]
async fn a_call_to_an_unknown_operation_fails_and_sends_nothing() {
    let (client, request) = client(200, "{}");
    let err = client.call("DeleteSprocket").send().await.unwrap_err();
    assert!(matches!(err, SdkError::ConstructionFailure(_)), "{err:?}");
    let source = err.source().expect("the error has a source");
    let not_found = source
        .downcast_ref::<OperationNotFound>()
        .expect("the source is `OperationNotFound`");
    assert_eq!("DeleteSprocket", not_found.operation());
    assert_eq!("smithy.example#Sprockets", not_found.service().as_str());
    request.expect_no_request();
}

#[tokio::test]
async fn an_input_of_the_wrong_type_fails_and_sends_nothing() {
    let (client, request) = client(200, "{}");
    let input =
        DocumentV2::Object([("id".to_owned(), DocumentV2::Number(Number::PosInt(1)))].into());
    let err = client
        .call("GetSprocket")
        .input(input)
        .send()
        .await
        .unwrap_err();
    assert!(matches!(err, SdkError::ConstructionFailure(_)), "{err:?}");
    let source = err.source().expect("the error has a source");
    let input_error = source
        .downcast_ref::<InputError>()
        .expect("the source is `InputError`");
    assert_eq!("/id", input_error.path());
    assert_eq!(&InputErrorKind::WrongType, input_error.kind());
    request.expect_no_request();
}

#[tokio::test]
async fn an_error_response_keeps_its_code_and_message() {
    let (client, _request) = client(
        400,
        r#"{"__type":"smithy.example#InvalidSprocketId","message":"bad id"}"#,
    );
    let err = client
        .call("GetSprocket")
        .input(sprocket("?"))
        .send()
        .await
        .unwrap_err();
    let err = err
        .as_service_error()
        .expect("the response is a service error");
    assert_eq!(Some("InvalidSprocketId"), err.code());
    assert_eq!(Some("bad id"), err.message());
}

#[tokio::test]
async fn missing_required_members_get_zero_values() {
    let (client, _request) = client(200, "{}");
    let output = client.call("DescribeSprocket").send().await.unwrap();
    let unset = || DocumentV2::String("no value was set".to_owned());
    let expected = object([
        ("name", DocumentV2::String(String::new())),
        ("color", unset()),
        ("legacyColor", unset()),
        ("count", DocumentV2::Number(Number::PosInt(0))),
        ("weight", DocumentV2::Number(Number::Float(0.0))),
        ("active", DocumentV2::Bool(false)),
        ("tags", DocumentV2::Array(Vec::new())),
        ("labels", object([])),
        ("extra", DocumentV2::Null),
        ("owner", object([("id", DocumentV2::String(String::new()))])),
        ("checksum", DocumentV2::Blob(Vec::new())),
        ("createdAt", DocumentV2::Timestamp(DateTime::from_secs(0))),
        ("total", DocumentV2::BigInteger(BigInteger::default())),
        ("ratio", DocumentV2::BigDecimal(BigDecimal::default())),
        ("size", DocumentV2::Number(Number::PosInt(7))),
        ("stamp", DocumentV2::Blob(b"hi".to_vec())),
        (
            "since",
            DocumentV2::Timestamp(DateTime::from_secs(1_700_000_000)),
        ),
        (
            "limit",
            DocumentV2::BigInteger(BigInteger::from_str("10").unwrap()),
        ),
        (
            "rate",
            DocumentV2::BigDecimal(BigDecimal::from_str("0.5").unwrap()),
        ),
    ]);
    assert_eq!(&expected, output.members());
}

#[tokio::test]
async fn an_output_has_its_blob_timestamp_and_big_number_members() {
    let body = r#"{"checksum":"aGk=","createdAt":1700000000.5,"total":123456789012345678901234567890,"ratio":0.1000000000000000000001}"#;
    let (client, _request) = client(200, body);
    let output = client.call("DescribeSprocket").send().await.unwrap();
    let members = output.members().as_object().unwrap();
    assert_eq!(
        Some(&DocumentV2::Blob(b"hi".to_vec())),
        members.get("checksum")
    );
    assert_eq!(
        Some(&DocumentV2::Timestamp(DateTime::from_secs_f64(
            1_700_000_000.5
        ))),
        members.get("createdAt")
    );
    let total = BigInteger::from_str("123456789012345678901234567890").unwrap();
    assert_eq!(Some(&DocumentV2::BigInteger(total)), members.get("total"));
    let ratio = BigDecimal::from_str("0.1000000000000000000001").unwrap();
    assert_eq!(Some(&DocumentV2::BigDecimal(ratio)), members.get("ratio"));
}

#[tokio::test]
async fn a_call_sends_blob_timestamp_and_big_number_members() {
    let (client, request) = client(200, r#"{"id":"1"}"#);
    let input = object([
        ("id", DocumentV2::String("1".to_owned())),
        ("data", DocumentV2::Blob(b"hi".to_vec())),
        ("at", DocumentV2::String("2023-11-14T22:13:20Z".to_owned())),
        (
            "big",
            DocumentV2::BigInteger(BigInteger::from_str("123456789012345678901234567890").unwrap()),
        ),
        (
            "exact",
            DocumentV2::BigDecimal(BigDecimal::from_str("0.1000000000000000000001").unwrap()),
        ),
    ]);
    client
        .call("UpdateSprocket")
        .input(input)
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    let body = std::str::from_utf8(request.body().bytes().unwrap()).unwrap();
    assert_eq!(
        r#"{"id":"1","data":"aGk=","at":1700000000,"big":123456789012345678901234567890,"exact":0.1000000000000000000001}"#,
        body
    );
}

#[tokio::test]
async fn a_present_nested_structure_gets_its_required_members() {
    let (client, _request) = client(200, r#"{"owner":{"email":"a@b.c"}}"#);
    let output = client.call("DescribeSprocket").send().await.unwrap();
    let owner = object([
        ("id", DocumentV2::String(String::new())),
        ("email", DocumentV2::String("a@b.c".to_owned())),
    ]);
    let members = output.members().as_object().unwrap();
    assert_eq!(Some(&owner), members.get("owner"));
    assert_eq!(None, members.get("note"));
}

#[tokio::test]
async fn the_output_has_its_http_bound_members() {
    let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(200)
            .header("x-color", "red")
            .header("x-meta-size", "large")
            .body(SdkBody::from(r#"{"name":"bolt"}"#))
            .unwrap()
    });
    let endpoint = StaticRuntimePlugin::new().with_runtime_components(
        RuntimeComponentsBuilder::new("TestEndpoint")
            .with_endpoint_resolver(Some(StaticUriEndpointResolver::uri("https://example.com"))),
    );
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/widgets.json"))
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .sleep_impl(sleep)
                .runtime_plugin(endpoint),
        )
        .build()
        .unwrap();
    let output = client
        .call("GetWidget")
        .input(object([("id", DocumentV2::String("w1".to_owned()))]))
        .send()
        .await
        .unwrap();
    let expected = object([
        ("color", DocumentV2::String("red".to_owned())),
        (
            "meta",
            object([("size", DocumentV2::String("large".to_owned()))]),
        ),
        ("status", DocumentV2::Number(Number::PosInt(200))),
        ("name", DocumentV2::String("bolt".to_owned())),
    ]);
    assert_eq!(&expected, output.members());
}
