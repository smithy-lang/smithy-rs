/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![cfg(feature = "s3")]

use aws_credential_types::Credentials;
use aws_smithy_dynamic_client::config::{
    BehaviorVersion, Config, EndpointParam, EndpointParams, Region, RetryConfig,
};
use aws_smithy_dynamic_client::DynamicClient;
use aws_smithy_http_client::test_util::{capture_request, infallible_client_fn};
use aws_smithy_runtime_api::client::http::HttpClient;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::{DateTime, DocumentV2};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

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

#[test]
fn an_s3_client_without_the_plugin_fails_to_build() {
    let (http_client, _) = capture_request(None);
    let result = DynamicClient::builder()
        .model_file(s3_model())
        .config(config(http_client))
        .build();
    assert!(result.is_err());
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

#[tokio::test]
async fn requests_carry_the_content_sha256_header() {
    let (http_client, request) = capture_request(None);
    let _ = s3(http_client)
        .call("GetObject")
        .input(object(&[("Bucket", "cafe"), ("Key", "beans.txt")]))
        .send()
        .await;
    assert!(request
        .expect_request()
        .headers()
        .get("x-amz-content-sha256")
        .is_some());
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
