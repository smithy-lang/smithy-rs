/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![cfg(feature = "s3")]

use aws_credential_types::provider::{future, ProvideCredentials};
use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    sign, PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
    UriPathNormalizationMode,
};
use aws_sigv4::sign::v4;
use aws_smithy_async::time::StaticTimeSource;
use aws_smithy_dynamic_client::config::{
    AppName, BehaviorVersion, Config, EndpointParam, EndpointParams, Region,
    RequestChecksumCalculation, RetryConfig,
};
use aws_smithy_dynamic_client::DynamicClient;
use aws_smithy_dynamic_client_api::customization::{
    ModelTransformerError, SharedModelTransformer, TransformModel,
};
use aws_smithy_http_client::test_util::{capture_request, infallible_client_fn};
use aws_smithy_lang::{Model, ShapeId};
use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::http::HttpClient;
use aws_smithy_runtime_api::client::identity::Identity;
use aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextRef;
use aws_smithy_runtime_api::client::interceptors::{Intercept, SharedInterceptor};
use aws_smithy_runtime_api::client::runtime_components::{
    RuntimeComponents, RuntimeComponentsBuilder,
};
use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::config_bag::{ConfigBag, Layer};
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::{DateTime, DocumentV2};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

fn s3_model() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models/s3.json")
}

fn config(http_client: impl HttpClient + 'static) -> Config {
    Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(http_client)
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::for_tests())
        .build()
}

fn object(members: &[(&str, &str)]) -> DocumentV2 {
    DocumentV2::Object(
        members
            .iter()
            .map(|(name, value)| ((*name).to_owned(), DocumentV2::String((*value).to_owned())))
            .collect(),
    )
}

fn streaming_body() -> ByteStream {
    ByteStream::new(SdkBody::from_body_1_x(http_body_util::Full::new(
        bytes::Bytes::from_static(b"hello"),
    )))
}

fn signature(request: &aws_smithy_runtime_api::http::Request, normalize: bool) -> String {
    let credentials = Credentials::new("AKID", "SECRET", None, None, "test");
    let identity: Identity = credentials.into();
    let mut settings = SigningSettings::default();
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    settings.uri_path_normalization_mode = if normalize {
        UriPathNormalizationMode::Enabled
    } else {
        UriPathNormalizationMode::Disabled
    };
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region("us-east-1")
        .name("s3")
        .time(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .settings(settings)
        .build()
        .unwrap()
        .into();
    let headers: Vec<(&str, &str)> = request
        .headers()
        .iter()
        .filter(|(name, _)| {
            [
                "x-amz-checksum-mode",
                "x-amz-content-sha256",
                "x-amz-date",
                "x-amz-user-agent",
            ]
            .contains(name)
        })
        .collect();
    let signable = SignableRequest::new(
        request.method(),
        request.uri(),
        headers.into_iter(),
        SignableBody::Bytes(b""),
    )
    .unwrap();
    sign(signable, &params).unwrap().signature().to_owned()
}

#[test]
fn an_s3_client_without_the_plugin_fails_to_build() {
    let (http_client, _) = capture_request(None);
    let result = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .build();
    assert!(result.is_err());
}

// A program that picks the model at run time can add the S3 plugin to a client of any service.
// The S3 transform skips the STS model.
#[test]
fn the_s3_plugin_on_a_client_of_another_service_builds() {
    let (http_client, _) = capture_request(None);
    DynamicClient::builder()
        .model_file(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models/sts.json"),
        )
        .config(config(http_client))
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap();
}

#[test]
fn the_s3_plugin_added_twice_builds() {
    let (http_client, _) = capture_request(None);
    let result = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build();
    result.unwrap();
}

#[tokio::test]
async fn the_bucket_moves_from_the_path_to_the_host() {
    let (http_client, request) = capture_request(None);
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap();
    let _ = s3
        .call("GetObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .send()
        .await;
    assert_eq!(
        "https://cafe.s3.us-east-1.amazonaws.com/beans.txt?x-id=GetObject",
        request.expect_request().uri()
    );
}

#[tokio::test]
async fn requests_carry_the_content_sha256_header() {
    let (http_client, request) = capture_request(None);
    let _ = s3(http_client)
        .call("GetObject")
        .input(head_object())
        .send()
        .await;
    assert!(request
        .expect_request()
        .headers()
        .get("x-amz-content-sha256")
        .is_some());
}

#[tokio::test]
async fn expires_keeps_the_raw_header() {
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(200)
            .header("Expires", "Wed, 21 Oct 2015 07:28:00 GMT")
            .body(SdkBody::empty())
            .unwrap()
    });
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap();
    let output = s3
        .call("HeadObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .send()
        .await
        .unwrap();
    let members = output.members().as_object().unwrap();
    assert_eq!(
        Some(&DocumentV2::Timestamp(DateTime::from_secs(1_445_412_480))),
        members.get("Expires")
    );
    assert_eq!(
        Some(&DocumentV2::String(
            "Wed, 21 Oct 2015 07:28:00 GMT".to_owned()
        )),
        members.get("ExpiresString")
    );
}

#[tokio::test]
async fn an_invalid_expires_leaves_only_the_raw_header() {
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(200)
            .header("Expires", "not a date")
            .body(SdkBody::empty())
            .unwrap()
    });
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap();
    let output = s3
        .call("HeadObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .send()
        .await
        .unwrap();
    let members = output.members().as_object().unwrap();
    assert_eq!(None, members.get("Expires"));
    assert_eq!(
        Some(&DocumentV2::String("not a date".to_owned())),
        members.get("ExpiresString")
    );
}

