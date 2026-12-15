/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use aws_smithy_dynamic_client::config::{BehaviorVersion, Config};
use aws_smithy_dynamic_client::DynamicClient;
use aws_smithy_http_client::test_util::capture_request;
use aws_smithy_types::DocumentV2;
use std::path::PathBuf;

#[tokio::test]
async fn http_checksum_required_adds_content_md5_without_aws() {
    let (http_client, request) = capture_request(None);
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/checksums.json"))
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .endpoint_url("https://example.com"),
        )
        .build()
        .unwrap();
    let input =
        DocumentV2::Object([("data".to_owned(), DocumentV2::String("abc".to_owned()))].into());
    let _ = client.call("PutRequiredWidget").input(input).send().await;
    let request = request.expect_request();
    assert_eq!(
        Some("pWQVniW9bcLOIQH0/EzMhg=="),
        request.headers().get("content-md5")
    );
}
