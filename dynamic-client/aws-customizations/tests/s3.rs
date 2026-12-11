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
}
