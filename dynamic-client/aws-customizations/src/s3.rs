/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! ```no_run
//! use aws_smithy_dynamic_client::config::{BehaviorVersion, Config};
//! use aws_smithy_dynamic_client::DynamicClient;
//!
//! let s3 = DynamicClient::builder()
//!     .model_file("s3.json")
//!     .config(
//!         Config::builder()
//!             .behavior_version(BehaviorVersion::latest())
//!             .runtime_plugin(aws_customizations::s3::plugin()),
//!     )
//!     .build()?;
//! # Ok::<_, aws_smithy_dynamic_client::BuildError>(())
//! ```

use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use aws_runtime::auth::SigV4OperationSigningConfig;
use aws_runtime::retries::classifiers::{AwsErrorCodeClassifier, TRANSIENT_ERRORS};
use aws_smithy_dynamic_client::config::ClaimedCustomization;
use aws_smithy_dynamic_client::error::DynamicOperationError;
use aws_smithy_dynamic_client_api::customization::{
    SharedModelTransformer, SharedResponseInterpreter,
};
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::identity::SharedIdentityResolver;
use aws_smithy_runtime_api::client::interceptors::context::{
    BeforeDeserializationInterceptorContextMut, BeforeTransmitInterceptorContextMut,
};
use aws_smithy_runtime_api::client::interceptors::{Intercept, SharedInterceptor};
use aws_smithy_runtime_api::client::runtime_components::{
    RuntimeComponents, RuntimeComponentsBuilder,
};
use aws_smithy_runtime_api::client::runtime_plugin::{Order, RuntimePlugin};
use aws_smithy_types::config_bag::{ConfigBag, FrozenLayer, Layer};
use aws_smithy_types::date_time::{DateTime, Format};
use std::borrow::Cow;

mod errors;
pub(crate) mod express;
mod model;

use errors::S3ErrorRules;
use model::S3ModelTransformer;

const S3: ShapeId = ShapeId::from_static("aws.customizations#s3");

/// Returns the plugin for a dynamic client of Amazon S3.
///
/// The plugin claims `aws.customizations#s3`. The S3 service requires this customization, so
/// building an S3 client without the plugin fails. The plugin also adds S3 Express, which signs
/// directory-bucket calls with session credentials from `CreateSession`.
///
/// The plugin reads `AWS_S3_DISABLE_EXPRESS_SESSION_AUTH` when the client is built. A
/// `DisableS3ExpressSessionAuth` value set with `EndpointParams` takes precedence over the
/// environment variable.
pub fn plugin() -> S3Plugin {
    S3Plugin {
        express_credentials_provider: None,
        default_identity_resolver: SharedIdentityResolver::new(
            express::DefaultS3ExpressIdentityProvider::new(),
        ),
        env_disabled: std::sync::OnceLock::new(),
    }
}

/// The runtime plugin for a dynamic client of Amazon S3.
///
/// Create one with [`plugin`]. The plugin gets S3 Express session credentials from
/// `CreateSession`. Use [`express_credentials_provider`](Self::express_credentials_provider) to
/// replace that credentials provider.
#[derive(Clone, Debug)]
pub struct S3Plugin {
    pub(super) express_credentials_provider: Option<SharedCredentialsProvider>,
    pub(super) default_identity_resolver: SharedIdentityResolver,
    pub(super) env_disabled: std::sync::OnceLock<Option<bool>>,
}

impl S3Plugin {
    pub(super) fn env_disabled(&self) -> Option<bool> {
        *self.env_disabled.get_or_init(express::env_disabled)
    }

    /// Sets the credentials provider for S3 Express One Zone.
    ///
    /// By default, the plugin gets session credentials from S3 `CreateSession`.
    pub fn express_credentials_provider(
        mut self,
        credentials_provider: impl ProvideCredentials + 'static,
    ) -> Self {
        self.express_credentials_provider =
            Some(SharedCredentialsProvider::new(credentials_provider));
        self
    }
}

impl RuntimePlugin for S3Plugin {
    fn order(&self) -> Order {
        // `Order::Defaults` keeps the environment value below a user's `put` value or runtime
        // plugin.
        Order::Defaults
    }

    fn config(&self) -> Option<FrozenLayer> {
        let mut layer = Layer::new("S3Customization");
        layer.store_append(ClaimedCustomization::new(S3));
        layer.store_append(SharedModelTransformer::new(S3ModelTransformer));
        layer.store_append(SharedResponseInterpreter::new(S3ErrorRules));
        express::config(self, &mut layer);
        Some(layer.freeze())
    }

    fn runtime_components(
        &self,
        current: &RuntimeComponentsBuilder,
    ) -> Cow<'_, RuntimeComponentsBuilder> {
        let mut transient_errors = TRANSIENT_ERRORS.to_vec();
        transient_errors.push("InternalError");
        let components = RuntimeComponentsBuilder::new("S3Customization")
            .with_interceptor(SharedInterceptor::permanent(ContentSha256Interceptor))
            .with_interceptor(SharedInterceptor::permanent(ExpiresInterceptor))
            .with_retry_classifier(
                AwsErrorCodeClassifier::<DynamicOperationError>::builder()
                    .transient_errors(transient_errors)
                    .build(),
            );
        Cow::Owned(components.merge_from(&express::runtime_components(self, current)))
    }
}

