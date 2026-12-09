/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// This module reads the messages of an output event stream into event documents and errors.

use super::document::{fill_missing, read_members, read_members_filtered, target_schema};
use super::error::{is_error, modeled_error};
use super::event_stream;
use crate::error::DynamicOperationError;
use aws_smithy_eventstream::error::Error;
use aws_smithy_eventstream::frame::{UnmarshallMessage, UnmarshalledMessage};
use aws_smithy_eventstream::smithy::{
    expect_bool, expect_byte, expect_byte_array, expect_int16, expect_int32, expect_int64,
    expect_string, expect_timestamp, parse_response_headers,
};
use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::client::result::CreateUnhandledError;
use aws_smithy_schema::protocol::SharedClientProtocol;
use aws_smithy_schema::{Schema, ShapeType};
use aws_smithy_types::document::DocumentObject;
use aws_smithy_types::event_stream::{Header, Message};
use aws_smithy_types::DocumentV2;
use std::sync::Arc;

// The protocols whose error bodies wrap the error structure, such as restXml's
// `<ErrorResponse><Error>...</Error></ErrorResponse>`.
const XML_ERROR_ENVELOPES: &[&str] = &[
    "aws.protocols#awsQuery",
    "aws.protocols#ec2Query",
    "aws.protocols#restXml",
];

// Reads each message of an operation's output event stream, by the event stream union of the
// output schema. An event becomes a document object with one key, the name of the union member.
#[derive(Debug)]
pub(crate) struct EventUnmarshaller {
    schemas: Arc<RuntimeSchemaSet>,
    operation: ShapeId,
    protocol: SharedClientProtocol,
}

impl EventUnmarshaller {
    pub(crate) fn new(
        schemas: Arc<RuntimeSchemaSet>,
        operation: ShapeId,
        protocol: SharedClientProtocol,
    ) -> Self {
        Self {
            schemas,
            operation,
            protocol,
        }
    }

    fn union_schema(&self) -> Result<&Schema<'_>, Error> {
        let output = self
            .schemas
            .operation(&self.operation)
            .expect("the client found the operation")
            .output();
        let member = event_stream(output).expect("the output has an event stream");
        target_schema(&self.schemas, member)
            .map_err(|error| Error::unmarshalling(error.to_string()))
    }

    // Reads the event of the union member `member`.
    fn read_event(
        &self,
        member: &Schema<'_>,
        message: &Message,
        content_type: Option<&str>,
    ) -> Result<DocumentV2, Error> {
        let event = target_schema(&self.schemas, member)
            .map_err(|error| Error::unmarshalling(error.to_string()))?;
        let payload_member = event
            .members()
            .iter()
            .copied()
            .find(|member| member.event_payload().is_some());
        let body_members = event
            .members()
            .iter()
            .any(|member| member.event_header().is_none() && member.event_payload().is_none());
        let mut members = match payload_member {
            Some(_) => DocumentObject::new(),
            None if body_members => self.read_event_body(event, message.payload())?,
            None => DocumentObject::new(),
        };
        if let Some(member) = payload_member {
            let name = member.member_name().expect("structure members have names");
            let value = self.read_payload(member, message.payload(), content_type)?;
            members.insert(name.to_owned(), value);
        }
        for header in message.headers() {
            // A header with no `@eventHeader` member, such as the protocol header `:event-type`,
            // sets no member.
            let name = header.name().as_str();
            if let Some(member) = event
                .member_schema(name)
                .filter(|member| member.event_header().is_some())
            {
                members.insert(name.to_owned(), header_value(member, header)?);
            }
        }
        fill_missing(&self.schemas, event, &mut members);
        Ok(DocumentV2::Object(members))
    }

    // Reads the body members of an event structure. The body skips a member that has
    // `@eventHeader`, because that member binds to a header only.
    fn read_event_body(
        &self,
        schema: &Schema<'_>,
        payload: &[u8],
    ) -> Result<DocumentObject, Error> {
        let codec = self
            .protocol
            .payload_codec()
            .ok_or_else(|| Error::unmarshalling("the protocol has no payload codec"))?;
        let mut deserializer = codec.create_deserializer(payload);
        read_members_filtered(&self.schemas, schema, &mut *deserializer, |member| {
            member.event_header().is_some()
        })
        .map_err(|error| Error::unmarshalling(error.to_string()))
    }

    // Reads the members of a structure or union from a payload, through the protocol's codec.
    fn read_body(&self, schema: &Schema<'_>, payload: &[u8]) -> Result<DocumentObject, Error> {
        let codec = self
            .protocol
            .payload_codec()
            .ok_or_else(|| Error::unmarshalling("the protocol has no payload codec"))?;
        let mut deserializer = codec.create_deserializer(payload);
        read_members(&self.schemas, schema, &mut *deserializer)
            .map_err(|error| Error::unmarshalling(error.to_string()))
    }

    // Reads the `@eventPayload` member `member`. A blob payload needs the content type
    // `application/octet-stream`, and a string payload needs `text/plain`.
    fn read_payload(
        &self,
        member: &Schema<'_>,
        payload: &[u8],
        content_type: Option<&str>,
    ) -> Result<DocumentV2, Error> {
        let expect = |expected: &str| match content_type.unwrap_or_default() {
            actual if actual == expected => Ok(()),
            actual => Err(Error::unmarshalling(format!(
                "expected :content-type to be '{expected}', but was '{actual}'"
            ))),
        };
        match member.shape_type() {
            ShapeType::Blob => {
                expect("application/octet-stream")?;
                Ok(DocumentV2::Blob(payload.to_vec()))
            }
            ShapeType::String => {
                expect("text/plain")?;
                let text = std::str::from_utf8(payload)
                    .map_err(|_| Error::unmarshalling("message payload is not valid UTF-8"))?;
                Ok(DocumentV2::String(text.to_owned()))
            }
            ShapeType::Structure | ShapeType::Union => {
                self.read_body(member, payload).map(DocumentV2::Object)
            }
            _ => Err(Error::unmarshalling(format!(
                "`{}` can't be an event payload",
                member.shape_id().as_str()
            ))),
        }
    }

    // Reads an exception message. A union member that targets an error structure gives a modeled
    // error. Any other exception gives an unhandled error.
    fn read_exception(
        &self,
        union: &Schema<'_>,
        exception_type: &str,
        message: &Message,
    ) -> Result<DynamicOperationError, Error> {
        let meta = match self
            .protocol
            .parse_event_stream_error_metadata(message.payload())
        {
            Ok(meta) => meta.build(),
            Err(error) => {
                return Ok(DynamicOperationError::create_unhandled_error(
                    error.into(),
                    None,
                ))
            }
        };
        let Some(member) = union
            .member_schema(exception_type)
            .filter(|member| is_error(&self.schemas, member))
        else {
            return Ok(DynamicOperationError::unhandled(meta));
        };
        let schema = target_schema(&self.schemas, member)
            .map_err(|error| Error::unmarshalling(error.to_string()))?;
        let codec = self
            .protocol
            .payload_codec()
            .ok_or_else(|| Error::unmarshalling("the protocol has no payload codec"))?;
        // An XML error envelope wraps the error structure, so the codec reads the inner element.
        let payload = if XML_ERROR_ENVELOPES.contains(&self.protocol.protocol_id().as_str()) {
            aws_smithy_xml::protocol::aws_rest_xml::find_error_element_slice(message.payload())
        } else {
            message.payload()
        };
        let mut deserializer = codec.create_deserializer(payload);
        modeled_error(&self.schemas, schema, &mut *deserializer, meta)
            .map_err(|error| Error::unmarshalling(error.to_string()))
    }
}

