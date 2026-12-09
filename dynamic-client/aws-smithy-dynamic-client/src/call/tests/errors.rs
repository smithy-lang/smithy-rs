/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{client, object, sprocket};
use crate::error::DynamicOperationError;
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::DocumentV2;

// Sends `GetSprocket` to a client whose response has status `status` and body `body`, and
// returns the service error.
async fn service_error(status: u16, body: &'static str) -> DynamicOperationError {
    let (client, _request) = client(status, body);
    client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap_err()
        .into_service_error()
}

#[tokio::test]
async fn an_absolute_error_code_gives_a_modeled_error() {
    let err = service_error(
        400,
        r#"{"__type":"smithy.example#InvalidSprocketId","id":"1"}"#,
    )
    .await;
    assert_eq!(
        Some("smithy.example#InvalidSprocketId"),
        err.shape_id().map(|id| id.as_str())
    );
    assert_eq!(Some(&sprocket("1")), err.members());
}

#[tokio::test]
async fn a_relative_error_code_gives_a_modeled_error() {
    let err = service_error(400, r#"{"__type":"InvalidSprocketId","id":"1"}"#).await;
    assert_eq!(
        Some("smithy.example#InvalidSprocketId"),
        err.shape_id().map(|id| id.as_str())
    );
    assert_eq!(Some(&sprocket("1")), err.members());
}

#[tokio::test]
async fn a_service_error_gives_a_modeled_error() {
    let err = service_error(400, r#"{"__type":"ServiceFooError","why":"IDK"}"#).await;
    assert_eq!(
        Some("smithy.example#ServiceFooError"),
        err.shape_id().map(|id| id.as_str())
    );
    let why = object([("why", DocumentV2::String("IDK".to_owned()))]);
    assert_eq!(Some(&why), err.members());
}

#[tokio::test]
async fn an_unknown_error_code_gives_an_unhandled_error() {
    let err = service_error(400, r#"{"__type":"Mystery","message":"what"}"#).await;
    assert_eq!(None, err.shape_id());
    assert_eq!(None, err.members());
    assert_eq!(Some("Mystery"), err.code());
    assert_eq!(Some("what"), err.message());
}

#[tokio::test]
async fn a_missing_message_member_comes_from_the_error_metadata() {
    let err = service_error(500, r#"{"__type":"SprocketBusy","Message":"slow down"}"#).await;
    let message = object([("message", DocumentV2::String("slow down".to_owned()))]);
    assert_eq!(Some(&message), err.members());
}
