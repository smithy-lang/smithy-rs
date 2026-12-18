/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Adds `content-md5` to operations with `@httpChecksumRequired`.

use aws_smithy_lang::shape::OperationView;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextMut;
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::base64;
use aws_smithy_types::config_bag::ConfigBag;
use md5::{Digest, Md5};

const HTTP_CHECKSUM_REQUIRED: ShapeId = ShapeId::from_static("smithy.api#httpChecksumRequired");

// Returns an interceptor that adds `content-md5` when the operation requires a checksum but
// names no algorithm.
pub(crate) fn http_checksum_required_interceptor(
    operation: &OperationView<'_>,
) -> Option<HttpChecksumRequiredInterceptor> {
    operation
        .has_trait(&HTTP_CHECKSUM_REQUIRED)
        .then_some(HttpChecksumRequiredInterceptor)
}

#[derive(Debug)]
pub(crate) struct HttpChecksumRequiredInterceptor;

impl Intercept for HttpChecksumRequiredInterceptor {
    fn name(&self) -> &'static str {
        "HttpChecksumRequiredInterceptor"
    }

    fn modify_before_signing(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        _cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let request = context.request_mut();
        let Some(body) = request.body().bytes() else {
            return Err("httpChecksumRequired cannot be applied to a streaming body".into());
        };
        let checksum = Md5::digest(body);
        request
            .headers_mut()
            .insert("content-md5", base64::encode(&checksum[..]));
        Ok(())
    }
}
