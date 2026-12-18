/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{client_with, sprocket};
use crate::config::{Applies, Config, ConfigKey, RetryConfig};
use crate::DynamicClient;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::{
    context::BeforeSerializationInterceptorContextRef, Intercept,
};
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};
use std::sync::{Arc, Mutex};

// `Record` is an interceptor that records one value from the config bag of each call. The
// interceptor reads the value before serialization, because a client interceptor runs
// `read_before_execution` before the operation plugins.
#[derive(Debug)]
struct Record {
    seen: Arc<Mutex<Vec<String>>>,
    read: fn(&ConfigBag) -> String,
}

impl Record {
    fn new(read: fn(&ConfigBag) -> String) -> (Self, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Self {
            seen: seen.clone(),
            read,
        };
        (record, seen)
    }
}

impl Intercept for Record {
    fn name(&self) -> &'static str {
        "Record"
    }

    fn read_before_serialization(
        &self,
        _context: &BeforeSerializationInterceptorContextRef<'_>,
        _components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        self.seen.lock().unwrap().push((self.read)(cfg));
        Ok(())
    }
}

fn max_attempts(cfg: &ConfigBag) -> String {
    let attempts = cfg
        .load::<RetryConfig>()
        .map(|config| config.max_attempts());
    format!("{attempts:?}")
}

fn recorded(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    seen.lock().unwrap().clone()
}

#[tokio::test]
async fn a_per_call_interceptor_runs_only_on_that_call() {
    let client = client_with(Config::builder());
    let (record, seen) = Record::new(|_| "ran".to_owned());
    let call = || client.call("CreateSprocket");
    call()
        .config_override(Config::builder().interceptor(record))
        .send()
        .await
        .unwrap();
    call().send().await.unwrap();
    assert_eq!(vec!["ran"], recorded(&seen));
}

#[tokio::test]
async fn a_per_call_retry_config_applies_only_to_that_call() {
    let (record, seen) = Record::new(max_attempts);
    let client = client_with(
        Config::builder()
            .retry_config(RetryConfig::disabled())
            .interceptor(record),
    );
    let call = || client.call("CreateSprocket");
    call()
        .config_override(
            Config::builder().retry_config(RetryConfig::standard().with_max_attempts(5)),
        )
        .send()
        .await
        .unwrap();
    call().send().await.unwrap();
    assert_eq!(vec!["Some(5)", "Some(1)"], recorded(&seen));
}

