/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{client_with, sprocket};
use crate::config::{BehaviorVersion, Config, RetryConfig};
use crate::DynamicClient;
use aws_smithy_async::test_util::instant_time_and_sleep;
use aws_smithy_http_client::test_util::infallible_client_fn;
use aws_smithy_types::body::SdkBody;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

#[tokio::test]
async fn a_retryable_error_is_retried() {
    let attempts = Arc::new(Mutex::new(0));
    let counter = attempts.clone();
    let http_client = infallible_client_fn(move |_| {
        let mut attempts = counter.lock().unwrap();
        *attempts += 1;
        let (status, body) = match *attempts {
            // The status classifier does not retry a 400 status. So only the modeled retry
            // kind can retry this response.
            1 => (400, r#"{"__type":"SprocketBusy"}"#),
            _ => (200, r#"{"id":"1"}"#),
        };
        http_1x::Response::builder()
            .status(status)
            .body(SdkBody::from(body))
            .unwrap()
    });
    let client = client_with(
        Config::builder()
            .http_client(http_client)
            .retry_config(RetryConfig::standard().with_max_attempts(2)),
    );
    let output = client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap();
    assert_eq!(&sprocket("1"), output.members());
    assert_eq!(2, *attempts.lock().unwrap());
}

// Returns a client for `service` of the endpoints test model, and a count of its attempts.
// `config` layers over the test config. Each attempt gets a 503 response with no error
// code.
fn unavailable_client(
    service: &str,
    config: crate::config::Builder,
) -> (DynamicClient, Arc<Mutex<u32>>) {
    failing_client(service, config, 503, "{}")
}

// Returns a client for `service` in the endpoints test model, with `config` layered over the
// test config, and the number of requests it sends. Each request gets `status` and `body`.
fn failing_client(
    service: &str,
    config: crate::config::Builder,
    status: u16,
    body: &'static str,
) -> (DynamicClient, Arc<Mutex<u32>>) {
    let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
    let attempts = Arc::new(Mutex::new(0));
    let counter = attempts.clone();
    let http_client = infallible_client_fn(move |_| {
        *counter.lock().unwrap() += 1;
        http_1x::Response::builder()
            .status(status)
            .body(SdkBody::from(body))
            .unwrap()
    });
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/endpoints.json"))
        .service(aws_smithy_lang::ShapeId::new(service).unwrap())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .sleep_impl(sleep),
        )
        .config(config)
        .build()
        .unwrap();
    (client, attempts)
}

#[tokio::test]
async fn a_server_error_with_no_error_code_is_retried() {
    let config = Config::builder().retry_config(RetryConfig::standard().with_max_attempts(2));
    let (client, attempts) = unavailable_client("smithy.example#Gauges", config);
    client.call("GetGauge").send().await.unwrap_err();
    assert_eq!(2, *attempts.lock().unwrap());
}

#[tokio::test]
async fn a_service_that_is_not_an_aws_service_is_not_retried_by_default() {
    let (client, attempts) = unavailable_client("smithy.example#Gauges", Config::builder());
    client.call("GetGauge").send().await.unwrap_err();
    assert_eq!(1, *attempts.lock().unwrap());
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn an_aws_service_is_retried_by_default_as_in_aws_sdk_clients() {
    let (client, attempts) = unavailable_client("smithy.example#CustomEndpoint", Config::builder());
    client.call("GetGauge").send().await.unwrap_err();
    assert_eq!(3, *attempts.lock().unwrap());
}

// Returns the number of requests a call to `service` sends, when each request gets a 400
// response with the AWS throttling code `ThrottlingException`.
async fn throttled_attempts(service: &str) -> u32 {
    let config = Config::builder().retry_config(RetryConfig::standard());
    let body = r#"{"__type":"ThrottlingException"}"#;
    let (client, attempts) = failing_client(service, config, 400, body);
    client.call("GetGauge").send().await.unwrap_err();
    let attempts = *attempts.lock().unwrap();
    attempts
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn an_aws_service_retries_an_aws_throttling_code() {
    assert_eq!(3, throttled_attempts("smithy.example#CustomEndpoint").await);
}

#[tokio::test]
async fn a_service_that_is_not_an_aws_service_does_not_retry_an_aws_throttling_code() {
    assert_eq!(1, throttled_attempts("smithy.example#Gauges").await);
}

#[tokio::test]
async fn adaptive_retries_retry_a_server_error() {
    let config = Config::builder().retry_config(RetryConfig::adaptive().with_max_attempts(2));
    let (client, attempts) = unavailable_client("smithy.example#Gauges", config);
    client.call("GetGauge").send().await.unwrap_err();
    assert_eq!(2, *attempts.lock().unwrap());
}
