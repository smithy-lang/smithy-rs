/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Calls to the operations of a dynamic client.

use crate::config;
use crate::error::{DynamicOperationError, OperationNotFound};
use crate::serde::check_input;
use crate::DynamicClient;
use aws_smithy_runtime::client::orchestrator::invoke;
use aws_smithy_runtime_api::client::interceptors::context::Input;
use aws_smithy_runtime_api::client::orchestrator::HttpResponse;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_schema::serde::SerializableStruct;
use aws_smithy_types::Document;
pub(crate) use plugin::operation_plugin;
use plugin::per_call_plugins;
use std::fmt;
use tracing::Instrument;

mod input;
mod output;
mod plugin;

pub use input::DynamicInput;
pub use output::DynamicOutput;

/// The result of one call.
pub type CallResult = Result<DynamicOutput, SdkError<DynamicOperationError, HttpResponse>>;

/// A call to one operation. Create it with [`DynamicClient::call`], and send it with
/// [`send`](CallBuilder::send).
///
/// A call to an operation the service does not have fails when it is sent, with an
/// [`OperationNotFound`] as the source of an `SdkError::ConstructionFailure`.
///
/// The call owns a clone of the client, so the call can move to another task.
#[must_use = "a call does nothing until it is sent"]
pub struct CallBuilder {
    client: DynamicClient,
    // The index of the operation in the client's operations.
    operation: Result<usize, OperationNotFound>,
    input: Document,
    config_override: Option<config::Builder>,
}

impl CallBuilder {
    pub(crate) fn new(client: DynamicClient, operation: Result<usize, OperationNotFound>) -> Self {
        Self {
            client,
            operation,
            input: Document::Object(Default::default()),
            config_override: None,
        }
    }

    /// Sets the input, as a [`Document`] object keyed by the Smithy member names of the input.
    ///
    /// Without an input, the call sends an empty input. Interceptors see the input as a
    /// [`DynamicInput`].
    pub fn input(mut self, input: impl Into<Document>) -> Self {
        self.input = input.into();
        self
    }

    /// Layers a config over the client's config, for this call only.
    ///
    /// Each field the override sets wins. A second override is layered over the first in the
    /// same way. A behavior version in the override is ignored, because it applies to a whole
    /// client.
    ///
    /// Takes the same types as [`config`](crate::client::DynamicClientBuilder::config).
    pub fn config_override(mut self, config: impl Into<config::Builder>) -> Self {
        let later = config.into();
        self.config_override = Some(match self.config_override.take() {
            Some(earlier) => earlier.merge(later),
            None => later,
        });
        self
    }

    /// Sends the call.
    pub async fn send(self) -> CallResult {
        let index = self.operation.map_err(SdkError::construction_failure)?;
        let client = self.client;
        let operation = &client.operations[index];
        let input = DynamicInput::new(self.input, client.schemas.clone(), operation.clone());
        // The input is checked before any interceptor runs, so every interceptor sees an input
        // that matches the input schema.
        check_input(&client.schemas, input.schema(), input.members())
            .map_err(SdkError::construction_failure)?;
        let mut runtime_plugins = client
            .runtime_plugins
            .clone()
            .with_operation_plugin(client.operation_plugin(index));
        if let Some(config) = self.config_override {
            for plugin in
                per_call_plugins(&client, config).map_err(SdkError::construction_failure)?
            {
                runtime_plugins = runtime_plugins.with_operation_plugin(plugin);
            }
        }
        let service = client.sdk_id.as_ref();
        let name = operation.name();
        let output = invoke(service, name, Input::erase(input), &runtime_plugins)
            // Generated clients put the same span around each operation.
            .instrument(tracing::debug_span!(
                "operation",
                "rpc.service" = service,
                "rpc.method" = name,
                "sdk_invocation_id" = fastrand::u32(1_000_000..10_000_000),
            ))
            .await
            .map_err(|error| {
                error.map_service_error(|error| {
                    error
                        .downcast::<DynamicOperationError>()
                        .expect("the call's deserializer returns a `DynamicOperationError`")
                })
            })?;
        Ok(output
            .downcast::<DynamicOutput>()
            .expect("the call's deserializer returns a `DynamicOutput`"))
    }
}

