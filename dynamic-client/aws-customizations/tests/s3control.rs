/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![cfg(feature = "s3control")]

use aws_credential_types::Credentials;
use aws_customizations::s3control::USE_ARN_REGION;
use aws_smithy_dynamic_client::config::{BehaviorVersion, Config, EndpointParams, Region};
use aws_smithy_dynamic_client::DynamicClient;
use aws_smithy_http_client::test_util::{capture_request, infallible_client_fn};
use aws_smithy_runtime_api::client::http::HttpClient;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::DocumentV2;
use std::path::PathBuf;

const ACCOUNT_ID: &str = "123456789012";

fn model() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models/s3-control.json")
}

fn config(http_client: impl HttpClient + 'static) -> Config {
    Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(http_client)
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::for_tests())
        .build()
}

fn client(config: Config) -> DynamicClient {
    DynamicClient::builder()
        .model_file(model())
        .config(config)
        .config(Config::builder().runtime_plugin(aws_customizations::s3control::plugin()))
        .build()
        .unwrap()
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
fn an_s3_control_client_without_the_plugin_fails_to_build() {
    let (http_client, _) = capture_request(None);
    let result = DynamicClient::builder()
        .model_file(model())
        .config(config(http_client))
        .build();
    assert!(result.is_err());
}

#[tokio::test]
async fn the_account_id_prefixes_the_host_once() {
    let (http_client, request) = capture_request(None);
    let client = client(config(http_client));
    let _ = client
        .call("GetPublicAccessBlock")
        .input(object(&[("AccountId", ACCOUNT_ID)]))
        .send()
        .await;
    let request = request.expect_request();
    assert_eq!(
        concat!(
            "https://123456789012.s3-control.us-east-1.amazonaws.com",
            "/v20180820/configuration/publicAccessBlock"
        ),
        request.uri()
    );
    assert!(request.headers().get("x-amz-content-sha256").is_some());
}

#[tokio::test]
async fn an_operation_with_a_required_checksum_sends_content_md5() {
    let (http_client, request) = capture_request(None);
    let client = client(config(http_client));
    let input = DocumentV2::Object(
        [
            (
                "AccountId".to_owned(),
                DocumentV2::String(ACCOUNT_ID.to_owned()),
            ),
            (
                "Bucket".to_owned(),
                DocumentV2::String(
                    concat!(
                        "arn:aws:s3-outposts:us-west-2:123456789012:outpost:",
                        "op-01234567890123456:bucket:b"
                    )
                    .to_owned(),
                ),
            ),
            (
                "Tagging".to_owned(),
                DocumentV2::Object(
                    [(
                        "TagSet".to_owned(),
                        DocumentV2::Array(vec![object(&[("Key", "k"), ("Value", "v")])]),
                    )]
                    .into(),
                ),
            ),
        ]
        .into(),
    );
    let _ = client.call("PutBucketTagging").input(input).send().await;
    let request = request.expect_request();
    assert!(request.headers().get("content-md5").is_some());
}

#[tokio::test]
async fn a_required_checksum_covers_an_empty_body() {
    let (http_client, request) = capture_request(None);
    let client = client(config(http_client));
    let _ = client
        .call("GetAccessGrantsInstance")
        .input(object(&[("AccountId", ACCOUNT_ID)]))
        .send()
        .await;
    let request = request.expect_request();
    assert_eq!(
        Some("1B2M2Y8AsgTpgAmY7PhCfg=="),
        request.headers().get("content-md5")
    );
}

#[tokio::test]
async fn omitted_public_access_block_settings_stay_absent() {
    let http_client = infallible_client_fn(|_| {
        http::Response::builder()
            .status(200)
            .body(SdkBody::from(
                "<PublicAccessBlockConfiguration>\
                 <BlockPublicAcls>true</BlockPublicAcls>\
                 </PublicAccessBlockConfiguration>",
            ))
            .unwrap()
    });
    let output = client(config(http_client))
        .call("GetPublicAccessBlock")
        .input(object(&[("AccountId", ACCOUNT_ID)]))
        .send()
        .await
        .unwrap();
    let settings = output
        .members()
        .as_object()
        .and_then(|members| members.get("PublicAccessBlockConfiguration"))
        .and_then(DocumentV2::as_object)
        .unwrap();
    assert_eq!(
        Some(&DocumentV2::Bool(true)),
        settings.get("BlockPublicAcls")
    );
    assert!(!settings.contains_key("IgnorePublicAcls"));
    assert!(!settings.contains_key("BlockPublicPolicy"));
    assert!(!settings.contains_key("RestrictPublicBuckets"));
}

#[tokio::test]
async fn a_call_without_an_account_id_sends_no_request() {
    let (http_client, request) = capture_request(None);
    let client = client(config(http_client));
    let result = client
        .call("GetPublicAccessBlock")
        .input(object(&[]))
        .send()
        .await;
    assert!(result.is_err());
    request.expect_no_request();
}

#[tokio::test]
async fn use_arn_region_is_an_endpoint_param() {
    let (http_client, request) = capture_request(None);
    let config = Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(http_client)
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::for_tests())
        .put(EndpointParams::new().set(&USE_ARN_REGION, true))
        .build();
    let client = client(config);
    let _ = client
        .call("GetBucket")
        .input(object(&[
            ("AccountId", ACCOUNT_ID),
            (
                "Bucket",
                concat!(
                    "arn:aws:s3-outposts:us-west-2:123456789012:outpost:",
                    "op-01234567890123456:bucket:test-bucket"
                ),
            ),
        ]))
        .send()
        .await;
    let uri = request.expect_request().uri().to_string();
    assert!(uri.contains("s3-outposts.us-west-2.amazonaws.com"), "{uri}");
}

#[tokio::test]
async fn an_s3_express_access_point_uses_the_control_endpoint() {
    let (http_client, request) = capture_request(None);
    let client = client(config(http_client));
    let _ = client
        .call("GetAccessPointScope")
        .input(object(&[
            ("AccountId", ACCOUNT_ID),
            ("Name", "test-ap--usw2-az1--xa-s3"),
        ]))
        .send()
        .await;
    assert_eq!(
        concat!(
            "https://s3express-control.us-east-1.amazonaws.com",
            "/v20180820/accesspoint/test-ap--usw2-az1--xa-s3/scope"
        ),
        request.expect_request().uri()
    );
}

#[tokio::test]
async fn an_endpoint_url_keeps_the_account_prefix() {
    let (http_client, request) = capture_request(None);
    let config = Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(http_client)
        .region(Region::new("us-east-1"))
        .endpoint_url("http://localhost:9000")
        .credentials_provider(Credentials::for_tests())
        .build();
    let client = client(config);
    let _ = client
        .call("GetAccessPoint")
        .input(object(&[("AccountId", ACCOUNT_ID), ("Name", "test-ap")]))
        .send()
        .await;
    assert_eq!(
        "http://123456789012.localhost:9000/v20180820/accesspoint/test-ap",
        request.expect_request().uri()
    );
}