// Adds `x-amz-content-sha256` to every SigV4-signed S3 request.
#[derive(Debug)]
struct ContentSha256Interceptor;

impl Intercept for ContentSha256Interceptor {
    fn name(&self) -> &'static str {
        "S3ContentSha256Interceptor"
    }

    fn modify_before_signing(
        &self,
        _context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        if let Some(config) = cfg.get_mut::<SigV4OperationSigningConfig>() {
            config.signing_options.content_sha256_header = true;
        }
        Ok(())
    }
}

// Keeps the raw `Expires` header in `ExpiresString`. Removes `Expires` when the value is not
// an HTTP date, so the output's `Expires` member stays unset.
#[derive(Debug)]
struct ExpiresInterceptor;

impl Intercept for ExpiresInterceptor {
    fn name(&self) -> &'static str {
        "S3ExpiresInterceptor"
    }

    fn modify_before_deserialization(
        &self,
        context: &mut BeforeDeserializationInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        _cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let headers = context.response_mut().headers_mut();
        let Some(expires) = headers.get("Expires").map(str::to_owned) else {
            return Ok(());
        };
        if DateTime::from_str(&expires, Format::HttpDate).is_err() {
            headers.remove("Expires");
        }
        headers.insert("ExpiresString", expires);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{express, S3Plugin};
    use aws_credential_types::Credentials;
    use aws_smithy_dynamic_client::config::{
        BehaviorVersion, Config, EndpointParam, EndpointParams, Region,
    };
    use aws_smithy_dynamic_client::DynamicClient;
    use aws_smithy_http_client::test_util::infallible_client_fn;
    use aws_smithy_runtime_api::client::identity::SharedIdentityResolver;
    use aws_smithy_types::body::SdkBody;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    const SESSION: &str = "<CreateSessionResult><Credentials>\
        <SessionToken>session-token</SessionToken>\
        <SecretAccessKey>session-secret</SecretAccessKey>\
        <AccessKeyId>session-akid</AccessKeyId>\
        <Expiration>2035-01-01T00:00:00Z</Expiration>\
        </Credentials></CreateSessionResult>";
    const DISABLE: EndpointParam<bool> = EndpointParam::from_static("DisableS3ExpressSessionAuth");

    fn plugin_with_env(disabled: bool) -> S3Plugin {
        S3Plugin {
            express_credentials_provider: None,
            default_identity_resolver: SharedIdentityResolver::new(
                express::DefaultS3ExpressIdentityProvider::new(),
            ),
            env_disabled: std::sync::OnceLock::from(Some(disabled)),
        }
    }

    fn client(
        http_client: impl aws_smithy_runtime_api::client::http::HttpClient + 'static,
        plugin: S3Plugin,
    ) -> DynamicClient {
        DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models/s3.json"),
            )
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .region(Region::new("us-west-2"))
                    .credentials_provider(Credentials::for_tests()),
            )
            .config(Config::builder().runtime_plugin(plugin))
            .build()
            .unwrap()
    }

    fn input() -> aws_smithy_types::DocumentV2 {
        aws_smithy_types::DocumentV2::Object(
            [
                (
                    "Bucket".to_owned(),
                    aws_smithy_types::DocumentV2::String("bucket--usw2-az1--x-s3".to_owned()),
                ),
                (
                    "Key".to_owned(),
                    aws_smithy_types::DocumentV2::String("beans.txt".to_owned()),
                ),
            ]
            .into(),
        )
    }

    #[tokio::test]
    async fn env_disable_uses_regular_credentials() {
        let requests = Arc::new(Mutex::new(0));
        let count = requests.clone();
        let http_client = infallible_client_fn(move |request| {
            *count.lock().unwrap() += 1;
            assert!(request.headers().get("x-amz-s3session-token").is_none());
            http::Response::builder()
                .status(200)
                .body(SdkBody::empty())
                .unwrap()
        });
        let s3 = client(http_client, plugin_with_env(true));
        s3.call("GetObject").input(input()).send().await.unwrap();
        assert_eq!(1, *requests.lock().unwrap());
    }

    #[tokio::test]
    async fn user_endpoint_params_win_over_env_disable() {
        let requests = Arc::new(Mutex::new(0));
        let count = requests.clone();
        let http_client = infallible_client_fn(move |request| {
            *count.lock().unwrap() += 1;
            let body = if request.uri().to_string().ends_with("?session") {
                SESSION
            } else {
                ""
            };
            http::Response::builder()
                .status(200)
                .body(SdkBody::from(body))
                .unwrap()
        });
        let s3 = DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models/s3.json"),
            )
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .region(Region::new("us-west-2"))
                    .credentials_provider(Credentials::for_tests()),
            )
            .config(
                Config::builder()
                    .runtime_plugin(plugin_with_env(true))
                    .put(EndpointParams::new().set(&DISABLE, false)),
            )
            .build()
            .unwrap();
        s3.call("GetObject").input(input()).send().await.unwrap();
        assert_eq!(2, *requests.lock().unwrap(), "a CreateSession call");
    }
}
