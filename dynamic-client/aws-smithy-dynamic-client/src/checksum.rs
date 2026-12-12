/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Request and response checksums for operations with `@aws.protocols#httpChecksum`.

use aws_smithy_lang::ShapeId;

mod request;
mod response;

pub(crate) use request::request_checksum_interceptor;
pub(crate) use response::response_checksum_interceptor;

const HTTP_CHECKSUM: ShapeId = ShapeId::from_static("aws.protocols#httpChecksum");
