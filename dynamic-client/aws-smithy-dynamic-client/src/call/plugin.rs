/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::auth;
use crate::client::{modeled_sdk_id, warn_unused_keys};
use crate::compression::{self, RequestCompressionInterceptor};
use crate::config::{self, puts_plugin, ConfigParts};
use crate::endpoint::{apply_endpoint_url, EndpointParamsInterceptor, InvalidEndpointUrl};
use crate::error::DynamicOperationError;
use crate::idempotency::{self, IdempotencyTokenInterceptor};
use crate::serde::{event_stream, DocumentDeserializer, DocumentSerializer};
use crate::DynamicClient;
use aws_smithy_lang::traversal::Walker;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime::client::auth::no_auth::{NoAuthScheme, NO_AUTH_SCHEME_ID};
use aws_smithy_runtime::client::identity::no_auth::NoAuthIdentityResolver;
#[cfg(not(feature = "aws"))]
use aws_smithy_runtime::client::identity::IdentityCache;
use aws_smithy_runtime::client::retries::classifiers::{
    ModeledAsRetryableClassifier, TransientErrorClassifier,
};
use aws_smithy_runtime::client::stalled_stream_protection::StalledStreamProtectionInterceptor;
use aws_smithy_runtime_api::client::auth::{AuthSchemeOptionResolverParams, SharedAuthScheme};
use aws_smithy_runtime_api::client::identity::SharedIdentityResolver;
use aws_smithy_runtime_api::client::interceptors::SharedInterceptor;
use aws_smithy_runtime_api::client::orchestrator::{Metadata, SensitiveOutput};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::{SharedRuntimePlugin, StaticRuntimePlugin};
use aws_smithy_runtime_api::client::ser_de::{SharedRequestSerializer, SharedResponseDeserializer};
use aws_smithy_types::config_bag::Layer;

const SENSITIVE: ShapeId = ShapeId::from_static("smithy.api#sensitive");

// These operations can run longer than the stall grace period without transferring data.
const STALLED_STREAM_OPT_OUT_IDS: &[&str] = &[
    "com.amazonaws.lambda#Invoke",
    "com.amazonaws.lambda#InvokeAsync",
    "com.amazonaws.s3#CopyObject",
];

// Returns the operation plugin of one call. The plugin stores the same config as a generated
// operation plugin.
pub(crate) fn operation_plugin(client: &DynamicClient, operation: &ShapeId) -> StaticRuntimePlugin {
    let mut layer = Layer::new("DynamicOperation");
    layer.store_put(SharedRequestSerializer::new(DocumentSerializer));
    layer.store_put(SharedResponseDeserializer::new(DocumentDeserializer::new(
        client.state.schemas.clone(),
        operation.clone(),
    )));
    layer.store_put(Metadata::new(
        operation.name().to_owned(),
        client.state.sdk_id.to_string(),
    ));
    let model = client.state.schemas.model();
    let operation_view = model
        .get_shape(operation)
        .and_then(|shape| shape.as_shape())
        .and_then(|shape| shape.as_operation())
        .expect("the client's operations are operation shapes of the model");
    // Without `SensitiveOutput`, the orchestrator logs the whole response body at trace level.
    // As in generated clients, the walk looks at each shape that the output structure reaches. It
    // skips the output structure itself.
    // TODO(aws-smithy-lang): Replace the walk with a `SensitiveIndex`, as generated clients use,
    // once aws-smithy-lang has one. The index must also look at the output structure itself, the
    // operation errors, and the service errors, as
    // https://github.com/smithy-lang/smithy-rs/issues/5071 asks of generated clients. Then enable
    // `a_sensitive_output_structure_or_error_hides_the_response_body`. The check becomes:
    //
    //     if model.knowledge::<SensitiveIndex<'_>>().has_sensitive_output(&operation_view) {
    //         layer.store_put(SensitiveOutput);
    //     }
    if Walker::new()
        .walk(operation_view.output_shape())
        .skip(1)
        .any(|shape| shape.has_trait(&SENSITIVE))
    {
        layer.store_put(SensitiveOutput);
    }
    let auth_params = auth::params(model, &client.service_view(), &operation_view);
    #[cfg(feature = "aws")]
    auth::aws::store_operation_auth(&operation_view, auth_params.auth_schemes(), &mut layer);
    layer.store_put(AuthSchemeOptionResolverParams::new(auth_params));
    let mut components = RuntimeComponentsBuilder::new("DynamicOperation")
        .with_interceptor(SharedInterceptor::permanent(
            EndpointParamsInterceptor::new(
                client.state.endpoint_parameters.clone(),
                &operation_view,
            ),
        ))
        .with_retry_classifier(TransientErrorClassifier::<DynamicOperationError>::new())
        .with_retry_classifier(ModeledAsRetryableClassifier::<DynamicOperationError>::new())
        .with_auth_scheme(SharedAuthScheme::new(NoAuthScheme::new()))
        .with_identity_resolver(
            NO_AUTH_SCHEME_ID,
            SharedIdentityResolver::new(NoAuthIdentityResolver::new()),
        );
    if let Some(member) = idempotency::token_member(&operation_view) {
        components.push_interceptor(SharedInterceptor::permanent(
            IdempotencyTokenInterceptor::new(member),
        ));
    }
    #[cfg(feature = "aws")]
    if let Some(interceptor) = crate::checksum::request_checksum_interceptor(&operation_view) {
        components.push_interceptor(SharedInterceptor::permanent(interceptor));
        // The checksum interceptor sets the trailer of the encoded body, so the client adds it
        // first.
        if crate::aws_chunked::has_streaming_input(&operation_view) {
            components.push_interceptor(SharedInterceptor::permanent(
                crate::aws_chunked::AwsChunkedContentEncodingInterceptor,
            ));
        }
    }
    if let Some(interceptor) =
        crate::checksum_required::http_checksum_required_interceptor(&operation_view)
    {
        components.push_interceptor(SharedInterceptor::permanent(interceptor));
    }
    #[cfg(feature = "aws")]
    if let Some(interceptor) = crate::checksum::response_checksum_interceptor(&operation_view) {
        components.push_interceptor(SharedInterceptor::permanent(interceptor));
    }
    if compression::uses_gzip(&operation_view) {
        components.push_interceptor(SharedInterceptor::permanent(RequestCompressionInterceptor));
    }
    // An event stream needs no stalled-stream protection. The operations in the opt-out list can
    // run longer than the grace period without transferring data.
    let operation_schema = client
        .state
        .schemas
        .operation(operation)
        .expect("the client's operations are operation shapes of the model");
    if !STALLED_STREAM_OPT_OUT_IDS.contains(&operation.as_str())
        && event_stream(operation_schema.input()).is_none()
        && event_stream(operation_schema.output()).is_none()
    {
        components.push_interceptor(SharedInterceptor::permanent(
            StalledStreamProtectionInterceptor::default(),
        ));
    }
    #[cfg(feature = "aws")]
    if modeled_sdk_id(&client.service_view()).is_some() {
        // An AWS service marks throttling and transient errors by error code, such as
        // `ThrottlingException`. An AWS SDK client retries those codes, and so does this client.
        // A generated client for another service does not.
        components
            .push_retry_classifier(aws_runtime::retries::classifiers::AwsErrorCodeClassifier::<
                DynamicOperationError,
            >::new());
        // An AWS SDK client retries a clock skew error, such as `RequestTimeTooSkewed`, and signs
        // the retry with the corrected time. This client does the same.
        components.push_retry_classifier(aws_runtime::service_clock_skew::ServiceClockSkewClassifier::<
            DynamicOperationError,
        >::new());
    }
    StaticRuntimePlugin::new()
        .with_config(layer.freeze())
        .with_runtime_components(components)
}

