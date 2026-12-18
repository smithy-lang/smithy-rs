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

// Sets the SigV4 signing options that differ by service. An endpoint auth scheme with
// `disableDoubleEncoding` or `disableNormalizePath` still wins at signing time.
#[derive(Debug)]
pub(crate) struct SigningOptionsInterceptor {
    pub(crate) content_sha256_header: bool,
    pub(crate) double_uri_encode: bool,
    pub(crate) normalize_uri_path: bool,
}

impl Intercept for SigningOptionsInterceptor {
    fn name(&self) -> &'static str {
        "SigningOptionsInterceptor"
    }

    fn modify_before_signing(
        &self,
        _context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        if let Some(config) = cfg.get_mut::<SigV4OperationSigningConfig>() {
            config.signing_options.content_sha256_header = self.content_sha256_header;
            config.signing_options.double_uri_encode = self.double_uri_encode;
            config.signing_options.normalize_uri_path = self.normalize_uri_path;
        }
        Ok(())
    }
}