fn s3(http_client: impl HttpClient + 'static) -> DynamicClient {
    DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_path_style_request_has_the_bucket_once_in_the_path() {
    const FORCE_PATH_STYLE: EndpointParam<bool> = EndpointParam::from_static("ForcePathStyle");
    let (http_client, request) = capture_request(None);
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(
            Config::builder()
                .runtime_plugin(aws_customizations::s3::plugin())
                .put(EndpointParams::new().set(&FORCE_PATH_STYLE, true)),
        )
        .build()
        .unwrap();
    let _ = s3
        .call("GetObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .send()
        .await;
    assert_eq!(
        "https://s3.us-east-1.amazonaws.com/cafe/beans.txt?x-id=GetObject",
        request.expect_request().uri()
    );
}

#[tokio::test]
async fn an_operation_without_a_bucket_keeps_its_path() {
    let (http_client, request) = capture_request(None);
    let _ = s3(http_client).call("ListBuckets").send().await;
    assert_eq!(
        "https://s3.us-east-1.amazonaws.com/?x-id=ListBuckets",
        request.expect_request().uri()
    );
}

#[tokio::test]
async fn an_internal_error_is_retried() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = attempts.clone();
    let http_client = infallible_client_fn(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        // A 400 status, so only the error code makes the error retryable.
        http::Response::builder()
            .status(400)
            .body(SdkBody::from(
                "<Error><Code>InternalError</Code><Message>retry</Message></Error>",
            ))
            .unwrap()
    });
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(
            Config::builder()
                .runtime_plugin(aws_customizations::s3::plugin())
                .retry_config(
                    RetryConfig::standard()
                        .with_max_attempts(2)
                        .with_initial_backoff(Duration::from_millis(1)),
                ),
        )
        .build()
        .unwrap();
    let result = s3
        .call("GetObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .send()
        .await;
    assert!(result.is_err());
    assert_eq!(2, attempts.load(Ordering::SeqCst));
}

fn copy_object() -> DocumentV2 {
    object(&[
        ("Bucket", "cafe"),
        ("Key", "beans.txt"),
        ("CopySource", "pantry/beans.txt"),
    ])
}

// Returns a client whose HTTP client returns status 200 and `body` for each request, and
// counts the requests in `attempts`.
fn s3_with_200(body: &'static str, attempts: Arc<AtomicUsize>) -> DynamicClient {
    let http_client = infallible_client_fn(move |_| {
        attempts.fetch_add(1, Ordering::SeqCst);
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(body))
            .unwrap()
    });
    DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .config(
            Config::builder()
                .runtime_plugin(aws_customizations::s3::plugin())
                .retry_config(
                    RetryConfig::standard()
                        .with_max_attempts(2)
                        .with_initial_backoff(Duration::from_millis(1)),
                ),
        )
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_200_with_an_error_body_is_a_service_error() {
    let s3 = s3_with_200(
        "<Error><Code>AccessDenied</Code><Message>no</Message></Error>",
        Arc::default(),
    );
    let err = s3
        .call("CopyObject")
        .input(copy_object())
        .send()
        .await
        .unwrap_err();
    assert_eq!(200, err.raw_response().unwrap().status().as_u16());
    assert_eq!(Some("AccessDenied"), err.as_service_error().unwrap().code());
}

#[tokio::test]
async fn a_200_internal_error_is_retried() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let s3 = s3_with_200(
        "<Error><Code>InternalError</Code><Message>retry</Message></Error>",
        attempts.clone(),
    );
    let result = s3.call("CopyObject").input(copy_object()).send().await;
    assert!(result.is_err());
    assert_eq!(2, attempts.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_200_with_a_result_body_is_a_success() {
    let s3 = s3_with_200(
        "<CopyObjectResult><ETag>\"abc\"</ETag></CopyObjectResult>",
        Arc::default(),
    );
    s3.call("CopyObject")
        .input(copy_object())
        .send()
        .await
        .unwrap();
}

// Returns a client whose HTTP client returns `status`, `body`, and an `x-amz-id-2` header for
// each request.
fn s3_with_error(status: u16, body: &'static str) -> DynamicClient {
    s3(infallible_client_fn(move |_| {
        http::Response::builder()
            .status(status)
            .header("x-amz-id-2", "extended-id")
            .body(SdkBody::from(body))
            .unwrap()
    }))
}

fn head_object() -> DocumentV2 {
    object(&[("Bucket", "cafe"), ("Key", "beans.txt")])
}

#[tokio::test]
async fn a_404_with_an_empty_body_is_the_modeled_not_found_error() {
    let err = s3_with_error(404, "")
        .call("HeadObject")
        .input(head_object())
        .send()
        .await
        .unwrap_err();
    let err = err.as_service_error().unwrap();
    assert_eq!(Some("NotFound"), err.code());
    assert_eq!(
        Some("com.amazonaws.s3#NotFound"),
        err.shape_id().map(|id| id.as_str())
    );
}

#[tokio::test]
async fn a_404_with_an_error_code_keeps_the_code() {
    let err = s3_with_error(404, "<Error><Code>NoSuchKey</Code></Error>")
        .call("GetObject")
        .input(head_object())
        .send()
        .await
        .unwrap_err();
    assert_eq!(Some("NoSuchKey"), err.as_service_error().unwrap().code());
}

#[tokio::test]
async fn an_error_keeps_the_extended_request_id() {
    let err = s3_with_error(403, "<Error><Code>AccessDenied</Code></Error>")
        .call("GetObject")
        .input(head_object())
        .send()
        .await
        .unwrap_err();
    assert_eq!(
        Some("extended-id"),
        err.as_service_error()
            .unwrap()
            .meta()
            .extra("s3_extended_request_id")
    );
}

#[tokio::test]
async fn a_call_without_credentials_is_unsigned() {
    let (http_client, request) = capture_request(None);
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-east-1"))
                .runtime_plugin(aws_customizations::s3::plugin()),
        )
        .build()
        .unwrap();
    let _ = s3
        .call("GetObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .send()
        .await;
    assert!(request
        .expect_request()
        .headers()
        .get("authorization")
        .is_none());
}

#[tokio::test]
async fn unsigned_streaming_put_over_http_uses_unsigned_chunks() {
    let (http_client, request) = capture_request(None);
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-east-1"))
                .endpoint_url("http://localhost:9000")
                .runtime_plugin(aws_customizations::s3::plugin()),
        )
        .build()
        .unwrap();
    let _ = s3
        .call("PutObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .payload(streaming_body())
        .send()
        .await;
    let request = request.expect_request();
    assert!(request.headers().get("authorization").is_none());
    let content_length: usize = request
        .headers()
        .get("content-length")
        .unwrap()
        .parse()
        .unwrap();
    let body = http_body_util::BodyExt::collect(request.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(content_length, body.len());
    let signature = b";chunk-signature=";
    assert!(!body
        .windows(signature.len())
        .any(|window| window == signature));
    let checksum = b"x-amz-checksum-crc32:";
    assert!(body
        .windows(checksum.len())
        .any(|window| window == checksum));
    assert!(body.ends_with(b"\r\n\r\n"));
}

#[tokio::test]
async fn signed_streaming_put_over_http_signs_chunks() {
    let (http_client, request) = capture_request(None);
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-east-1"))
                .credentials_provider(Credentials::for_tests())
                .endpoint_url("http://localhost:9000")
                .runtime_plugin(aws_customizations::s3::plugin()),
        )
        .build()
        .unwrap();
    let _ = s3
        .call("PutObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .payload(streaming_body())
        .send()
        .await;
    let request = request.expect_request();
    assert_eq!(
        "STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER",
        request.headers().get("x-amz-content-sha256").unwrap()
    );
    let content_length: usize = request
        .headers()
        .get("content-length")
        .unwrap()
        .parse()
        .unwrap();
    let body = http_body_util::BodyExt::collect(request.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(content_length, body.len());
    let signature = b";chunk-signature=";
    assert!(body
        .windows(signature.len())
        .any(|window| window == signature));
    let checksum = b"x-amz-checksum-crc32:";
    assert!(body
        .windows(checksum.len())
        .any(|window| window == checksum));
    assert!(body.ends_with(b"\r\n\r\n"));
}

#[tokio::test]
async fn s3_signs_the_path_as_sent() {
    for key in ["a/../b.txt", "a//b.txt", "./b.txt"] {
        let (http_client, request) = capture_request(None);
        let s3 = DynamicClient::builder()
            .model_file(s3_model())
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .time_source(StaticTimeSource::new(
                        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                    ))
                    .region(Region::new("us-east-1"))
                    .credentials_provider(Credentials::new("AKID", "SECRET", None, None, "test"))
                    .runtime_plugin(aws_customizations::s3::plugin()),
            )
            .build()
            .unwrap();
        let _ = s3
            .call("GetObject")
            .input(object(&[("Bucket", "cafe"), ("Key", key)]))
            .send()
            .await;
        let request = request.expect_request();
        let authorization = request.headers().get("authorization").unwrap().to_owned();
        let sent = authorization.rsplit("Signature=").next().unwrap();
        assert_eq!(signature(&request, false), sent, "key: {key}");
        assert_ne!(signature(&request, true), sent, "key: {key}");
    }
}

// A custom endpoint resolver returns an endpoint with no auth schemes. The S3 plugin turns off
// double URI encoding itself, so the signed path for the key `a b.txt` is `/a%20b.txt`.
#[tokio::test]
async fn a_custom_endpoint_resolver_keeps_single_uri_encoding() {
    let (http_client, request) = capture_request(None);
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .time_source(StaticTimeSource::new(
                    UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                ))
                .region(Region::new("us-east-1"))
                .credentials_provider(Credentials::new("AKID", "SECRET", None, None, "test"))
                .endpoint_resolver(StaticUriEndpointResolver::uri(
                    "https://cafe.s3.us-east-1.amazonaws.com",
                ))
                .runtime_plugin(aws_customizations::s3::plugin()),
        )
        .build()
        .unwrap();
    let _ = s3
        .call("GetObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "a b.txt")]))
        .send()
        .await;
    let request = request.expect_request();
    let authorization = request.headers().get("authorization").unwrap().to_owned();
    let sent = authorization.rsplit("Signature=").next().unwrap();
    assert_eq!(signature(&request, false), sent, "uri: {}", request.uri());
}

#[tokio::test]
async fn delete_objects_sends_a_crc32_checksum() {
    let (http_client, request) = capture_request(None);
    let input = DocumentV2::Object(
        [
            ("Bucket".to_owned(), DocumentV2::String("cafe".to_owned())),
            (
                "Delete".to_owned(),
                DocumentV2::Object(
                    [(
                        "Objects".to_owned(),
                        DocumentV2::Array(vec![object(&[("Key", "beans.txt")])]),
                    )]
                    .into(),
                ),
            ),
        ]
        .into(),
    );
    let _ = s3(http_client)
        .call("DeleteObjects")
        .input(input)
        .send()
        .await;
    let request = request.expect_request();
    assert_eq!(
        Some("CRC32"),
        request.headers().get("x-amz-sdk-checksum-algorithm")
    );
    assert!(request.headers().get("x-amz-checksum-crc32").is_some());
}

const SESSION: &str = "<CreateSessionResult><Credentials>\
    <SessionToken>session-token</SessionToken>\
    <SecretAccessKey>session-secret</SecretAccessKey>\
    <AccessKeyId>session-akid</AccessKeyId>\
    <Expiration>2035-01-01T00:00:00Z</Expiration>\
    </Credentials></CreateSessionResult>";

// Returns a client for `http_client`, and the requests it records. A request whose URI ends in
// `?session` is a `CreateSession` call.
fn s3_express(http_client: impl HttpClient + 'static) -> DynamicClient {
    DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests()),
        )
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap()
}

#[tokio::test]
async fn an_s3_express_call_creates_one_session_for_two_calls() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let http_client = infallible_client_fn(move |request| {
        let uri = request.uri().to_string();
        let session_token = request
            .headers()
            .get("x-amz-s3session-token")
            .map(|value| value.to_str().unwrap().to_owned());
        let authorization = request
            .headers()
            .get("authorization")
            .map(|value| value.to_str().unwrap().to_owned());
        let content_sha256 = request
            .headers()
            .get("x-amz-content-sha256")
            .map(|value| value.to_str().unwrap().to_owned());
        recorded
            .lock()
            .unwrap()
            .push((uri.clone(), session_token, authorization, content_sha256));
        let body = if uri.ends_with("?session") {
            SESSION
        } else {
            ""
        };
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(body))
            .unwrap()
    });
    let s3 = s3_express(http_client);
    let input = object(&[("Bucket", "bucket--usw2-az1--x-s3"), ("Key", "beans.txt")]);
    for _ in 0..2 {
        s3.call("GetObject")
            .input(input.clone())
            .send()
            .await
            .unwrap();
    }
    let requests = requests.lock().unwrap();
    assert_eq!(
        3,
        requests.len(),
        "one CreateSession and two GetObject calls"
    );
    assert_eq!(
        "https://bucket--usw2-az1--x-s3.s3express-usw2-az1.us-west-2.amazonaws.com/?session",
        requests[0].0
    );
    assert!(requests[0]
        .2
        .as_deref()
        .unwrap()
        .contains("Credential=ANOTREAL/"));
    assert!(requests[0].3.is_some(), "CreateSession needs the header");
    for request in &requests[1..] {
        assert_eq!(
            "https://bucket--usw2-az1--x-s3.s3express-usw2-az1.us-west-2.amazonaws.com/beans.txt?x-id=GetObject",
            request.0
        );
        assert_eq!(Some("session-token"), request.1.as_deref());
        assert!(request
            .2
            .as_deref()
            .unwrap()
            .contains("Credential=session-akid/"));
    }
}

