/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Request checksums for operations with `@aws.protocols#httpChecksum`.

use aws_runtime::content_encoding::AwsChunkedBodyOptions;
use aws_smithy_checksums::body::calculate::ChecksumBody;
use aws_smithy_checksums::body::ChecksumCache;
use aws_smithy_checksums::http::HttpChecksum;
use aws_smithy_checksums::ChecksumAlgorithm;
use aws_smithy_lang::shape::OperationView;
use aws_smithy_lang::{Node, ShapeId};
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::{
    BeforeSerializationInterceptorContextMut, BeforeTransmitInterceptorContextMut,
};
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::checksum_config::RequestChecksumCalculation;
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};
use http::HeaderMap;
use std::mem;
use std::str::FromStr;

const HTTP_CHECKSUM: ShapeId = ShapeId::from_static("aws.protocols#httpChecksum");
const HTTP_HEADER: ShapeId = ShapeId::from_static("smithy.api#httpHeader");

// The algorithm of a request checksum when the call names none.
const DEFAULT_ALGORITHM: &str = "CRC32";

// Returns the request checksum interceptor of `operation`, or `None` when its `@httpChecksum`
// has no `requestAlgorithmMember` bound to a header.
pub(crate) fn request_checksum_interceptor(
    operation: &OperationView<'_>,
) -> Option<RequestChecksumInterceptor> {
    let http_checksum = operation.get_trait(&HTTP_CHECKSUM)?.as_object()?;
    let member_name = http_checksum
        .get("requestAlgorithmMember")
        .and_then(Node::as_str)?;
    let algorithm_header = operation
        .input_shape()
        .member(member_name)?
        .get_trait(&HTTP_HEADER)?
        .as_str()?
        .to_owned();
    let required = http_checksum
        .get("requestChecksumRequired")
        .and_then(Node::as_bool)
        .unwrap_or_default();
    Some(RequestChecksumInterceptor {
        algorithm_header,
        required,
    })
}

// Adds a checksum of the request body. The algorithm comes from the request's algorithm header.
// The call sets that header through the input member that `requestAlgorithmMember` specifies.
// Without one, the algorithm is CRC32, and the interceptor also sets the algorithm header.
//
// A body in memory gets the checksum in a header. A streaming body gets the checksum in a trailer,
// and `AwsChunkedContentEncodingInterceptor` encodes the body. The interceptor skips a request
// that already has an `x-amz-checksum-*` header.
#[derive(Debug)]
pub(crate) struct RequestChecksumInterceptor {
    // The header of the input member that `requestAlgorithmMember` specifies.
    algorithm_header: String,
    // Whether `@httpChecksum` sets `requestChecksumRequired`.
    required: bool,
}

impl Intercept for RequestChecksumInterceptor {
    fn name(&self) -> &'static str {
        "RequestChecksumInterceptor"
    }

    // Stores the checksum cache of the call. Each attempt of the call shares the cache.
    fn modify_before_serialization(
        &self,
        _context: &mut BeforeSerializationInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        cfg.interceptor_state()
            .store_put(RequestChecksumCache(ChecksumCache::new()));
        Ok(())
    }

    // Runs before the signer signs each attempt, so the signature covers the checksum header. A
    // retry starts from the request before the first attempt, so this method runs again on it.
    fn modify_before_signing(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let request = context.request_mut();
        let has_checksum = request
            .headers()
            .iter()
            .any(|(name, _)| name.starts_with("x-amz-checksum-"));
        // A call that sends no checksum trailer needs no aws-chunked encoding.
        if has_checksum {
            cfg.interceptor_state()
                .store_put(AwsChunkedBodyOptions::disable_chunked_encoding());
            return Ok(());
        }
        let algorithm = match request.headers().get(&self.algorithm_header) {
            Some(name) => ChecksumAlgorithm::from_str(name)?,
            None => {
                let calculation = cfg
                    .load::<RequestChecksumCalculation>()
                    .unwrap_or(&RequestChecksumCalculation::WhenSupported);
                if *calculation == RequestChecksumCalculation::WhenRequired && !self.required {
                    cfg.interceptor_state()
                        .store_put(AwsChunkedBodyOptions::disable_chunked_encoding());
                    return Ok(());
                }
                ChecksumAlgorithm::from_str(DEFAULT_ALGORITHM)?
            }
        };
        let request = context.request_mut();
        if !request.headers().contains_key(&self.algorithm_header) {
            request
                .headers_mut()
                .insert(self.algorithm_header.clone(), DEFAULT_ALGORITHM);
        }
        let mut checksum = algorithm.into_impl();
        if let Some(body) = request.body().bytes() {
            checksum.update(body);
            let cache = &cfg
                .load::<RequestChecksumCache>()
                .expect("set in `modify_before_serialization`")
                .0;
            for (name, value) in &get_or_cache_headers(checksum.headers(), cache) {
                request
                    .headers_mut()
                    .insert(name.as_str().to_owned(), value.to_str()?.to_owned());
            }
            return Ok(());
        }
        request
            .headers_mut()
            .insert("x-amz-trailer", checksum.header_name());
        // `AwsChunkedContentEncodingInterceptor` reads the trailer length from the
        // `AwsChunkedBodyOptions`, and counts the trailer in the encoded length.
        let trailer_len = HttpChecksum::size(checksum.as_ref());
        cfg.interceptor_state()
            .store_put(AwsChunkedBodyOptions::default().with_trailer_len(trailer_len));
        cfg.interceptor_state()
            .store_put(TrailerChecksum(algorithm));
        Ok(())
    }

    // Wraps a streaming body, so `ChecksumBody` calculates the checksum as the body streams.
    // `AwsChunkedContentEncodingInterceptor` runs after this interceptor and wraps the body again.
    fn modify_before_transmit(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let Some(&TrailerChecksum(algorithm)) = cfg.load::<TrailerChecksum>() else {
            return Ok(());
        };
        let cache = cfg
            .load::<RequestChecksumCache>()
            .expect("set in `modify_before_serialization`")
            .0
            .clone();
        let request = context.request_mut();
        let body = mem::replace(request.body_mut(), SdkBody::taken());
        *request.body_mut() = body.map(move |body| {
            let body = ChecksumBody::new(body, algorithm.into_impl()).with_cache(cache.clone());
            SdkBody::from_body_1_x(body)
        });
        Ok(())
    }
}

// Returns the checksum headers of the first attempt of the call. A retry sends the same checksum,
// so the service rejects a body that changed between attempts.
fn get_or_cache_headers(
    calculated_headers: HeaderMap,
    checksum_cache: &ChecksumCache,
) -> HeaderMap {
    if let Some(cached_headers) = checksum_cache.get() {
        if cached_headers != calculated_headers {
            tracing::warn!(cached = ?cached_headers, calculated = ?calculated_headers, "calculated checksum differs from cached checksum!");
        }
        cached_headers
    } else {
        checksum_cache.set(calculated_headers.clone());
        calculated_headers
    }
}

// The checksum headers of the first attempt of a call.
#[derive(Debug)]
struct RequestChecksumCache(ChecksumCache);

impl Storable for RequestChecksumCache {
    type Storer = StoreReplace<Self>;
}

// The algorithm of a checksum that the call sends as a trailer.
#[derive(Clone, Copy, Debug)]
struct TrailerChecksum(ChecksumAlgorithm);

impl Storable for TrailerChecksum {
    type Storer = StoreReplace<Self>;
}
