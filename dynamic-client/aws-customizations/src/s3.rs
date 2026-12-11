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

use aws_runtime::auth::SigV4OperationSigningConfig;
use aws_runtime::retries::classifiers::{AwsErrorCodeClassifier, TRANSIENT_ERRORS};
use aws_smithy_dynamic_client::config::ClaimedCustomization;
use aws_smithy_dynamic_client::error::DynamicOperationError;
use aws_smithy_dynamic_client_api::customization::{
    SharedModelTransformer, SharedResponseInterpreter,
};
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::{
    BeforeDeserializationInterceptorContextMut, BeforeTransmitInterceptorContextMut,
};
use aws_smithy_runtime_api::client::interceptors::{Intercept, SharedInterceptor};
use aws_smithy_runtime_api::client::runtime_components::{
    RuntimeComponents, RuntimeComponentsBuilder,
};
use aws_smithy_runtime_api::client::runtime_plugin::{RuntimePlugin, StaticRuntimePlugin};
use aws_smithy_types::config_bag::{ConfigBag, Layer};
use aws_smithy_types::date_time::{DateTime, Format};

mod errors;
mod model;

use errors::S3ErrorRules;
use model::S3ModelTransformer;

const S3: ShapeId = ShapeId::from_static("aws.customizations#s3");

/// Returns the plugin for a dynamic client of Amazon S3.
///
/// The plugin claims `aws.customizations#s3`. The S3 service requires this customization.
/// Without the plugin, building an S3 client fails.
pub fn plugin() -> impl RuntimePlugin {
    let mut layer = Layer::new("S3Customization");
    layer.store_append(ClaimedCustomization::new(S3));
    layer.store_append(SharedModelTransformer::new(S3ModelTransformer));
    layer.store_append(SharedResponseInterpreter::new(S3ErrorRules));
    let mut transient_errors = TRANSIENT_ERRORS.to_vec();
    transient_errors.push("InternalError");
    StaticRuntimePlugin::new()
        .with_config(layer.freeze())
        .with_runtime_components(
            RuntimeComponentsBuilder::new("S3Customization")
                .with_interceptor(SharedInterceptor::permanent(ContentSha256Interceptor))
                .with_interceptor(SharedInterceptor::permanent(ExpiresInterceptor))
                .with_retry_classifier(
                    AwsErrorCodeClassifier::<DynamicOperationError>::builder()
                        .transient_errors(transient_errors)
                        .build(),
                ),
        )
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