#[tokio::test]
async fn an_express_credentials_provider_skips_create_session() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let http_client = infallible_client_fn(move |request| {
        recorded.lock().unwrap().push((
            request
                .headers()
                .get("x-amz-s3session-token")
                .map(|value| value.to_str().unwrap().to_owned()),
            request
                .headers()
                .get("authorization")
                .map(|value| value.to_str().unwrap().to_owned()),
        ));
        http::Response::builder()
            .status(200)
            .body(SdkBody::empty())
            .unwrap()
    });
    let provider = Credentials::new(
        "akid",
        "secret",
        Some("custom-token".to_owned()),
        None,
        "test",
    );
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests()),
        )
        .config(Config::builder().runtime_plugin(
            aws_customizations::s3::plugin().express_credentials_provider(provider),
        ))
        .build()
        .unwrap();
    s3.call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .send()
        .await
        .unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(1, requests.len(), "no CreateSession call");
    assert_eq!(Some("custom-token"), requests[0].0.as_deref());
    assert!(requests[0]
        .1
        .as_deref()
        .unwrap()
        .contains("Credential=akid/"));
}

#[tokio::test]
async fn disable_s3_express_session_auth_uses_regular_credentials() {
    const DISABLE: EndpointParam<bool> = EndpointParam::from_static("DisableS3ExpressSessionAuth");
    let requests = Arc::new(std::sync::Mutex::new(0));
    let count = requests.clone();
    let http_client = infallible_client_fn(move |request| {
        *count.lock().unwrap() += 1;
        assert!(request.headers().get("x-amz-s3session-token").is_none());
        http::Response::builder()
            .status(200)
            .body(SdkBody::empty())
            .unwrap()
    });
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests()),
        )
        .config(
            Config::builder()
                .runtime_plugin(aws_customizations::s3::plugin())
                .put(EndpointParams::new().set(&DISABLE, true)),
        )
        .build()
        .unwrap();
    s3.call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .send()
        .await
        .unwrap();
    assert_eq!(1, *requests.lock().unwrap(), "no CreateSession call");
}

