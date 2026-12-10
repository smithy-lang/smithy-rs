/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// This module reads and writes the messages of an event stream.

use super::check_input;
use super::document::{
    fill_missing, read_members, read_members_filtered, target_schema, timestamp,
};
use super::error::{is_error, modeled_error};
use super::event_stream;
use super::SerializableDocument;
use crate::error::DynamicOperationError;
use aws_smithy_eventstream::error::Error;
use aws_smithy_eventstream::frame::{MarshallMessage, UnmarshallMessage, UnmarshalledMessage};
use aws_smithy_eventstream::smithy::{
    expect_bool, expect_byte, expect_byte_array, expect_int16, expect_int32, expect_int64,
    expect_string, expect_timestamp, parse_response_headers,
};
use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::client::result::CreateUnhandledError;
use aws_smithy_schema::protocol::SharedClientProtocol;
use aws_smithy_schema::serde::SerializableStruct;
use aws_smithy_schema::{Schema, ShapeType};
use aws_smithy_types::document::DocumentObject;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use aws_smithy_types::{DocumentV2, Number};
use std::sync::Arc;

// Builds an event stream message from an event document and the operation's input event
// stream union.
#[derive(Debug)]
pub(crate) struct EventMarshaller {
    schemas: Arc<RuntimeSchemaSet>,
    operation: ShapeId,
    protocol: SharedClientProtocol,
}

impl EventMarshaller {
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
        let input = self
            .schemas
            .operation(&self.operation)
            .expect("the client found the operation")
            .input();
        let member = event_stream(input).expect("the input has an event stream");
        target_schema(&self.schemas, member).map_err(|error| Error::marshalling(error.to_string()))
    }

    // Serializes a structure payload through the protocol's codec.
    fn serialize_payload(&self, schema: &Schema<'_>, value: &DocumentV2) -> Result<Vec<u8>, Error> {
        let codec = self
            .protocol
            .payload_codec()
            .ok_or_else(|| Error::marshalling("the protocol has no payload codec"))?;
        let document = SerializableDocument::new(value, schema, &self.schemas)
            .map_err(|error| Error::marshalling(error.to_string()))?;
        let mut serializer = codec.create_serializer();
        serializer
            .write_struct(document.schema(), &document)
            .map_err(|error| Error::marshalling(error.to_string()))?;
        Ok(serializer.finish_boxed())
    }

    // Builds the `initial-request` message of an RPC operation. The message carries the
    // non-streaming input members.
    pub(crate) fn initial_request(&self, input: &DocumentV2) -> Result<Message, Error> {
        let input_schema = self
            .schemas
            .operation(&self.operation)
            .expect("the client found the operation")
            .input();
        let payload = self.serialize_payload(input_schema, input)?;
        let mut headers = vec![
            string_header(":message-type", "event"),
            string_header(":event-type", "initial-request"),
        ];
        if let Some(media_type) = self.protocol.event_stream_media_type() {
            headers.push(string_header(":content-type", media_type));
        }
        Ok(Message::new_from_parts(headers, payload))
    }

    fn payload(
        &self,
        headers: &mut Vec<Header>,
        event_schema: &Schema<'_>,
        event: &DocumentObject,
    ) -> Result<Vec<u8>, Error> {
        let payload_member = event_schema
            .members()
            .iter()
            .copied()
            .find(|member| member.event_payload().is_some());
        if let Some(member) = payload_member {
            let name = member.member_name().expect("structure members have names");
            let value = event
                .get(name)
                .filter(|value| !matches!(value, DocumentV2::Null));
            let media_type = match member.shape_type() {
                ShapeType::Blob => Some("application/octet-stream"),
                ShapeType::String => Some("text/plain"),
                ShapeType::Structure | ShapeType::Union => self.protocol.event_stream_media_type(),
                _ => {
                    return Err(Error::marshalling(format!(
                        "`{}` can't be an event payload",
                        member.shape_id().as_str()
                    )))
                }
            };
            if let Some(media_type) = media_type {
                headers.push(string_header(":content-type", media_type));
            }
            return match (member.shape_type(), value) {
                (ShapeType::Blob, Some(DocumentV2::Blob(bytes))) => Ok(bytes.clone()),
                (ShapeType::String, Some(DocumentV2::String(text))) => {
                    Ok(text.clone().into_bytes())
                }
                (ShapeType::Structure | ShapeType::Union, Some(value)) => {
                    self.serialize_payload(member, value)
                }
                (_, None) => Ok(Vec::new()),
                _ => Err(Error::marshalling(format!(
                    "`{}` has a value of the wrong type",
                    member.shape_id().as_str()
                ))),
            };
        }
        // An event whose members are all headers has no payload. An event with no members at
        // all still writes its empty structure through the protocol.
        let header_members = event_schema
            .members()
            .iter()
            .any(|member| member.event_header().is_some());
        let body_members = event_schema
            .members()
            .iter()
            .any(|member| member.event_header().is_none() && member.event_payload().is_none());
        if header_members && !body_members {
            return Ok(Vec::new());
        }
        let mut body = DocumentObject::new();
        for (name, value) in event {
            let is_body_member = event_schema.member_schema(name).is_some_and(|member| {
                member.event_header().is_none() && member.event_payload().is_none()
            });
            if is_body_member {
                body.insert(name.clone(), value.clone());
            }
        }
        if let Some(media_type) = self.protocol.event_stream_media_type() {
            headers.push(string_header(":content-type", media_type));
        }
        self.serialize_payload(event_schema, &DocumentV2::Object(body))
    }
}

