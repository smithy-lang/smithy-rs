/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// This module holds the request serializer and the response deserializer of a call.

mod document;
mod error;

use crate::call::{DynamicInput, DynamicOutput};
use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::{Error, Input, Output};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse, OrchestratorError};
use aws_smithy_runtime_api::client::ser_de::{DeserializeResponse, SerializeRequest};
use aws_smithy_schema::protocol::SharedClientProtocol;
use aws_smithy_schema::serde::SerializableStruct;
use aws_smithy_schema::{Schema, ShapeType};
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::config_bag::ConfigBag;
use aws_smithy_types::DocumentV2;
use document::read_struct;
pub(crate) use document::{check_input, SerializableDocument};
use error::read_error;
use std::sync::Arc;

// Returns the `@streaming` blob member of an operation's input or output schema.
pub(crate) fn streaming_blob<'a>(schema: &'a Schema<'_>) -> Option<&'a Schema<'a>> {
    schema
        .members()
        .iter()
        .copied()
        .find(|member| member.streaming() && member.shape_type() == ShapeType::Blob)
}

// The serializer writes the input through the protocol, by the input's schema.
#[derive(Debug)]
pub(crate) struct DocumentSerializer;

impl SerializeRequest for DocumentSerializer {
    fn serialize_input(&self, input: Input, cfg: &mut ConfigBag) -> Result<HttpRequest, BoxError> {
        let mut input = input
            .downcast::<DynamicInput>()
            .expect("the input of a call is a `DynamicInput`");
        let payload = input.take_payload();
        let protocol = cfg
            .load::<SharedClientProtocol>()
            .expect("build() stores the protocol");
        // A protocol takes the request path from the model or the config, so the path is empty.
        let mut request = protocol.serialize_request(&input, input.schema(), "", cfg)?;
        // The payload replaces the body that the protocol wrote. A header-bound member already set
        // its header, so the defaults below skip that header.
        if let Some(member) = streaming_blob(input.schema()) {
            *request.body_mut() = payload.unwrap_or_default().into_inner();
            let length = request.body().content_length();
            let headers = request.headers_mut();
            if !headers.contains_key("Content-Type") {
                let content_type = member
                    .media_type()
                    .map_or("application/octet-stream", |media_type| media_type.value());
                headers.insert("Content-Type", content_type.to_owned());
            }
            if let Some(length) = length {
                if !headers.contains_key("Content-Length") {
                    headers.insert("Content-Length", length.to_string());
                }
            }
        }
        Ok(request)
    }
}

// The deserializer reads the response through the protocol, by the operation's output schema.
#[derive(Debug)]
pub(crate) struct DocumentDeserializer {
    schemas: Arc<RuntimeSchemaSet>,
    operation: ShapeId,
}

impl DocumentDeserializer {
    pub(crate) fn new(schemas: Arc<RuntimeSchemaSet>, operation: ShapeId) -> Self {
        Self { schemas, operation }
    }

    fn output_schema(&self) -> &Schema<'_> {
        self.schemas
            .operation(&self.operation)
            .expect("the client found the operation")
            .output()
    }

    // Reads the output members. The protocol skips a `@streaming` member.
    fn read_members(
        &self,
        response: &HttpResponse,
        cfg: &ConfigBag,
    ) -> Result<DocumentV2, OrchestratorError<Error>> {
        let protocol = cfg
            .load::<SharedClientProtocol>()
            .expect("build() stores the protocol");
        let schema = self.output_schema();
        let mut deserializer = protocol
            .deserialize_response(response, schema, cfg)
            .map_err(OrchestratorError::other)?;
        read_struct(&self.schemas, schema, &mut *deserializer).map_err(OrchestratorError::other)
    }
}

impl DeserializeResponse for DocumentDeserializer {
    // Reads a successful response of an operation with a `@streaming` blob output member. The
    // protocol reads the members from the headers and the status code. The body moves into the
    // payload unread. For any other response, this method returns `None`, so the orchestrator
    // reads the body and calls `deserialize_nonstreaming_with_config`.
    fn deserialize_streaming_with_config(
        &self,
        response: &mut HttpResponse,
        cfg: &ConfigBag,
    ) -> Option<Result<Output, OrchestratorError<Error>>> {
        streaming_blob(self.output_schema())?;
        if !response.status().is_success() {
            return None;
        }
        let output = self.read_members(response, cfg).map(|members| {
            let payload = ByteStream::new(response.take_body());
            Output::erase(DynamicOutput::new(members, Some(payload)))
        });
        Some(output)
    }

    fn deserialize_nonstreaming_with_config(
        &self,
        response: &HttpResponse,
        cfg: &ConfigBag,
    ) -> Result<Output, OrchestratorError<Error>> {
        // TODO(dynamic-client): Also read a response with the status code of the operation's
        // `@http` trait as a success, as generated clients do.
        if !response.status().is_success() {
            let protocol = cfg
                .load::<SharedClientProtocol>()
                .expect("build() stores the protocol");
            let error = read_error(&self.schemas, &self.operation, protocol, response, cfg)?;
            return Err(OrchestratorError::operation(Error::erase(error)));
        }
        let members = self.read_members(response, cfg)?;
        Ok(Output::erase(DynamicOutput::new(members, None)))
    }
}