#[derive(Debug)]
struct CountInterceptor(Arc<AtomicUsize>);

impl aws_smithy_runtime_api::client::interceptors::Intercept for CountInterceptor {
    fn name(&self) -> &'static str {
        "CountInterceptor"
    }

    fn read_before_serialization(
        &self,
        _context: &aws_smithy_runtime_api::client::interceptors::context::BeforeSerializationInterceptorContextRef<'_>,
        _runtime_components: &aws_smithy_runtime_api::client::runtime_components::RuntimeComponents,
        _cfg: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<(), aws_smithy_runtime_api::box_error::BoxError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn a_per_call_config_reaches_the_child_without_user_interceptors() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let http_client = infallible_client_fn(move |request| {
        recorded.lock().unwrap().push(request.uri().to_string());
        let uri = request.uri().to_string();
        let body = if uri.ends_with("?session") {
            SESSION
        } else {
            ""
        };
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(body))
            .unwrap()
    });
    let interceptor_calls = Arc::new(AtomicUsize::new(0));
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-east-1"))
                .credentials_provider(Credentials::for_tests())
                .interceptor(CountInterceptor(interceptor_calls.clone())),
        )
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap();
    s3.call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .config_override(Config::builder().region(Region::new("us-west-2")))
        .send()
        .await
        .unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(2, requests.len(), "one CreateSession and one GetObject");
    assert!(requests[0].contains("us-west-2"), "{}", requests[0]);
    assert!(requests[0].ends_with("?session"));
    assert_eq!(
        1,
        interceptor_calls.load(Ordering::SeqCst),
        "the user interceptor runs for GetObject only"
    );
}

