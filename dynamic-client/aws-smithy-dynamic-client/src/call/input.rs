/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::call::EventSender;
use crate::serde::SerializableDocument;
use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
use aws_smithy_lang::ShapeId;
use aws_smithy_schema::serde::{SerdeError, SerializableStruct, ShapeSerializer};
use aws_smithy_schema::Schema;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::DocumentV2;
use std::fmt;
use std::sync::Arc;

/// The input of one call, as interceptors see the input.
///
/// The input is created when the call is sent, after the input members are checked against the
/// operation's input schema. So an interceptor sees an input that matches the input schema. The
/// input schema is read with [`SerializableStruct::schema`].
pub struct DynamicInput {
    members: DocumentV2,
    payload: Option<ByteStream>,
    events: Option<EventSender>,
    schemas: Arc<RuntimeSchemaSet>,
    operation: ShapeId,
}

impl DynamicInput {
    pub(crate) fn new(
        members: DocumentV2,
        payload: Option<ByteStream>,
        events: Option<EventSender>,
        schemas: Arc<RuntimeSchemaSet>,
        operation: ShapeId,
    ) -> Self {
        Self {
            members,
            payload,
            events,
            schemas,
            operation,
        }
    }

    /// Returns the input members, as a document object keyed by the Smithy member names of the
    /// input.
    pub fn members(&self) -> &DocumentV2 {
        &self.members
    }

    // Returns the input members, for an interceptor of this crate to change.
    pub(crate) fn members_mut(&mut self) -> &mut DocumentV2 {
        &mut self.members
    }

    /// Returns the input members, consuming the input.
    pub fn into_members(self) -> DocumentV2 {
        self.members
    }

    // Returns whether the call set a payload.
    pub(crate) fn has_payload(&self) -> bool {
        self.payload.is_some()
    }

    // Takes the payload, for the serializer to send as the request body.
    pub(crate) fn take_payload(&mut self) -> Option<ByteStream> {
        self.payload.take()
    }

    // Returns whether the call set an input event stream.
    pub(crate) fn has_events(&self) -> bool {
        self.events.is_some()
    }

    // Takes the input event stream, for the serializer to frame and sign.
    pub(crate) fn take_events(&mut self) -> Option<EventSender> {
        self.events.take()
    }

    // Returns the schemas of the model, for the serializer's event marshaller.
    pub(crate) fn schemas(&self) -> Arc<RuntimeSchemaSet> {
        self.schemas.clone()
    }

    // Returns the operation, for the serializer's event marshaller.
    pub(crate) fn operation(&self) -> ShapeId {
        self.operation.clone()
    }

    // Returns the output schema of the operation, for the serializer to read.
    pub(crate) fn output_schema(&self) -> &Schema<'_> {
        self.schemas
            .operation(&self.operation)
            .expect("the client found the operation")
            .output()
    }
}

impl SerializableStruct for DynamicInput {
    fn schema(&self) -> &Schema<'_> {
        self.schemas
            .operation(&self.operation)
            .expect("the client found the operation")
            .input()
    }

    fn serialize_members(&self, serializer: &mut dyn ShapeSerializer) -> Result<(), SerdeError> {
        SerializableDocument::new(&self.members, self.schema(), &self.schemas)?
            .serialize_members(serializer)
    }
}

// The debug output has no input values, because a value can be `@sensitive`.
// TODO(dynamic-client): Print the input values and redact the `@sensitive` ones, as a generated
// input does, by walking the input schema.
impl fmt::Debug for DynamicInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicInput").finish_non_exhaustive()
    }
}
