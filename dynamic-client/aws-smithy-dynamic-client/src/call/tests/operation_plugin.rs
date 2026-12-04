/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{client_with, sprocket};
use crate::config::Config;

// Returns whether the operation plugin of `operation` stores `SensitiveOutput`.
fn has_sensitive_output(operation: &str) -> bool {
    use aws_smithy_runtime_api::client::orchestrator::SensitiveOutput;
    use aws_smithy_runtime_api::client::runtime_plugin::RuntimePlugin;
    let client = client_with(Config::builder());
    let index = client.operation_index(operation).unwrap();
    let layer = client.operation_plugin(index).config().unwrap();
    layer.load::<SensitiveOutput>().is_some()
}

#[test]
fn an_output_that_reaches_a_sensitive_shape_hides_the_response_body() {
    assert!(has_sensitive_output("GetSprocketSecret"));
}

#[test]
fn an_output_with_no_sensitive_shape_keeps_the_response_body() {
    assert!(!has_sensitive_output("GetSprocket"));
}

#[tokio::test]
async fn an_operation_plugin_is_built_on_the_first_call_and_kept() {
    let client = client_with(Config::builder());
    let get = client.operation_index("GetSprocket").unwrap();
    let create = client.operation_index("CreateSprocket").unwrap();
    assert!(client.operation_plugins[get].get().is_none());
    client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap();
    assert!(client.operation_plugins[get].get().is_some());
    assert!(client.operation_plugins[create].get().is_none());
}