// Returns the plugins of a per-call config override, in the order generated clients apply them.
// The override's runtime plugins come first, then a plugin for the override's config. The
// values set by `put` come last. Fails on an invalid `endpoint_url`.
pub(super) fn per_call_plugins(
    client: &DynamicClient,
    mut config_override: config::Builder,
) -> Result<Vec<SharedRuntimePlugin>, InvalidEndpointUrl> {
    let mut child_config = config_override.clone();
    child_config.interceptors.clear();
    let mut child_layer = Layer::new("DynamicChildCallConfig");
    child_layer.store_put(crate::client::child::PerCallConfig(child_config));
    let puts = std::mem::take(&mut config_override.puts);
    let endpoint_url = config_override.endpoint_url.take();
    warn_unused_keys(
        &client.service_view(),
        client.state.endpoint_parameters.as_deref(),
        &puts,
        &client.state.unused_keys,
    );
    let ConfigParts {
        mut layer,
        mut components,
        runtime_plugins: mut plugins,
    } = config_override.into_parts("DynamicConfigOverride");
    let service = client.service_view();
    if let Some(url) = endpoint_url.and_then(|url| url.resolve(modeled_sdk_id(&service))) {
        let parameters = client.state.endpoint_parameters.as_deref();
        apply_endpoint_url(url, parameters, &mut layer, &mut components)?;
    }
    // An override with its own identity resolver gets a short-lived identity cache, so the
    // client's cache gains no partition for it. With the `aws` feature, use the same cache as an
    // AWS SDK client. Other builds use a lazy cache with one partition.
    if components.has_identity_resolvers() && components.identity_cache().is_none() {
        #[cfg(feature = "aws")]
        components.set_identity_cache(Some(
            aws_runtime::static_stability::StaticStabilityCache::builder().build(),
        ));
        #[cfg(not(feature = "aws"))]
        components.set_identity_cache(Some(IdentityCache::lazy().max_partitions(1).build()));
    }
    plugins.push(SharedRuntimePlugin::new(
        StaticRuntimePlugin::new()
            .with_config(layer.freeze())
            .with_runtime_components(components),
    ));
    plugins.extend(puts_plugin(&puts).map(SharedRuntimePlugin::new));
    plugins.push(SharedRuntimePlugin::new(
        StaticRuntimePlugin::new().with_config(child_layer.freeze()),
    ));
    Ok(plugins)
}
