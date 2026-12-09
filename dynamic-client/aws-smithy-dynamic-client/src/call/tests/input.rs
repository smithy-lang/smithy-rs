/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{client, client_with, object, sprocket};
use crate::config::Config;
use crate::error::InputError;
use crate::DynamicInput;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::{
    context::BeforeSerializationInterceptorContextRef, Intercept,
};
use aws_smithy_schema::serde::SerializableStruct;
use aws_smithy_types::config_bag::ConfigBag;
use aws_smithy_types::{DocumentV2, Number};
use std::error::Error;
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
struct SeeInput {
    seen: Arc<Mutex<Vec<SeenInput>>>,
}

// `SeenInput` holds the `id` member and the input schema's shape ID, as an interceptor saw
// them.
type SeenInput = (Option<String>, Option<String>);

impl Intercept for SeeInput {
    fn name(&self) -> &'static str {
        "SeeInput"
    }

    fn read_before_execution(
        &self,
        context: &BeforeSerializationInterceptorContextRef<'_>,
        _cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let input = context
            .input()
            .downcast_ref::<DynamicInput>()
            .expect("the input of a call is a `DynamicInput`");
        let id = input
            .members()
            .as_object()
            .and_then(|members| members.get("id"))
            .and_then(|id| id.as_string())
            .map(str::to_owned);
        let schema = Some(input.schema().shape_id().as_str().to_owned());
        self.seen.lock().unwrap().push((id, schema));
        Ok(())
    }
}

#[tokio::test]
async fn an_interceptor_sees_the_input_and_its_schema() {
    let see = SeeInput::default();
    let seen = see.seen.clone();
    let client = client_with(Config::builder().interceptor(see));
    client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap();
    let expected = (
        Some("1".to_owned()),
        Some("smithy.example#GetSprocketInput".to_owned()),
    );
    assert_eq!(vec![expected], *seen.lock().unwrap());
}

#[tokio::test]
async fn a_bad_input_fails_before_any_interceptor_runs() {
    let see = SeeInput::default();
    let seen = see.seen.clone();
    let client = client_with(Config::builder().interceptor(see));
    let input = object([("id", DocumentV2::Number(Number::PosInt(1)))]);
    let err = client
        .call("GetSprocket")
        .input(input)
        .send()
        .await
        .unwrap_err();
    let source = err.source().expect("the error has a source");
    assert!(source.downcast_ref::<InputError>().is_some(), "{err:?}");
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn the_operation_view_reaches_a_member_type() {
    let (client, _request) = client(200, "{}");
    let operation = client.operation("GetSprocket").unwrap();
    assert_eq!("smithy.example#GetSprocket", operation.id().as_str());
    let input = operation.input();
    assert_eq!("smithy.example#GetSprocketInput", input.shape_id().as_str());
    let id = input
        .member_schema("id")
        .expect("the input has an `id` member");
    assert_eq!(aws_smithy_schema::ShapeType::String, id.shape_type());
    assert_eq!(
        "smithy.example#GetSprocketOutput",
        operation.output().shape_id().as_str()
    );
}

#[test]
fn the_operation_view_lists_the_service_errors_first() {
    let (client, _request) = client(200, "{}");
    let operation = client.operation("GetSprocket").unwrap();
    let errors: Vec<&str> = operation
        .errors()
        .iter()
        .map(|error| error.shape_id().as_str())
        .collect();
    assert_eq!(
        vec![
            "smithy.example#ServiceFooError",
            "smithy.example#InvalidSprocketId",
            "smithy.example#SprocketBusy",
        ],
        errors
    );
}

#[test]
fn the_operation_view_of_an_unknown_operation_fails() {
    let (client, _request) = client(200, "{}");
    let err = client.operation("DeleteSprocket").unwrap_err();
    assert_eq!("DeleteSprocket", err.operation());
    assert_eq!("smithy.example#Sprockets", err.service().as_str());
}

#[tokio::test]
async fn an_interceptor_sees_the_same_input_schema_as_the_operation_view() {
    let see = SeeInput::default();
    let seen = see.seen.clone();
    let client = client_with(Config::builder().interceptor(see));
    client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap();
    let view = client.operation("GetSprocket").unwrap();
    let seen_schema = seen.lock().unwrap()[0].1.clone();
    assert_eq!(
        Some(view.input().shape_id().as_str().to_owned()),
        seen_schema
    );
}