// Returns an HTTP client that answers a `CreateSession` call with a session, and any other call
// with an empty body.
fn session_http_client() -> impl HttpClient + 'static {
    infallible_client_fn(|request| {
        let body = if request.uri().to_string().ends_with("?session") {
            SESSION
        } else {
            ""
        };
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(body))
            .unwrap()
    })
}

// Counts the times a client applies this transform to its model.
#[derive(Debug)]
struct CountTransforms(Arc<AtomicUsize>);

impl TransformModel for CountTransforms {
    fn name(&self) -> &'static str {
        "count transforms"
    }

    fn apply(&self, model: Model, _service: &ShapeId) -> Result<Model, ModelTransformerError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(model)
    }
}

// `build()` runs a plugin's transform once. Each `CreateSession` call for a new bucket uses the
// client's transformed model.
#[tokio::test]
async fn create_session_reuses_the_transformed_model() {
    let transforms = Arc::new(AtomicUsize::new(0));
    let mut layer = Layer::new("CountTransforms");
    layer.store_append(SharedModelTransformer::new(CountTransforms(
        transforms.clone(),
    )));
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(session_http_client())
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests())
                .runtime_plugin(aws_customizations::s3::plugin())
                .runtime_plugin(StaticRuntimePlugin::new().with_config(layer.freeze())),
        )
        .build()
        .unwrap();
    for bucket in ["a--usw2-az1--x-s3", "b--usw2-az1--x-s3"] {
        s3.call("GetObject")
            .input(object(&[("Bucket", bucket), ("Key", "beans.txt")]))
            .send()
            .await
            .unwrap();
    }
    assert_eq!(1, transforms.load(Ordering::SeqCst));
}

