/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![cfg(feature = "test-util")]

use aws_credential_types::provider::SharedCredentialsProvider;
use aws_sdk_s3control::config::{Credentials, Region};
use aws_sdk_s3control::error::DisplayErrorContext;
use aws_sdk_s3control::{Client, Config};
use aws_smithy_http_client::test_util::{capture_request, CaptureRequestReceiver};

fn test_client(region: &'static str) -> (CaptureRequestReceiver, Client) {
    let (http_client, captured_request) = capture_request(None);
    let config = Config::builder()
        .credentials_provider(SharedCredentialsProvider::new(Credentials::for_tests()))
        .region(Region::new(region))
        .http_client(http_client)
        .with_test_defaults()
        .build();
    (captured_request, Client::from_conf(config))
}

#[tokio::test]
async fn region_that_is_not_a_host_label_is_rejected_for_s3_express_control_requests() {
    let (req, client) = test_client("us-west-2/");
    let err = client
        .get_access_point_scope()
        .account_id("123456789012")
        .name("test-ap--usw2-az1--xa-s3")
        .send()
        .await
        .expect_err("`/` is not valid in a host label");
    let err = DisplayErrorContext(&err).to_string();
    assert!(
        err.contains("invalid value for field: `region` - must be a valid host label"),
        "unexpected error: {err}"
    );
    // The request must fail before it is signed or dispatched.
    req.expect_no_request();
}

#[tokio::test]
async fn valid_region_resolves_s3_express_control_endpoint() {
    let (req, client) = test_client("us-west-2");
    let _ = client
        .get_access_point_scope()
        .account_id("123456789012")
        .name("test-ap--usw2-az1--xa-s3")
        .send()
        .await;
    assert_eq!(
        req.expect_request().uri().to_string(),
        "https://s3express-control.us-west-2.amazonaws.com/v20180820/accesspoint/test-ap--usw2-az1--xa-s3/scope"
    );
}