#[tokio::test]
async fn a_later_override_wins_and_both_add_interceptors() {
    let (first, first_seen) = Record::new(max_attempts);
    let (second, second_seen) = Record::new(max_attempts);
    let client = client_with(Config::builder());
    client
        .call("CreateSprocket")
        .config_override(
            Config::builder()
                .retry_config(RetryConfig::standard().with_max_attempts(2))
                .interceptor(first),
        )
        .config_override(
            Config::builder()
                .retry_config(RetryConfig::standard().with_max_attempts(7))
                .interceptor(second),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(vec!["Some(7)"], recorded(&first_seen));
    assert_eq!(vec!["Some(7)"], recorded(&second_seen));
}

#[tokio::test]
async fn per_call_timeouts_keep_the_timeouts_they_leave_unset() {
    use aws_smithy_types::timeout::{MergeTimeoutConfig, TimeoutConfig};
    use std::time::Duration;
    let (record, seen) = Record::new(|cfg| {
        let timeouts = cfg.load::<MergeTimeoutConfig>();
        format!(
            "{:?} {:?} {:?}",
            timeouts.connect_timeout(),
            timeouts.read_timeout(),
            timeouts.operation_timeout()
        )
    });
    let connect = TimeoutConfig::builder()
        .connect_timeout(Duration::from_secs(10))
        .build();
    let operation = TimeoutConfig::builder()
        .operation_timeout(Duration::from_secs(30))
        .build();
    let read = TimeoutConfig::builder()
        .read_timeout(Duration::from_secs(5))
        .build();
    let client = client_with(
        Config::builder()
            .timeout_config(connect)
            .interceptor(record),
    );
    client
        .call("CreateSprocket")
        .config_override(Config::builder().timeout_config(operation))
        .config_override(Config::builder().timeout_config(read))
        .send()
        .await
        .unwrap();
    assert_eq!(vec!["Some(10s) Some(5s) Some(30s)"], recorded(&seen));
}

// Returns a client for the Sprockets test model, and its HTTP client. The HTTP client never
// responds. `config` layers over the test config, and the test sleep returns at once.
fn never_client(
    config: crate::config::Builder,
) -> (
    DynamicClient,
    aws_smithy_http_client::test_util::NeverClient,
) {
    let never = aws_smithy_http_client::test_util::NeverClient::new();
    let client = client_with(Config::builder().http_client(never.clone()).merge(config));
    (client, never)
}

#[tokio::test]
async fn an_operation_timeout_stops_the_call() {
    use aws_smithy_types::timeout::TimeoutConfig;
    use std::time::Duration;
    let timeouts = TimeoutConfig::builder()
        .operation_timeout(Duration::from_secs(1))
        .build();
    let (client, _) = never_client(Config::builder().timeout_config(timeouts));
    let error = client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap_err();
    assert!(matches!(error, SdkError::TimeoutError(_)), "{error:?}");
}

#[tokio::test]
async fn an_attempt_timeout_stops_each_attempt_and_the_call_is_retried() {
    use aws_smithy_types::timeout::TimeoutConfig;
    use std::time::Duration;
    let timeouts = TimeoutConfig::builder()
        .operation_attempt_timeout(Duration::from_secs(1))
        .build();
    let (client, never) = never_client(
        Config::builder()
            .timeout_config(timeouts)
            .retry_config(RetryConfig::standard().with_max_attempts(2)),
    );
    let error = client
        .call("GetSprocket")
        .input(sprocket("1"))
        .send()
        .await
        .unwrap_err();
    assert!(matches!(error, SdkError::TimeoutError(_)), "{error:?}");
    assert_eq!(2, never.num_calls());
}

#[tokio::test]
async fn a_per_call_disabled_timeout_config_turns_off_the_client_timeout() {
    use aws_smithy_types::timeout::TimeoutConfig;
    use std::time::Duration;
    let timeouts = TimeoutConfig::builder()
        .operation_timeout(Duration::from_secs(1))
        .build();
    let (client, _) = never_client(Config::builder().timeout_config(timeouts));
    let call = client
        .call("GetSprocket")
        .input(sprocket("1"))
        .config_override(Config::builder().timeout_config(TimeoutConfig::disabled()))
        .send();
    // With no timeout, the call waits on an HTTP client that never responds.
    let waited = tokio::time::timeout(Duration::from_millis(100), call).await;
    assert!(waited.is_err(), "the call ended: {waited:?}");
}

#[tokio::test]
async fn an_operation_timeout_keeps_the_default_connect_timeout() {
    use aws_smithy_types::timeout::{MergeTimeoutConfig, TimeoutConfig};
    use std::time::Duration;
    let (record, seen) = Record::new(|cfg| {
        let timeouts = cfg.load::<MergeTimeoutConfig>();
        format!(
            "{:?} {:?}",
            timeouts.connect_timeout(),
            timeouts.operation_timeout()
        )
    });
    let timeouts = TimeoutConfig::builder()
        .operation_timeout(Duration::from_secs(30))
        .build();
    let client = client_with(
        Config::builder()
            .timeout_config(timeouts)
            .interceptor(record),
    );
    client.call("CreateSprocket").send().await.unwrap();
    assert_eq!(vec!["Some(3.1s) Some(30s)"], recorded(&seen));
}

#[derive(Clone, Debug)]
struct Tag(&'static str);

impl Storable for Tag {
    type Storer = StoreReplace<Self>;
}

impl ConfigKey for Tag {
    const APPLIES: &'static [Applies] = &[];
}

#[tokio::test]
async fn a_per_call_put_applies_only_to_that_call() {
    let (record, seen) = Record::new(|cfg| format!("{:?}", cfg.load::<Tag>().map(|tag| tag.0)));
    let client = client_with(Config::builder().put(Tag("client")).interceptor(record));
    let call = || client.call("CreateSprocket");
    call()
        .config_override(Config::builder().put(Tag("call")))
        .send()
        .await
        .unwrap();
    call().send().await.unwrap();
    assert_eq!(
        vec![r#"Some("call")"#, r#"Some("client")"#],
        recorded(&seen)
    );
}

// A key for a trait no shape of the Sprockets model has.
#[derive(Clone, Debug)]
struct UnusedKey;

impl Storable for UnusedKey {
    type Storer = StoreReplace<Self>;
}

impl ConfigKey for UnusedKey {
    const APPLIES: &'static [Applies] = &[Applies::Trait(aws_smithy_lang::ShapeId::from_static(
        "smithy.example#unused",
    ))];
}

#[tokio::test]
async fn the_use_of_an_override_key_is_found_once_per_client() {
    let client = client_with(Config::builder());
    for _ in 0..2 {
        client
            .call("CreateSprocket")
            .config_override(Config::builder().put(UnusedKey))
            .send()
            .await
            .unwrap();
    }
    let unused = client.state.unused_keys.lock().unwrap().clone();
    assert_eq!(
        [(std::any::TypeId::of::<UnusedKey>(), true)]
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(),
        unused
    );
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn a_per_call_region_applies_only_to_that_call() {
    use crate::config::Region;
    let (record, seen) =
        Record::new(|cfg| format!("{:?}", cfg.load::<Region>().map(|r| r.as_ref().to_owned())));
    let client = client_with(
        Config::builder()
            .region(Region::new("us-west-2"))
            .interceptor(record),
    );
    let call = || client.call("CreateSprocket");
    call()
        .config_override(Config::builder().region(Region::new("eu-west-1")))
        .send()
        .await
        .unwrap();
    call().send().await.unwrap();
    assert_eq!(
        vec![r#"Some("eu-west-1")"#, r#"Some("us-west-2")"#],
        recorded(&seen)
    );
}