// Counts the calls to this credentials provider.
#[derive(Debug)]
struct CountCredentials(Arc<AtomicUsize>);

impl ProvideCredentials for CountCredentials {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        self.0.fetch_add(1, Ordering::SeqCst);
        future::ProvideCredentials::ready(Ok(Credentials::for_tests()))
    }
}

// The client and its `CreateSession` calls share one identity cache, so the client resolves its
// regular credentials once.
#[tokio::test]
async fn create_session_shares_the_identity_cache_of_its_client() {
    let calls = Arc::new(AtomicUsize::new(0));
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(session_http_client())
                .region(Region::new("us-west-2"))
                .credentials_provider(CountCredentials(calls.clone()))
                .runtime_plugin(aws_customizations::s3::plugin()),
        )
        .build()
        .unwrap();
    for bucket in ["cafe", "a--usw2-az1--x-s3", "b--usw2-az1--x-s3"] {
        s3.call("GetObject")
            .input(object(&[("Bucket", bucket), ("Key", "beans.txt")]))
            .send()
            .await
            .unwrap();
    }
    assert_eq!(1, calls.load(Ordering::SeqCst));
}

// Records the URI of each request that the interceptor sees.
#[derive(Debug)]
struct RecordUris(Arc<Mutex<Vec<String>>>);

