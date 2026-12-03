/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

pub(crate) type RequestBody = hyper::body::Incoming;

pub(crate) type ResponseBody = aws_smithy_http_server::body::BoxBody;
pub(crate) type HttpRequest = http::Request<RequestBody>;
pub(crate) type HttpResponse = http::Response<ResponseBody>;
pub(crate) type HttpRequestParts = http::request::Parts;
pub(crate) type HttpStatusCode = http::StatusCode;

pub(crate) fn empty_response_body() -> ResponseBody {
    aws_smithy_http_server::body::empty()
}
