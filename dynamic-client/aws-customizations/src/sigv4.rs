/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use aws_runtime::auth::SigV4OperationSigningConfig;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextMut;
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::config_bag::ConfigBag;

// Adds `x-amz-content-sha256` to every SigV4-signed request.
#[derive(Debug)]
pub(crate) struct ContentSha256Interceptor;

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

// Disables URI path normalization for S3, which signs the path as sent.
#[derive(Debug)]
pub(crate) struct NormalizeUriPathInterceptor;

impl Intercept for NormalizeUriPathInterceptor {
    fn name(&self) -> &'static str {
        "S3NormalizeUriPathInterceptor"
    }

    fn modify_before_signing(
        &self,
        _context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        if let Some(config) = cfg.get_mut::<SigV4OperationSigningConfig>() {
            config.signing_options.normalize_uri_path = false;
        }
        Ok(())
    }
}
