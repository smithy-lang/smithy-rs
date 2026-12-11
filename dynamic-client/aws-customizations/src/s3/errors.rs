/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use aws_smithy_dynamic_client_api::customization::{InterpretResponse, ResponseContext};
use aws_smithy_types::error::metadata::Builder as ErrorMetadataBuilder;
use aws_smithy_xml::decode::Document;

// The error metadata key of the `x-amz-id-2` header.
const EXTENDED_REQUEST_ID: &str = "s3_extended_request_id";

// The S3 error rules. A status 200 response with an `<Error>` body is an error, such as for
// `CopyObject`. A 404 with an empty body has the code `NotFound`, because a `HEAD` response has
// no body to carry a code. The metadata of each error holds the `x-amz-id-2` header
// as `s3_extended_request_id`.
#[derive(Debug)]
pub(super) struct S3ErrorRules;

impl InterpretResponse for S3ErrorRules {
    fn is_error(&self, context: &ResponseContext<'_>) -> bool {
        let body = context.response().body().bytes().unwrap_or_default();
        let Ok(mut doc) = Document::try_from(body) else {
            return false;
        };
        doc.root_element()
            .is_ok_and(|root| root.start_el().matches("Error"))
    }

    fn error_metadata(
        &self,
        context: &ResponseContext<'_>,
        mut metadata: ErrorMetadataBuilder,
    ) -> ErrorMetadataBuilder {
        let response = context.response();
        let empty = response.body().bytes().unwrap_or_default().is_empty();
        if empty && response.status().as_u16() == 404 {
            metadata = metadata.code("NotFound");
        }
        match response.headers().get("x-amz-id-2") {
            Some(id) => metadata.custom(EXTENDED_REQUEST_ID, id),
            None => metadata,
        }
    }
}