impl UnmarshallMessage for EventUnmarshaller {
    type Output = DocumentV2;
    type Error = DynamicOperationError;

    fn unmarshall(
        &self,
        message: &Message,
    ) -> Result<UnmarshalledMessage<DocumentV2, DynamicOperationError>, Error> {
        let headers = parse_response_headers(message)?;
        let union = self.union_schema()?;
        match headers.message_type.as_str() {
            "event" => {
                let name = headers.smithy_type.as_str();
                let Some(member) = union
                    .member_schema(name)
                    .filter(|member| !is_error(&self.schemas, member))
                else {
                    // An event that the model doesn't have is an empty object, the same as an
                    // unknown union member of an output. A newer service can send such an event.
                    // TODO(dynamic-client): Read the `initial-response` message of an RPC
                    // protocol into the output members. Until then, the message is an unknown
                    // event.
                    return Ok(UnmarshalledMessage::Event(DocumentV2::Object(
                        DocumentObject::new(),
                    )));
                };
                let event = self.read_event(member, message, headers.content_type())?;
                let mut object = DocumentObject::new();
                object.insert(name.to_owned(), event);
                Ok(UnmarshalledMessage::Event(DocumentV2::Object(object)))
            }
            "exception" => {
                let error = self.read_exception(union, headers.smithy_type.as_str(), message)?;
                Ok(UnmarshalledMessage::Error(error))
            }
            other => Err(Error::unmarshalling(format!(
                "unrecognized :message-type: {other}"
            ))),
        }
    }
}

// Returns the value of the `@eventHeader` member `member`.
fn header_value(member: &Schema<'_>, header: &Header) -> Result<DocumentV2, Error> {
    let value = match member.shape_type() {
        ShapeType::Boolean => DocumentV2::Bool(expect_bool(header)?),
        ShapeType::Byte => DocumentV2::from(i64::from(expect_byte(header)?)),
        ShapeType::Short => DocumentV2::from(i64::from(expect_int16(header)?)),
        ShapeType::Integer => DocumentV2::from(i64::from(expect_int32(header)?)),
        ShapeType::Long => DocumentV2::from(expect_int64(header)?),
        ShapeType::Blob => DocumentV2::Blob(expect_byte_array(header)?.into_inner()),
        ShapeType::String => DocumentV2::String(expect_string(header)?),
        ShapeType::Timestamp => DocumentV2::Timestamp(expect_timestamp(header)?),
        _ => {
            return Err(Error::unmarshalling(format!(
                "`{}` can't be an event header",
                member.shape_id().as_str()
            )))
        }
    };
    Ok(value)
}