impl Intercept for RecordUris {
    fn name(&self) -> &'static str {
        "RecordUris"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _runtime_components: &RuntimeComponents,
        _cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        self.0
            .lock()
            .unwrap()
            .push(context.request().uri().to_owned());
        Ok(())
    }
}

// Returns a runtime plugin that claims no customization and adds `interceptor`.
fn user_plugin(interceptor: impl Intercept + 'static) -> StaticRuntimePlugin {
    StaticRuntimePlugin::new().with_runtime_components(
        RuntimeComponentsBuilder::new("UserPlugin")
            .with_interceptor(SharedInterceptor::new(interceptor)),
    )
}

// `CreateSession` is a call the client makes for itself. The interceptor of a runtime plugin
// that claims no customization sees only the user's `GetObject`.
#[tokio::test]
async fn create_session_runs_without_the_interceptors_of_user_plugins() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(session_http_client())
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests())
                .runtime_plugin(user_plugin(RecordUris(seen.clone())))
                .runtime_plugin(aws_customizations::s3::plugin()),
        )
        .build()
        .unwrap();
    s3.call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .send()
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(1, seen.len(), "{seen:?}");
    assert!(seen[0].ends_with("/beans.txt?x-id=GetObject"), "{seen:?}");
}

// A call's config override adds a runtime plugin that claims no customization. The plugin's
// interceptor sees only that call.
#[tokio::test]
async fn create_session_runs_without_the_interceptors_of_per_call_plugins() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    s3_express(session_http_client())
        .call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .config_override(Config::builder().runtime_plugin(user_plugin(RecordUris(seen.clone()))))
        .send()
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(1, seen.len(), "{seen:?}");
    assert!(seen[0].ends_with("/beans.txt?x-id=GetObject"), "{seen:?}");
}

// The config layer of a runtime plugin that claims no customization still reaches
// `CreateSession`. Here the layer holds an app name, and the `CreateSession` user agent carries
// that app name.
#[tokio::test]
async fn create_session_sees_the_config_layers_of_user_plugins() {
    let user_agents = Arc::new(Mutex::new(Vec::new()));
    let recorded = user_agents.clone();
    let http_client = infallible_client_fn(move |request| {
        let is_session = request.uri().to_string().ends_with("?session");
        if is_session {
            let user_agent = request
                .headers()
                .get("x-amz-user-agent")
                .map(|value| value.to_str().unwrap().to_owned());
            recorded.lock().unwrap().push(user_agent);
        }
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(if is_session { SESSION } else { "" }))
            .unwrap()
    });
    let mut layer = Layer::new("UserPlugin");
    layer.store_put(AppName::new("probe_app").unwrap());
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests())
                .runtime_plugin(StaticRuntimePlugin::new().with_config(layer.freeze()))
                .runtime_plugin(aws_customizations::s3::plugin()),
        )
        .build()
        .unwrap();
    s3.call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .send()
        .await
        .unwrap();
    let user_agents = user_agents.lock().unwrap();
    assert_eq!(1, user_agents.len(), "one CreateSession");
    let user_agent = user_agents[0].as_deref().unwrap_or_default();
    assert!(user_agent.contains("app/probe_app"), "{user_agent}");
}

