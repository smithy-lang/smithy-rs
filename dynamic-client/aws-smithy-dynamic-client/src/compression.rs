/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Request compression for operations with `@requestCompression`.

use crate::config::{Applies, ConfigKey};
use aws_smithy_compression::body::compress::CompressedBody;
use aws_smithy_compression::{CompressionAlgorithm, CompressionOptions};
use aws_smithy_lang::shape::OperationView;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime::client::sdk_feature::SmithySdkFeature;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::{
    BeforeSerializationInterceptorContextRef, BeforeTransmitInterceptorContextMut,
};
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};

const REQUEST_COMPRESSION: ShapeId = ShapeId::from_static("smithy.api#requestCompression");

/// Turns off request compression when set to `true`.
///
/// An operation with `@requestCompression` compresses its request body by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisableRequestCompression(pub bool);

impl Storable for DisableRequestCompression {
    type Storer = StoreReplace<Self>;
}

impl ConfigKey for DisableRequestCompression {
    const APPLIES: &'static [Applies] = &[Applies::Trait(REQUEST_COMPRESSION)];
}

/// The smallest request body, in bytes, that an operation with `@requestCompression` compresses.
///
/// The default is 10,240 bytes.
///
/// ```
/// use aws_smithy_dynamic_client::config::{Config, RequestMinCompressionSizeBytes};
///
/// let config = Config::builder().put(RequestMinCompressionSizeBytes::new(1024).unwrap());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestMinCompressionSizeBytes(pub(crate) u32);

impl RequestMinCompressionSizeBytes {
    /// Creates the key. Returns an error when `bytes` is above 10,485,760.
    pub fn new(bytes: u32) -> Result<Self, BoxError> {
        CompressionOptions::default().with_min_compression_size_bytes(bytes)?;
        Ok(Self(bytes))
    }
}

impl Storable for RequestMinCompressionSizeBytes {
    type Storer = StoreReplace<Self>;
}

impl ConfigKey for RequestMinCompressionSizeBytes {
    const APPLIES: &'static [Applies] = &[Applies::Trait(REQUEST_COMPRESSION)];
}

// Returns whether the operation's `@requestCompression` lists gzip. Gzip is the only encoding the
// client supports.
pub(crate) fn uses_gzip(operation: &OperationView<'_>) -> bool {
    // TODO(aws-smithy-schema): Read the encodings from the operation schema, once one carries the
    // operation's traits:
    //
    //     let encodings = operation_schema.traits().get_as::<RequestCompressionTrait>();
    operation
        .get_trait(&REQUEST_COMPRESSION)
        .and_then(|node| node.as_object())
        .and_then(|object| object.get("encodings"))
        .and_then(|encodings| encodings.as_array())
        .is_some_and(|encodings| {
            encodings
                .iter()
                .any(|encoding| encoding.as_str() == Some("gzip"))
        })
}

// The compression options of one call. `read_before_execution` checks and stores them.
#[derive(Debug)]
struct CallCompressionOptions(CompressionOptions);

impl Storable for CallCompressionOptions {
    type Storer = StoreReplace<Self>;
}

// Gzips a request body of at least the minimum size, and sets `Content-Encoding: gzip`.
#[derive(Debug)]
pub(crate) struct RequestCompressionInterceptor;

impl Intercept for RequestCompressionInterceptor {
    fn name(&self) -> &'static str {
        "RequestCompressionInterceptor"
    }

    // This hook fails the call when the minimum size is invalid, even with compression disabled.
    // `From<&SdkConfig>` copies the minimum without a check, so an invalid `SdkConfig` minimum
    // fails here.
    fn read_before_execution(
        &self,
        _context: &BeforeSerializationInterceptorContextRef<'_>,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let disable = cfg
            .load::<DisableRequestCompression>()
            .is_some_and(|disable| disable.0);
        let mut options = CompressionOptions::default().with_enabled(!disable);
        if let Some(min) = cfg.load::<RequestMinCompressionSizeBytes>() {
            options = options.with_min_compression_size_bytes(min.0)?;
        }
        cfg.interceptor_state()
            .store_put(CallCompressionOptions(options));
        Ok(())
    }

    fn modify_before_retry_loop(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let CallCompressionOptions(options) = cfg
            .load::<CallCompressionOptions>()
            .expect("stored in `read_before_execution`");
        if !options.is_enabled() {
            tracing::trace!("request compression is disabled");
            return Ok(());
        }
        let options = options.clone();
        let request = context.request_mut();
        // Compressing a small body can make it larger. The interceptor compresses a body of unknown
        // size.
        if let Some(size) = request.body().content_length() {
            if size < u64::from(options.min_compression_size_bytes()) {
                tracing::trace!(
                    size,
                    min = options.min_compression_size_bytes(),
                    "request body is below the minimum compression size"
                );
                return Ok(());
            }
        }
        let gzip = CompressionAlgorithm::Gzip.into_impl_http_body_1_x(&options);
        request
            .headers_mut()
            .append(gzip.header_name(), gzip.header_value());
        let body = request.take_body();
        let body = if body.is_streaming() {
            request
                .headers_mut()
                .remove(http_1x::header::CONTENT_LENGTH);
            body.map(move |body| SdkBody::from_body_1_x(CompressedBody::new(body, gzip.clone())))
        } else {
            let body = CompressedBody::new(body, gzip).into_compressed_sdk_body()?;
            let length = body
                .content_length()
                .expect("an in-memory body has a length");
            request
                .headers_mut()
                .insert(http_1x::header::CONTENT_LENGTH, length.to_string());
            body
        };
        *request.body_mut() = body;
        cfg.interceptor_state()
            .store_append(SmithySdkFeature::GzipRequestCompression);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::RequestMinCompressionSizeBytes;

    #[test]
    fn a_minimum_compression_size_above_10_mib_is_an_error() {
        assert!(RequestMinCompressionSizeBytes::new(10_485_760).is_ok());
        assert!(RequestMinCompressionSizeBytes::new(10_485_761).is_err());
    }
}
