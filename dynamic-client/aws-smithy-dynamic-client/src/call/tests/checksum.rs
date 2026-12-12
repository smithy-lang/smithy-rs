/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::config::{BehaviorVersion, Config, RequestChecksumCalculation};
use crate::DynamicClient;
use aws_smithy_http_client::test_util::capture_request;
use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
use aws_smithy_types::DocumentV2;
use std::path::PathBuf;

// The CRC32 of `{"data":"abc"}`, the body of each call, in base64.
const BODY_CRC32: &str = "orTF/A==";

// Calls `operation` of the checksums test model with `members` and a `data` member, on a client
// with `config` layered over the test config. Returns the request the client sent.
async fn put(
    operation: &str,
    members: &[(&str, &str)],
    config: crate::config::Builder,
) -> HttpRequest {
    let (http_client, request) = capture_request(None);
    let endpoint = StaticRuntimePlugin::new().with_runtime_components(
        RuntimeComponentsBuilder::new("TestEndpoint")
            .with_endpoint_resolver(Some(StaticUriEndpointResolver::uri("https://example.com"))),
    );
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/checksums.json"))
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .runtime_plugin(endpoint),
        )
        .config(config)
        .build()
        .unwrap();
    let mut input: Vec<(String, DocumentV2)> = members
        .iter()
        .map(|(name, value)| ((*name).to_owned(), DocumentV2::String((*value).to_owned())))
        .collect();
    input.push(("data".to_owned(), DocumentV2::String("abc".to_owned())));
    let _ = client
        .call(operation)
        .input(DocumentV2::Object(input.into_iter().collect()))
        .send()
        .await;
    request.expect_request()
}

#[tokio::test]
async fn a_call_with_no_algorithm_sends_a_crc32_checksum() {
    let request = put("PutWidget", &[], Config::builder()).await;
    let headers = request.headers();
    assert_eq!(Some("CRC32"), headers.get("x-amz-sdk-checksum-algorithm"));
    assert_eq!(Some(BODY_CRC32), headers.get("x-amz-checksum-crc32"));
}

#[tokio::test]
async fn the_input_algorithm_member_picks_the_algorithm() {
    let request = put(
        "PutWidget",
        &[("ChecksumAlgorithm", "SHA256")],
        Config::builder(),
    )
    .await;
    let headers = request.headers();
    assert!(headers.get("x-amz-checksum-sha256").is_some());
    assert!(headers.get("x-amz-checksum-crc32").is_none());
}

#[tokio::test]
async fn when_required_skips_an_operation_that_does_not_require_a_checksum() {
    let config = Config::builder().put(RequestChecksumCalculation::WhenRequired);
    let request = put("PutOptionalWidget", &[], config).await;
    let headers = request.headers();
    assert!(headers.get("x-amz-sdk-checksum-algorithm").is_none());
    assert!(headers.get("x-amz-checksum-crc32").is_none());
}

#[tokio::test]
async fn when_required_still_sends_a_required_checksum() {
    let config = Config::builder().put(RequestChecksumCalculation::WhenRequired);
    let request = put("PutWidget", &[], config).await;
    assert_eq!(
        Some(BODY_CRC32),
        request.headers().get("x-amz-checksum-crc32")
    );
}

#[tokio::test]
async fn a_checksum_set_by_the_call_is_kept() {
    let request = put("PutWidget", &[("Checksum", "AAAAAA==")], Config::builder()).await;
    assert_eq!(
        Some("AAAAAA=="),
        request.headers().get("x-amz-checksum-crc32")
    );
}

#[tokio::test]
async fn sdk_config_sets_the_request_checksum_calculation() {
    let sdk_config = aws_types::SdkConfig::builder()
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .build();
    let request = put(
        "PutOptionalWidget",
        &[],
        crate::config::Builder::from(&sdk_config),
    )
    .await;
    assert!(request.headers().get("x-amz-checksum-crc32").is_none());
}