#[tokio::test]
async fn a_create_session_request_uses_regular_credentials() {
    let (http_client, request) = capture_request(None);
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests_with_session_token()),
        )
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap();
    let _ = s3
        .call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .send()
        .await;
    let request = request.expect_request();
    assert!(request.headers().get("x-amz-create-session-mode").is_none());
    assert!(request.headers().get("x-amz-security-token").is_some());
    assert!(request.headers().get("x-amz-s3session-token").is_none());
}

#[tokio::test]
async fn session_auth_can_be_disabled_for_one_call() {
    const DISABLE: EndpointParam<bool> = EndpointParam::from_static("DisableS3ExpressSessionAuth");
    let (http_client, request) = capture_request(None);
    let s3 = s3_express(http_client);
    let _ = s3
        .call("GetObject")
        .input(object(&[
            ("Bucket", "bucket--usw2-az1--x-s3"),
            ("Key", "beans.txt"),
        ]))
        .config_override(Config::builder().put(EndpointParams::new().set(&DISABLE, true)))
        .send()
        .await;
    let request = request.expect_request();
    assert!(request.headers().get("x-amz-s3session-token").is_none());
    assert!(request.headers().get("x-amz-create-session-mode").is_none());
}

#[tokio::test]
async fn regular_and_express_buckets_keep_their_own_auth() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let http_client = infallible_client_fn(move |request| {
        let uri = request.uri().to_string();
        let session_token = request
            .headers()
            .get("x-amz-s3session-token")
            .map(|value| value.to_str().unwrap().to_owned());
        recorded.lock().unwrap().push((uri.clone(), session_token));
        let body = if uri.ends_with("?session") {
            SESSION
        } else {
            ""
        };
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(body))
            .unwrap()
    });
    let s3 = s3_express(http_client);
    let regular = object(&[("Bucket", "cafe"), ("Key", "beans.txt")]);
    let express = object(&[("Bucket", "bucket--usw2-az1--x-s3"), ("Key", "beans.txt")]);
    s3.call("GetObject")
        .input(express.clone())
        .send()
        .await
        .unwrap();
    s3.call("GetObject").input(regular).send().await.unwrap();
    s3.call("GetObject").input(express).send().await.unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(4, requests.len(), "one CreateSession and three calls");
    assert!(requests[0].0.ends_with("?session"));
    assert_eq!(None, requests[0].1);
    assert_eq!(Some("session-token"), requests[1].1.as_deref());
    assert!(requests[2].0.contains("cafe.s3"));
    assert_eq!(None, requests[2].1);
    assert_eq!(Some("session-token"), requests[3].1.as_deref());
}

#[tokio::test]
async fn s3_express_uses_the_operation_checksum_defaults() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let http_client = infallible_client_fn(move |request| {
        let uri = request.uri().to_string();
        let has_checksum = request
            .headers()
            .keys()
            .any(|name| name.as_str().starts_with("x-amz-checksum-"));
        let crc32 = request
            .headers()
            .get("x-amz-checksum-crc32")
            .map(|value| value.to_str().unwrap().to_owned());
        recorded
            .lock()
            .unwrap()
            .push((uri.clone(), has_checksum, crc32));
        let body = if uri.ends_with("?session") {
            SESSION
        } else {
            ""
        };
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(body))
            .unwrap()
    });
    let s3 = DynamicClient::builder()
        .model_file(s3_model())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests())
                .put(RequestChecksumCalculation::WhenRequired),
        )
        .config(Config::builder().runtime_plugin(aws_customizations::s3::plugin()))
        .build()
        .unwrap();
    let bucket = "bucket--usw2-az1--x-s3";
    let _ = s3
        .call("PutObject")
        .input(object(&[("Bucket", bucket), ("Key", "beans.txt")]))
        .send()
        .await;
    let _ = s3
        .call("DeleteObjects")
        .input(object(&[("Bucket", bucket)]))
        .send()
        .await;
    let requests = requests.lock().unwrap();
    assert_eq!(3, requests.len(), "one CreateSession and two calls");
    assert!(!requests[1].1, "PutObject has no default checksum");
    assert_eq!(Some("AAAAAA=="), requests[2].2.as_deref());
}
