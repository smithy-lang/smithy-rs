/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{client_with, sprocket};
use crate::config::{BehaviorVersion, Config};
use crate::DynamicClient;
use aws_smithy_http_client::test_util::NeverClient;
use aws_smithy_lang::ShapeId;
use std::path::PathBuf;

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