// The debug output has no input values, because a value can be `@sensitive`.
impl fmt::Debug for CallBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let operation = self
            .operation
            .as_ref()
            .map(|index| self.client.operations[*index].as_str());
        f.debug_struct("CallBuilder")
            .field("operation", &operation)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use crate::config::{Applies, BehaviorVersion, Config, ConfigKey, RetryConfig};
    use crate::error::{DynamicOperationError, InputError, InputErrorKind, OperationNotFound};
    use crate::{DynamicClient, DynamicInput};
    use aws_smithy_async::test_util::instant_time_and_sleep;
    use aws_smithy_http_client::test_util::{
        capture_request, infallible_client_fn, CaptureRequestReceiver,
    };
    use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
    use aws_smithy_runtime_api::box_error::BoxError;
    use aws_smithy_runtime_api::client::interceptors::{
        context::BeforeSerializationInterceptorContextRef, Intercept,
    };
    use aws_smithy_runtime_api::client::result::SdkError;
    use aws_smithy_runtime_api::client::runtime_components::{
        RuntimeComponents, RuntimeComponentsBuilder,
    };
    use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
    use aws_smithy_schema::serde::SerializableStruct;
    use aws_smithy_types::body::SdkBody;
    use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};
    use aws_smithy_types::error::metadata::ProvideErrorMetadata;
    use aws_smithy_types::{Document, Number};
    use std::error::Error;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::UNIX_EPOCH;

    // Returns a client for the Sprockets test model. The HTTP client captures the request and
    // returns one response.
    fn client(status: u16, body: &'static str) -> (DynamicClient, CaptureRequestReceiver) {
        let response = http_1x::Response::builder()
            .status(status)
            .body(SdkBody::from(body))
            .unwrap();
        let (http_client, request) = capture_request(Some(response));
        let client = client_with(Config::builder().http_client(http_client));
        (client, request)
    }

    // Returns a client for the Sprockets test model, with `config` layered over the test
    // config. The test config has an HTTP client that returns `{"id":"1"}` to every request.
    fn client_with(config: crate::config::Builder) -> DynamicClient {
        let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
        let http_client = infallible_client_fn(|_| {
            http_1x::Response::builder()
                .status(200)
                .body(SdkBody::from(r#"{"id":"1"}"#))
                .unwrap()
        });
        // TODO(dynamic-client): Remove this plugin once the endpoint comes from the model.
        let endpoint = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://example.com"),
            )),
        );
        DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/sprockets.json"),
            )
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .sleep_impl(sleep)
                    .runtime_plugin(endpoint),
            )
            .config(config)
            .build()
            .unwrap()
    }

    // `Record` is an interceptor that records one value from the config bag of each call. The
    // interceptor reads the value before serialization, because a client interceptor runs
    // `read_before_execution` before the operation plugins are applied.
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

    fn sprocket(id: &str) -> Document {
        Document::Object([("id".to_owned(), Document::String(id.to_owned()))].into())
    }

    #[tokio::test]
    async fn a_call_with_no_input_returns_the_output_members() {
        let (client, request) = client(200, r#"{"id":"1"}"#);
        let output = client.call("CreateSprocket").send().await.unwrap();
        assert_eq!(&sprocket("1"), output.members());
        let request = request.expect_request();
        assert_eq!(
            Some("Sprockets.CreateSprocket"),
            request.headers().get("x-amz-target")
        );
        assert_eq!(Some(&b"{}"[..]), request.body().bytes());
    }

    #[tokio::test]
    async fn a_call_sends_the_input_members() {
        let (client, request) = client(200, r#"{"id":"1"}"#);
        let output = client
            .call("GetSprocket")
            .input(sprocket("1"))
            .send()
            .await
            .unwrap();
        assert_eq!(sprocket("1"), output.into_members());
        let request = request.expect_request();
        assert_eq!(Some(&br#"{"id":"1"}"#[..]), request.body().bytes());
    }

    #[tokio::test]
    async fn a_call_to_an_unknown_operation_fails_and_sends_nothing() {
        let (client, request) = client(200, "{}");
        let err = client.call("DeleteSprocket").send().await.unwrap_err();
        assert!(matches!(err, SdkError::ConstructionFailure(_)), "{err:?}");
        let source = err.source().expect("the error has a source");
        let not_found = source
            .downcast_ref::<OperationNotFound>()
            .expect("the source is `OperationNotFound`");
        assert_eq!("DeleteSprocket", not_found.operation());
        assert_eq!("smithy.example#Sprockets", not_found.service().as_str());
        request.expect_no_request();
    }

    #[tokio::test]
    async fn an_input_of_the_wrong_type_fails_and_sends_nothing() {
        let (client, request) = client(200, "{}");
        let input =
            Document::Object([("id".to_owned(), Document::Number(Number::PosInt(1)))].into());
        let err = client
            .call("GetSprocket")
            .input(input)
            .send()
            .await
            .unwrap_err();
        assert!(matches!(err, SdkError::ConstructionFailure(_)), "{err:?}");
        let source = err.source().expect("the error has a source");
        let input_error = source
            .downcast_ref::<InputError>()
            .expect("the source is `InputError`");
        assert_eq!("/id", input_error.path());
        assert_eq!(&InputErrorKind::WrongType, input_error.kind());
        request.expect_no_request();
    }

    #[tokio::test]
    async fn an_error_response_keeps_its_code_and_message() {
        let (client, _request) = client(
            400,
            r#"{"__type":"smithy.example#InvalidSprocketId","message":"bad id"}"#,
        );
        let err = client
            .call("GetSprocket")
            .input(sprocket("?"))
            .send()
            .await
            .unwrap_err();
        let err = err
            .as_service_error()
            .expect("the response is a service error");
        assert_eq!(Some("InvalidSprocketId"), err.code());
        assert_eq!(Some("bad id"), err.message());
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
    // responds. `config` is layered over the test config, whose sleep returns at once.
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
        // With no timeout, the call waits on the HTTP client, which never responds.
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
        const APPLIES: &'static [Applies] = &[Applies::Trait(
            aws_smithy_lang::ShapeId::from_static("smithy.example#unused"),
        )];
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
        let unused = client.unused_keys.lock().unwrap().clone();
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

    fn object<const N: usize>(members: [(&str, Document); N]) -> Document {
        Document::Object(
            members
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
        )
    }

    #[tokio::test]
    async fn missing_required_members_get_zero_values() {
        let (client, _request) = client(200, "{}");
        let output = client.call("DescribeSprocket").send().await.unwrap();
        let unset = || Document::String("no value was set".to_owned());
        let expected = object([
            ("name", Document::String(String::new())),
            ("color", unset()),
            ("legacyColor", unset()),
            ("count", Document::Number(Number::PosInt(0))),
            ("weight", Document::Number(Number::Float(0.0))),
            ("active", Document::Bool(false)),
            ("tags", Document::Array(Vec::new())),
            ("labels", object([])),
            ("extra", Document::Null),
            ("owner", object([("id", Document::String(String::new()))])),
            ("size", Document::Number(Number::PosInt(7))),
        ]);
        assert_eq!(&expected, output.members());
    }

    #[tokio::test]
    async fn a_present_nested_structure_gets_its_required_members() {
        let (client, _request) = client(200, r#"{"owner":{"email":"a@b.c"}}"#);
        let output = client.call("DescribeSprocket").send().await.unwrap();
        let owner = object([
            ("id", Document::String(String::new())),
            ("email", Document::String("a@b.c".to_owned())),
        ]);
        let members = output.members().as_object().unwrap();
        assert_eq!(Some(&owner), members.get("owner"));
        assert_eq!(None, members.get("note"));
    }

    #[tokio::test]
    async fn the_output_has_its_http_bound_members() {
        let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
        let http_client = infallible_client_fn(|_| {
            http_1x::Response::builder()
                .status(200)
                .header("x-color", "red")
                .header("x-meta-size", "large")
                .body(SdkBody::from(r#"{"name":"bolt"}"#))
                .unwrap()
        });
        let endpoint = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://example.com"),
            )),
        );
        let client = DynamicClient::builder()
            .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/widgets.json"))
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .sleep_impl(sleep)
                    .runtime_plugin(endpoint),
            )
            .build()
            .unwrap();
        let output = client
            .call("GetWidget")
            .input(object([("id", Document::String("w1".to_owned()))]))
            .send()
            .await
            .unwrap();
        let expected = object([
            ("color", Document::String("red".to_owned())),
            (
                "meta",
                object([("size", Document::String("large".to_owned()))]),
            ),
            ("status", Document::Number(Number::PosInt(200))),
            ("name", Document::String("bolt".to_owned())),
        ]);
        assert_eq!(&expected, output.members());
    }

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
        let why = object([("why", Document::String("IDK".to_owned()))]);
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
        let message = object([("message", Document::String("slow down".to_owned()))]);
        assert_eq!(Some(&message), err.members());
    }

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
    // `config` is layered over the test config. Each attempt gets a 503 response with no error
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
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/endpoints.json"),
            )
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
        let (client, attempts) =
            unavailable_client("smithy.example#CustomEndpoint", Config::builder());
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

    // Returns a client for `service` in the endpoints test model, with `config` layered over the
    // test config, and the headers of each request it sends. `respond` returns the response to
    // each request, given the number of earlier requests.
    fn headers_client(
        service: &str,
        config: crate::config::Builder,
        respond: fn(usize) -> http_1x::Response<SdkBody>,
    ) -> (DynamicClient, Arc<Mutex<Vec<http_1x::HeaderMap>>>) {
        let headers = Arc::new(Mutex::new(Vec::new()));
        let seen = headers.clone();
        let http_client = infallible_client_fn(move |request| {
            let mut seen = seen.lock().unwrap();
            let response = respond(seen.len());
            seen.push(request.headers().clone());
            response
        });
        let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
        let client = DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/endpoints.json"),
            )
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
        (client, headers)
    }

    fn ok(_: usize) -> http_1x::Response<SdkBody> {
        http_1x::Response::builder()
            .status(200)
            .body(SdkBody::from("{}"))
            .unwrap()
    }

    // Returns the `name` header of each request in `headers`.
    fn header(headers: &Mutex<Vec<http_1x::HeaderMap>>, name: &str) -> Vec<Option<String>> {
        headers
            .lock()
            .unwrap()
            .iter()
            .map(|headers| Some(headers.get(name)?.to_str().ok()?.to_owned()))
            .collect()
    }

    // `InterceptorNames` is an interceptor that records the names of the interceptors of each
    // call.
    #[derive(Debug, Default)]
    struct InterceptorNames {
        seen: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Intercept for InterceptorNames {
        fn name(&self) -> &'static str {
            "InterceptorNames"
        }

        fn read_before_serialization(
            &self,
            _context: &BeforeSerializationInterceptorContextRef<'_>,
            runtime_components: &RuntimeComponents,
            _cfg: &mut ConfigBag,
        ) -> Result<(), BoxError> {
            let mut seen = self.seen.lock().unwrap();
            seen.extend(runtime_components.interceptors().map(|i| i.name()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_config_interceptor_runs_after_the_service_interceptors() {
        let names = InterceptorNames::default();
        let seen = names.seen.clone();
        let client = client_with(Config::builder().interceptor(names));
        client.call("CreateSprocket").send().await.unwrap();
        let seen = seen.lock().unwrap();
        let position = |name| seen.iter().position(|seen| *seen == name).unwrap();
        assert!(
            position("ConnectionPoisoningInterceptor") < position("InterceptorNames"),
            "{seen:?}"
        );
    }

    const AWS_SDK_INTERCEPTORS: [&str; 5] = [
        "ServiceClockSkewInterceptor",
        "RequestInfoInterceptor",
        "UserAgentInterceptor",
        "InvocationIdInterceptor",
        "RecursionDetectionInterceptor",
    ];

    // Returns the names of the AWS SDK interceptors that a call to `service` runs, in order.
    async fn aws_sdk_interceptors(service: &str) -> Vec<&'static str> {
        let names = InterceptorNames::default();
        let seen = names.seen.clone();
        let (client, _) = headers_client(service, Config::builder().interceptor(names), ok);
        client.call("GetGauge").send().await.unwrap();
        let seen = seen.lock().unwrap();
        seen.iter()
            .copied()
            .filter(|name| AWS_SDK_INTERCEPTORS.contains(name))
            .collect()
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn an_aws_service_runs_the_aws_sdk_interceptors_in_generated_order() {
        assert_eq!(
            AWS_SDK_INTERCEPTORS.to_vec(),
            aws_sdk_interceptors("smithy.example#CustomEndpoint").await
        );
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn a_config_interceptor_runs_after_the_aws_sdk_interceptors() {
        let names = InterceptorNames::default();
        let seen = names.seen.clone();
        let config = Config::builder().interceptor(names);
        let (client, _) = headers_client("smithy.example#CustomEndpoint", config, ok);
        client.call("GetGauge").send().await.unwrap();
        let seen = seen.lock().unwrap();
        let position = |name| seen.iter().position(|seen| *seen == name).unwrap();
        assert!(
            position("RecursionDetectionInterceptor") < position("InterceptorNames"),
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn a_service_that_is_not_an_aws_service_runs_no_aws_sdk_interceptor() {
        assert!(aws_sdk_interceptors("smithy.example#Gauges")
            .await
            .is_empty());
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn the_user_agent_has_the_service_the_app_name_and_the_framework_metadata() {
        use crate::config::{AppName, FrameworkMetadata};
        let config = Config::builder()
            .app_name(AppName::new("my-app").unwrap())
            .framework_metadata(FrameworkMetadata::new("my-lib", Some("1.0")).unwrap());
        let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
        client.call("GetGauge").send().await.unwrap();
        let user_agent = header(&headers, "x-amz-user-agent").remove(0).unwrap();
        let api = format!("api/customendpoint/{}", env!("CARGO_PKG_VERSION"));
        for part in [api.as_str(), "app/my-app", "lib/my-lib/1.0"] {
            assert!(user_agent.contains(part), "{part} in {user_agent}");
        }
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn sdk_config_sets_the_app_name_and_the_framework_metadata() {
        let sdk_config = aws_types::SdkConfig::builder()
            .app_name(aws_types::app_name::AppName::new("my-app").unwrap())
            .framework_metadata(
                aws_types::sdk_ua_metadata::FrameworkMetadata::new("my-lib", Some("1.0")).unwrap(),
            )
            .build();
        let config = crate::config::Builder::from(&sdk_config);
        let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
        client.call("GetGauge").send().await.unwrap();
        let user_agent = header(&headers, "x-amz-user-agent").remove(0).unwrap();
        for part in ["app/my-app", "lib/my-lib/1.0"] {
            assert!(user_agent.contains(part), "{part} in {user_agent}");
        }
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn the_user_agent_has_the_gzip_metric_of_a_compressed_call() {
        use crate::config::RequestMinCompressionSizeBytes;
        let config = Config::builder().put(RequestMinCompressionSizeBytes::new(0).unwrap());
        let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
        let input = Document::Object([("data".to_owned(), Document::String("a".into()))].into());
        client
            .call("UploadGauge")
            .input(input)
            .send()
            .await
            .unwrap();
        let user_agent = header(&headers, "x-amz-user-agent").remove(0).unwrap();
        let metrics = user_agent
            .split(' ')
            .find_map(|part| part.strip_prefix("m/"))
            .unwrap_or_default();
        assert!(metrics.split(',').any(|code| code == "L"), "{user_agent}");
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn the_invocation_id_comes_from_the_invocation_id_generator() {
        use aws_runtime::invocation_id::{InvocationId, InvocationIdGenerator};

        #[derive(Debug)]
        struct FixedInvocationId;

        impl InvocationIdGenerator for FixedInvocationId {
            fn generate(&self) -> Result<Option<InvocationId>, BoxError> {
                Ok(Some(InvocationId::new("fixed".into())))
            }
        }

        let config = Config::builder().invocation_id_generator(FixedInvocationId);
        let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(
            vec![Some("fixed".to_owned())],
            header(&headers, "amz-sdk-invocation-id")
        );
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn the_request_info_header_counts_the_attempts() {
        fn unavailable_once(attempt: usize) -> http_1x::Response<SdkBody> {
            match attempt {
                0 => http_1x::Response::builder()
                    .status(503)
                    .body(SdkBody::from("{}"))
                    .unwrap(),
                _ => ok(attempt),
            }
        }
        let (client, headers) = headers_client(
            "smithy.example#CustomEndpoint",
            Config::builder(),
            unavailable_once,
        );
        client.call("GetGauge").send().await.unwrap();
        let request_info: Vec<String> = header(&headers, "amz-sdk-request")
            .into_iter()
            .map(Option::unwrap)
            .collect();
        assert_eq!(2, request_info.len());
        assert!(
            request_info[0].starts_with("attempt=1; max=3"),
            "{request_info:?}"
        );
        assert!(
            request_info[1].starts_with("attempt=2; max=3"),
            "{request_info:?}"
        );
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn a_clock_skew_error_is_retried() {
        fn skewed_once(attempt: usize) -> http_1x::Response<SdkBody> {
            match attempt {
                0 => http_1x::Response::builder()
                    .status(400)
                    .header("date", "Thu, 01 Jan 2015 00:00:00 GMT")
                    .body(SdkBody::from(r#"{"__type":"RequestTimeTooSkewed"}"#))
                    .unwrap(),
                _ => ok(attempt),
            }
        }
        let (client, headers) = headers_client(
            "smithy.example#CustomEndpoint",
            Config::builder(),
            skewed_once,
        );
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(2, headers.lock().unwrap().len());
    }

    #[tokio::test]
    async fn a_service_that_is_not_an_aws_service_sends_no_aws_sdk_headers() {
        let (client, headers) = headers_client("smithy.example#Gauges", Config::builder(), ok);
        client.call("GetGauge").send().await.unwrap();
        for name in [
            "x-amz-user-agent",
            "amz-sdk-invocation-id",
            "amz-sdk-request",
        ] {
            assert_eq!(vec![None], header(&headers, name), "{name}");
        }
    }

    #[tokio::test]
    async fn adaptive_retries_retry_a_server_error() {
        let config = Config::builder().retry_config(RetryConfig::adaptive().with_max_attempts(2));
        let (client, attempts) = unavailable_client("smithy.example#Gauges", config);
        client.call("GetGauge").send().await.unwrap_err();
        assert_eq!(2, *attempts.lock().unwrap());
    }

    // Returns a client for the Sprockets test model with `config` layered over the test config,
    // and the body of each request it sends.
    fn body_client(config: crate::config::Builder) -> (DynamicClient, Arc<Mutex<Vec<String>>>) {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let http_client = infallible_client_fn(move |request| {
            let body = request.body().bytes().unwrap_or_default();
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(body).into_owned());
            http_1x::Response::builder()
                .status(200)
                .body(SdkBody::from("{}"))
                .unwrap()
        });
        let client = client_with(Config::builder().http_client(http_client).merge(config));
        (client, bodies)
    }

    // Returns the `clientToken` of each request body, or `None` for a body without one.
    fn tokens(bodies: &Mutex<Vec<String>>) -> Vec<Option<String>> {
        bodies
            .lock()
            .unwrap()
            .iter()
            .map(|body| {
                let (_, rest) = body.split_once(r#""clientToken":""#)?;
                rest.split_once('"').map(|(token, _)| token.to_owned())
            })
            .collect()
    }

    fn client_token(token: Document) -> Document {
        Document::Object([("clientToken".to_owned(), token)].into())
    }

    // Whether `token` has the form of a version 4 UUID.
    fn is_uuid_v4(token: &str) -> bool {
        let bytes = token.as_bytes();
        bytes.len() == 36
            && bytes[14] == b'4'
            && token.char_indices().all(|(index, c)| match index {
                8 | 13 | 18 | 23 => c == '-',
                _ => c.is_ascii_hexdigit(),
            })
    }

    #[tokio::test]
    async fn an_unset_or_null_idempotency_token_gets_a_new_uuid() {
        let (client, bodies) = body_client(Config::builder());
        client.call("StartSprocket").send().await.unwrap();
        client
            .call("StartSprocket")
            .input(client_token(Document::Null))
            .send()
            .await
            .unwrap();
        let tokens: Vec<String> = tokens(&bodies).into_iter().flatten().collect();
        assert_eq!(2, tokens.len());
        assert!(tokens.iter().all(|token| is_uuid_v4(token)), "{tokens:?}");
        assert_ne!(tokens[0], tokens[1]);
    }

    #[tokio::test]
    async fn a_set_idempotency_token_is_kept() {
        let (client, bodies) = body_client(Config::builder());
        for token in ["abcd", ""] {
            client
                .call("StartSprocket")
                .input(client_token(Document::String(token.to_owned())))
                .send()
                .await
                .unwrap();
        }
        assert_eq!(
            vec![Some("abcd".to_owned()), Some(String::new())],
            tokens(&bodies)
        );
    }

    #[tokio::test]
    async fn an_operation_without_an_idempotency_token_member_gets_no_token() {
        let (client, bodies) = body_client(Config::builder());
        client.call("CreateSprocket").send().await.unwrap();
        assert_eq!(vec!["{}".to_owned()], *bodies.lock().unwrap());
    }

    #[tokio::test]
    async fn a_fixed_idempotency_token_provider_gives_its_token() {
        use crate::config::IdempotencyTokenProvider;
        let config = Config::builder().put(IdempotencyTokenProvider::fixed("abcd"));
        let (client, bodies) = body_client(config);
        client.call("StartSprocket").send().await.unwrap();
        assert_eq!(vec![Some("abcd".to_owned())], tokens(&bodies));
    }

    #[tokio::test]
    async fn a_seeded_idempotency_token_provider_repeats_its_tokens_across_calls() {
        use crate::config::IdempotencyTokenProvider;
        let run = || async {
            let config = Config::builder().put(IdempotencyTokenProvider::with_seed(42));
            let (client, bodies) = body_client(config);
            for _ in 0..2 {
                client.call("StartSprocket").send().await.unwrap();
            }
            tokens(&bodies)
        };
        let first = run().await;
        assert_eq!(first, run().await);
        assert_ne!(first[0], first[1]);
    }

    #[tokio::test]
    async fn a_reused_per_call_config_with_a_seeded_provider_gives_each_call_a_new_token() {
        use crate::config::IdempotencyTokenProvider;
        let (client, bodies) = body_client(Config::builder());
        let config_override = Config::builder().put(IdempotencyTokenProvider::with_seed(42));
        for _ in 0..2 {
            client
                .call("StartSprocket")
                .config_override(config_override.clone())
                .send()
                .await
                .unwrap();
        }
        let tokens = tokens(&bodies);
        assert_ne!(tokens[0], tokens[1]);
    }

    #[tokio::test]
    async fn a_per_call_idempotency_token_provider_wins_over_the_client_provider() {
        use crate::config::IdempotencyTokenProvider;
        let config = Config::builder().put(IdempotencyTokenProvider::fixed("abcd"));
        let (client, bodies) = body_client(config);
        client
            .call("StartSprocket")
            .config_override(Config::builder().put(IdempotencyTokenProvider::fixed("efgh")))
            .send()
            .await
            .unwrap();
        assert_eq!(vec![Some("efgh".to_owned())], tokens(&bodies));
    }

    // Returns the 111-byte request body that `upload` sends.
    fn upload_body() -> String {
        format!(r#"{{"data":"{}"}}"#, "a".repeat(100))
    }

    // `Sent` holds the `Content-Encoding` header and the body of a request.
    #[derive(Debug, PartialEq)]
    struct Sent {
        encoding: Option<String>,
        body: Vec<u8>,
    }

    impl Sent {
        fn plain() -> Self {
            Self {
                encoding: None,
                body: upload_body().into_bytes(),
            }
        }

        fn is_gzip(&self) -> bool {
            self.encoding.as_deref() == Some("gzip") && self.body.starts_with(&[0x1f, 0x8b])
        }
    }

    // Calls `operation` with the `upload_body` input, on a client with `config` layered over the
    // test config, and `config_override` for the call. Returns the request the client sent.
    async fn upload(
        operation: &str,
        config: crate::config::Builder,
        config_override: crate::config::Builder,
    ) -> Sent {
        let (http_client, request) = capture_request(None);
        let client = client_with(Config::builder().http_client(http_client).merge(config));
        let input =
            Document::Object([("data".to_owned(), Document::String("a".repeat(100)))].into());
        client
            .call(operation)
            .input(input)
            .config_override(config_override)
            .send()
            .await
            .unwrap();
        let request = request.expect_request();
        let body = request.body().bytes().unwrap().to_vec();
        let length = request.headers().get("content-length").map(str::to_owned);
        assert_eq!(Some(body.len().to_string()), length);
        Sent {
            encoding: request.headers().get("content-encoding").map(str::to_owned),
            body,
        }
    }

    fn min_size(bytes: u32) -> crate::config::Builder {
        use crate::config::RequestMinCompressionSizeBytes;
        Config::builder().put(RequestMinCompressionSizeBytes::new(bytes).unwrap())
    }

    #[tokio::test]
    async fn a_body_of_at_least_the_minimum_size_is_gzipped() {
        let sent = upload("UploadSprocket", min_size(111), Config::builder()).await;
        assert!(sent.is_gzip(), "{sent:?}");
    }

    #[tokio::test]
    async fn a_body_below_the_minimum_size_is_sent_as_is() {
        let sent = upload("UploadSprocket", min_size(112), Config::builder()).await;
        assert_eq!(Sent::plain(), sent);
    }

    #[tokio::test]
    async fn the_default_minimum_size_is_10240_bytes() {
        let sent = upload("UploadSprocket", Config::builder(), Config::builder()).await;
        assert_eq!(Sent::plain(), sent);
    }

    #[tokio::test]
    async fn disabled_request_compression_sends_the_body_as_is() {
        use crate::config::DisableRequestCompression;
        let config = min_size(0).put(DisableRequestCompression(true));
        let sent = upload("UploadSprocket", config, Config::builder()).await;
        assert_eq!(Sent::plain(), sent);
    }

    #[tokio::test]
    async fn per_call_request_compression_keys_win_over_the_client_keys() {
        use crate::config::DisableRequestCompression;
        let config = min_size(112).put(DisableRequestCompression(true));
        let config_override = min_size(0).put(DisableRequestCompression(false));
        let sent = upload("UploadSprocket", config, config_override).await;
        assert!(sent.is_gzip(), "{sent:?}");
    }

    #[tokio::test]
    async fn an_operation_without_gzip_in_its_encodings_sends_the_body_as_is() {
        let sent = upload("UploadZstdSprocket", min_size(0), Config::builder()).await;
        assert_eq!(Sent::plain(), sent);
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn sdk_config_sets_the_request_compression_keys() {
        let sdk_config = |disable| {
            let sdk_config = aws_types::SdkConfig::builder()
                .disable_request_compression(disable)
                .request_min_compression_size_bytes(0)
                .build();
            crate::config::Builder::from(&sdk_config)
        };
        let sent = upload("UploadSprocket", sdk_config(false), Config::builder()).await;
        assert!(sent.is_gzip(), "{sent:?}");
        let sent = upload("UploadSprocket", sdk_config(true), Config::builder()).await;
        assert_eq!(Sent::plain(), sent);
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn an_invalid_sdk_config_minimum_fails_only_calls_with_request_compression() {
        let sdk_config = aws_types::SdkConfig::builder()
            .disable_request_compression(true)
            .request_min_compression_size_bytes(10_485_761)
            .build();
        let client = client_with(crate::config::Builder::from(&sdk_config));
        let error = client.call("UploadSprocket").send().await.unwrap_err();
        assert!(
            matches!(error, SdkError::ConstructionFailure(_)),
            "{error:?}"
        );
        client.call("CreateSprocket").send().await.unwrap();
    }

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

    #[test]
    fn a_minimum_compression_size_above_10_mib_is_an_error() {
        use crate::config::RequestMinCompressionSizeBytes;
        assert!(RequestMinCompressionSizeBytes::new(10_485_760).is_ok());
        assert!(RequestMinCompressionSizeBytes::new(10_485_761).is_err());
    }

    // `SeeInput` is an interceptor that records the input it sees before execution: the `id`
    // member and the shape ID of the input schema.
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
        let input = object([("id", Document::Number(Number::PosInt(1)))]);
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

    fn shape(id: &str) -> aws_smithy_lang::ShapeId {
        aws_smithy_lang::ShapeId::new(id).unwrap()
    }

    #[test]
    fn a_struct_value_has_the_schema_of_its_shape() {
        let (client, _request) = client(200, "{}");
        let tag = object([("key", Document::String("color".to_owned()))]);
        let value = client
            .struct_value(&shape("smithy.example#Tag"), tag)
            .unwrap();
        assert_eq!("smithy.example#Tag", value.schema().shape_id().as_str());
    }

    #[test]
    fn a_nested_struct_value_serializes_by_its_schema() {
        use aws_smithy_schema::document::DiscriminatedDocumentExt;
        use aws_smithy_types::DiscriminatedDocument;
        let (client, _request) = client(200, "{}");
        let members = object([
            ("id", Document::String("1".to_owned())),
            (
                "tags",
                Document::Array(vec![object([(
                    "key",
                    Document::String("color".to_owned()),
                )])]),
            ),
        ]);
        let value = client
            .struct_value(
                &shape("smithy.example#UpdateSprocketInput"),
                members.clone(),
            )
            .unwrap();
        let document = DiscriminatedDocument::from_struct(value.schema(), &value).unwrap();
        assert_eq!(
            Some("smithy.example#UpdateSprocketInput"),
            document.discriminator()
        );
        assert_eq!(&members, document.document());
    }

    #[test]
    fn a_struct_value_that_does_not_match_its_schema_fails() {
        let (client, _request) = client(200, "{}");
        let tag = object([("key", Document::Number(Number::PosInt(5)))]);
        let err = client
            .struct_value(&shape("smithy.example#Tag"), tag)
            .err()
            .expect("the value has the wrong type");
        assert_eq!("/key", err.path());
        assert_eq!(&InputErrorKind::WrongType, err.kind());
    }

    #[test]
    fn a_struct_value_of_an_unknown_shape_fails() {
        let (client, _request) = client(200, "{}");
        let err = client
            .struct_value(&shape("smithy.example#Nope"), object([]))
            .err()
            .expect("the service reaches no such shape");
        assert_eq!(&InputErrorKind::UnknownShape, err.kind());
    }

    #[test]
    fn a_struct_value_of_a_list_shape_fails() {
        let (client, _request) = client(200, "{}");
        let err = client
            .struct_value(&shape("smithy.example#TagList"), object([]))
            .err()
            .expect("a list is not a structure");
        assert_eq!(&InputErrorKind::NotAStructureOrUnion, err.kind());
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
}