impl MarshallMessage for EventMarshaller {
    type Input = DocumentV2;

    fn marshall(&self, input: Self::Input) -> Result<Message, Error> {
        let union = self.union_schema()?;
        let DocumentV2::Object(event) = &input else {
            return Err(Error::marshalling("an event is not an object"));
        };
        if event.len() != 1 {
            return Err(Error::marshalling(
                "an event must have exactly one union member",
            ));
        }
        let (name, value) = event.iter().next().expect("the event has one member");
        let member = union
            .member_schema(name)
            .filter(|member| !is_error(&self.schemas, member))
            .ok_or_else(|| {
                Error::marshalling(format!("the event stream has no member named `{name}`"))
            })?;
        let event_schema = target_schema(&self.schemas, member)
            .map_err(|error| Error::marshalling(error.to_string()))?;
        let DocumentV2::Object(event_members) = value else {
            return Err(Error::marshalling(format!(
                "event `{name}` is not an object"
            )));
        };
        let event_document = DocumentV2::Object(event_members.clone());
        // Check the event against its structure before reading header and payload members.
        check_input(&self.schemas, event_schema, &event_document)
            .map_err(|error| Error::marshalling(error.to_string()))?;
        let mut headers = vec![
            string_header(":message-type", "event"),
            string_header(":event-type", name),
        ];
        for member in event_schema.members() {
            if member.event_header().is_none() {
                continue;
            }
            let name = member.member_name().expect("structure members have names");
            if let Some(value) = event_members
                .get(name)
                .filter(|value| !matches!(value, DocumentV2::Null))
            {
                headers.push(Header::new(
                    name.to_owned(),
                    header_value_from_document(member, value)?,
                ));
            }
        }
        let payload = self.payload(&mut headers, event_schema, event_members)?;
        Ok(Message::new_from_parts(headers, payload))
    }
}

fn string_header(name: &'static str, value: &str) -> Header {
    Header::new(name, HeaderValue::String(value.to_owned().into()))
}

fn header_value_from_document(
    member: &Schema<'_>,
    value: &DocumentV2,
) -> Result<HeaderValue, Error> {
    let error = || {
        Error::marshalling(format!(
            "`{}` has a value of the wrong type",
            member.shape_id().as_str()
        ))
    };
    match member.shape_type() {
        ShapeType::Boolean => match value {
            DocumentV2::Bool(value) => Ok(HeaderValue::Bool(*value)),
            _ => Err(error()),
        },
        ShapeType::Byte => header_number(member, value).map(HeaderValue::Byte),
        ShapeType::Short => header_number(member, value).map(HeaderValue::Int16),
        ShapeType::Integer => header_number(member, value).map(HeaderValue::Int32),
        ShapeType::Long => header_number(member, value).map(HeaderValue::Int64),
        ShapeType::Blob => match value {
            DocumentV2::Blob(bytes) => Ok(HeaderValue::ByteArray(bytes.clone().into())),
            _ => Err(error()),
        },
        ShapeType::String => match value {
            DocumentV2::String(text) => Ok(HeaderValue::String(text.clone().into())),
            _ => Err(error()),
        },
        ShapeType::Timestamp => timestamp(value)
            .map(HeaderValue::Timestamp)
            .ok_or_else(error),
        _ => Err(Error::marshalling(format!(
            "`{}` can't be an event header",
            member.shape_id().as_str()
        ))),
    }
}

fn header_number<T: TryFrom<Number>>(member: &Schema<'_>, value: &DocumentV2) -> Result<T, Error> {
    match value {
        DocumentV2::Number(number) => T::try_from(*number).map_err(|_| {
            Error::marshalling(format!(
                "`{number:?}` does not fit `{}`",
                member.shape_id().as_str()
            ))
        }),
        _ => Err(Error::marshalling(format!(
            "`{}` has a value of the wrong type",
            member.shape_id().as_str()
        ))),
    }
}

// The protocols whose error bodies wrap the error structure, such as restXml's
// `<ErrorResponse><Error>...</Error></ErrorResponse>`.
const XML_ERROR_ENVELOPES: &[&str] = &[
    "aws.protocols#awsQuery",
    "aws.protocols#ec2Query",
    "aws.protocols#restXml",
];

// Reads each message of an operation's output event stream, by the event stream union of the
// output schema. An event becomes a document object with one key, the name of the union member.
#[derive(Clone, Debug)]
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

    // Reads the output members of an `initial-response` message of an RPC protocol.
    pub(crate) fn read_initial_response(&self, message: &Message) -> Result<DocumentObject, Error> {
        let output = self
            .schemas
            .operation(&self.operation)
            .expect("the client found the operation")
            .output();
        // An output with only the event stream member has no initial-response members. The
        // service can still send the frame, and an unexpected initial message must not fail.
        if !output.members().iter().any(|member| !member.streaming()) {
            return Ok(DocumentObject::new());
        }
        let codec = self
            .protocol
            .payload_codec()
            .ok_or_else(|| Error::unmarshalling("the protocol has no payload codec"))?;
        let mut deserializer = codec.create_deserializer(message.payload());
        // The event stream member has no value in an initial-response.
        read_members_filtered(&self.schemas, output, &mut *deserializer, |member| {
            member.streaming()
        })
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
