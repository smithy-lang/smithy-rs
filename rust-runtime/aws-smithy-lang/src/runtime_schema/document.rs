/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Conversion of [`Node`] values to [`DocumentV2`]s, directed by the shape they are values of.
//!
//! This module uses only the public API of the rest of the crate, so that it can move with
//! `runtime_schema` to a crate of its own.

use crate::diagnostic::SourceLocation;
use crate::node::{Node, NodeValue, Number};
use crate::shape::{ShapeRef, ShapeType};
use crate::shape_id::ShapeId;
use crate::traits;
use aws_smithy_types::date_time::Format;
use aws_smithy_types::document::DocumentObject;
use aws_smithy_types::{BigDecimal, BigInteger, DateTime, DocumentV2};
use std::fmt;

/// Converts `node`, a value of `target`, to a [`DocumentV2`], such as a member's `@default`
/// value.
///
/// The target decides what the value becomes. A blob is a base64-encoded string, and becomes
/// a [`DocumentV2::Blob`]. A timestamp becomes a [`DocumentV2::Timestamp`]; its value follows
/// the `@timestampFormat` of the member, or else of its target. With `date-time` or
/// `http-date` it is a string in that format, and with `epoch-seconds` a number of seconds.
/// Without a format, either a number of seconds or a `date-time` string is accepted.
/// A bigInteger or bigDecimal becomes a [`DocumentV2::BigInteger`] or
/// [`DocumentV2::BigDecimal`]. Other values keep their natural form: numbers become
/// [`DocumentV2::Number`]s, and lists, maps, structures, and unions are converted member
/// by member. A document's value is converted as written, so strings in it stay strings.
/// `null` becomes [`DocumentV2::Null`] for every target.
///
/// Pass a member to convert a value of that member, so that the member's own
/// `@timestampFormat` applies:
///
/// ```
/// use aws_smithy_lang::runtime_schema::to_document_v2;
/// use aws_smithy_lang::{traits, Model, ShapeId};
/// use aws_smithy_types::{DateTime, DocumentV2};
///
/// let model = Model::from_idl_str("m.smithy", r#"
/// $version: "2"
/// namespace ex
///
/// structure Settings {
///     key: Blob = "AQI="
///
///     @timestampFormat("http-date")
///     since: Timestamp = "Thu, 01 Jan 1970 00:00:01 GMT"
/// }
/// "#)?;
///
/// let settings = model
///     .expect_shape(&ShapeId::from_static("ex#Settings"))?
///     .expect_shape()?;
/// let default = |name| {
///     let member = settings.member(name).unwrap();
///     to_document_v2(member.get_trait(&traits::DEFAULT).unwrap(), member)
/// };
/// assert_eq!(default("key")?, DocumentV2::Blob(vec![1, 2]));
/// assert_eq!(default("since")?, DocumentV2::Timestamp(DateTime::from_secs(1)));
/// # Ok::<_, Box<dyn std::error::Error>>(())
/// ```
///
/// Returns an error if the value does not have the form its target requires: the wrong kind
/// of value, an integer out of its target's range, invalid base64, a timestamp that can't be
/// parsed, a structure member that doesn't exist, or a union value without exactly one
/// member. The error has the location of the innermost value that could not be converted.
/// Values are otherwise not validated: enum values, lengths, ranges, and patterns are not
/// checked, and neither are a structure's required members.
///
/// Integers that do not fit in 64 bits were read as the nearest `f64` when the model was
/// loaded. A bigInteger or bigDecimal value has that precision.
pub fn to_document_v2<'a>(
    node: &Node,
    target: impl Into<ShapeRef<'a>>,
) -> Result<DocumentV2, NodeToDocumentError> {
    convert(node, target.into())
}
/// An error converting a [`Node`] to a [`DocumentV2`] with [`to_document_v2`].
#[derive(Clone)]
pub struct NodeToDocumentError {
    /// Boxed so that a `Result` carrying the error stays the size of a `DocumentV2`.
    inner: Box<ErrorData>,
}

/// The contents of a [`NodeToDocumentError`].
#[derive(Clone)]
struct ErrorData {
    /// The innermost shape or member the value was converted for.
    target: ShapeId,
    /// The value's location, or the `@timestampFormat` trait's for an invalid format.
    location: SourceLocation,
    /// Why the value could not be converted.
    reason: Reason,
}

/// Why a value could not be converted.
#[derive(Clone)]
enum Reason {
    /// The value is the wrong kind; the field describes the expected value.
    Expected(&'static str),
    /// An integer outside the range of the named integer type.
    OutOfRange(&'static str),
    /// A blob value that is not a base64-encoded string.
    InvalidBase64,
    /// A timestamp string that does not parse, with the parser's message.
    InvalidTimestamp(String),
    /// A `@timestampFormat` trait that is not one of the three formats.
    InvalidTimestampFormat,
    /// A number that is not a valid big number, with the parser's message.
    InvalidBigNumber(String),
    /// A structure or union value with a member that the shape doesn't have.
    UnknownMember(String),
    /// A union value that sets this many members instead of one.
    UnionMembers(usize),
    /// A shape type that has no values, such as a service.
    UnsupportedTarget(ShapeType),
}

impl NodeToDocumentError {
    /// An error converting `node` for `target`, located at `node`.
    fn new(target: &ShapeId, node: &Node, reason: Reason) -> Self {
        Self {
            inner: Box::new(ErrorData {
                target: target.clone(),
                location: node.source_location().clone(),
                reason,
            }),
        }
    }

    /// The shape or member that the value could not be converted for. For a nested value, this
    /// is the innermost member, such as a list's `member`.
    pub fn target(&self) -> &ShapeId {
        &self.inner.target
    }

    /// The location of the value that could not be converted.
    pub fn source_location(&self) -> &SourceLocation {
        &self.inner.location
    }
}

impl fmt::Display for NodeToDocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let target = &self.inner.target;
        let location = &self.inner.location;
        match &self.inner.reason {
            Reason::Expected(expected) => located(
                f,
                location,
                format_args!("a value of `{target}` must be {expected}"),
            ),
            Reason::OutOfRange(shape_type) => located(
                f,
                location,
                format_args!("a value of `{target}` must be in the range of a {shape_type}"),
            ),
            Reason::InvalidBase64 => located(
                f,
                location,
                format_args!("a value of `{target}` must be a base64-encoded string"),
            ),
            Reason::InvalidTimestamp(err) => located(
                f,
                location,
                format_args!("invalid timestamp for `{target}`: {err}"),
            ),
            Reason::InvalidTimestampFormat => located(
                f,
                location,
                format_args!("`{target}` has an invalid `@timestampFormat` trait"),
            ),
            Reason::InvalidBigNumber(err) => located(
                f,
                location,
                format_args!("invalid number for `{target}`: {err}"),
            ),
            Reason::UnknownMember(name) => located(
                f,
                location,
                format_args!("`{target}` has no member named `{name}`"),
            ),
            Reason::UnionMembers(count) => located(
                f,
                location,
                format_args!(
                    "a value of union `{target}` must set exactly one member, not {count}"
                ),
            ),
            Reason::UnsupportedTarget(shape_type) => located(
                f,
                location,
                format_args!("`{target}` is a {shape_type} shape, which has no values"),
            ),
        }
    }
}

/// Writes `message` after the location's position and before its JSON Pointer, as the crate's
/// other errors do.
fn located(
    f: &mut fmt::Formatter<'_>,
    location: &SourceLocation,
    message: fmt::Arguments<'_>,
) -> fmt::Result {
    if !location.is_none() {
        f.write_str(location.source())?;
        if let (Some(line), Some(column)) = (location.line(), location.column()) {
            write!(f, ":{line}:{column}")?;
        }
        f.write_str(": ")?;
    }
    f.write_fmt(message)?;
    match location.pointer() {
        Some(pointer) if !pointer.is_empty() => write!(f, " (at {pointer})"),
        _ => Ok(()),
    }
}

impl fmt::Debug for NodeToDocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeToDocumentError")
            .field("target", &self.inner.target)
            .field("message", &self.to_string())
            .finish()
    }
}

impl std::error::Error for NodeToDocumentError {}

/// Converts `node` for `target`, recursing into aggregate values.
fn convert(node: &Node, target: ShapeRef<'_>) -> Result<DocumentV2, NodeToDocumentError> {
    let (id, shape, member) = match target {
        ShapeRef::Shape(shape) => (shape.id(), shape, None),
        ShapeRef::Member(member) => (member.id(), member.target_shape(), Some(member)),
    };
    let fail = |reason| Err(NodeToDocumentError::new(id, node, reason));
    if node.is_null() {
        return Ok(DocumentV2::Null);
    }
    let shape_type = shape.shape_type();
    Ok(match (shape_type, node.value()) {
        (ShapeType::Boolean, NodeValue::Bool(value)) => DocumentV2::Bool(*value),
        (ShapeType::Boolean, _) => return fail(Reason::Expected("a boolean")),
        (ShapeType::String | ShapeType::Enum, NodeValue::String(value)) => {
            DocumentV2::String(value.clone())
        }
        (ShapeType::String | ShapeType::Enum, _) => return fail(Reason::Expected("a string")),
        (
            ShapeType::Byte
            | ShapeType::Short
            | ShapeType::Integer
            | ShapeType::IntEnum
            | ShapeType::Long,
            NodeValue::Number(number),
        ) => {
            let Some(value) = number.as_i64() else {
                return fail(if number.is_integer() {
                    Reason::OutOfRange(type_name(shape_type))
                } else {
                    Reason::Expected("an integer")
                });
            };
            let (min, max) = match shape_type {
                ShapeType::Byte => (i8::MIN.into(), i8::MAX.into()),
                ShapeType::Short => (i16::MIN.into(), i16::MAX.into()),
                ShapeType::Integer | ShapeType::IntEnum => (i32::MIN.into(), i32::MAX.into()),
                _ => (i64::MIN, i64::MAX),
            };
            if !(min..=max).contains(&value) {
                return fail(Reason::OutOfRange(type_name(shape_type)));
            }
            DocumentV2::Number(integer(value))
        }
        (
            ShapeType::Byte
            | ShapeType::Short
            | ShapeType::Integer
            | ShapeType::IntEnum
            | ShapeType::Long,
            _,
        ) => return fail(Reason::Expected("an integer")),
        (ShapeType::Float | ShapeType::Double, NodeValue::Number(number)) => {
            DocumentV2::Number(aws_smithy_types::Number::Float(number.as_f64()))
        }
        (ShapeType::Float | ShapeType::Double, NodeValue::String(value)) => {
            let value = match value.as_str() {
                "NaN" => f64::NAN,
                "Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                _ => {
                    return fail(Reason::Expected(
                        "a number, `NaN`, `Infinity`, or `-Infinity`",
                    ))
                }
            };
            DocumentV2::Number(aws_smithy_types::Number::Float(value))
        }
        (ShapeType::Float | ShapeType::Double, _) => {
            return fail(Reason::Expected(
                "a number, `NaN`, `Infinity`, or `-Infinity`",
            ))
        }
        (ShapeType::BigInteger, NodeValue::Number(number)) => {
            let text = if number.is_integer() {
                number.to_string()
            } else if number.as_f64().fract() == 0.0 {
                // An integer too large for 64 bits, read as an `f64`.
                format!("{:.0}", number.as_f64())
            } else {
                return fail(Reason::Expected("an integer"));
            };
            match text.parse::<BigInteger>() {
                Ok(value) => DocumentV2::BigInteger(value),
                Err(err) => return fail(Reason::InvalidBigNumber(err.to_string())),
            }
        }
        (ShapeType::BigInteger, _) => return fail(Reason::Expected("an integer")),
        (ShapeType::BigDecimal, NodeValue::Number(number)) => {
            match number.to_string().parse::<BigDecimal>() {
                Ok(value) => DocumentV2::BigDecimal(value),
                Err(err) => return fail(Reason::InvalidBigNumber(err.to_string())),
            }
        }
        (ShapeType::BigDecimal, _) => return fail(Reason::Expected("a number")),
        (ShapeType::Blob, NodeValue::String(value)) => {
            match base64_simd::STANDARD.decode_to_vec(value) {
                Ok(bytes) => DocumentV2::Blob(bytes),
                Err(_) => return fail(Reason::InvalidBase64),
            }
        }
        (ShapeType::Blob, _) => return fail(Reason::InvalidBase64),
        (ShapeType::Timestamp, value) => {
            let format = member
                .and_then(|member| member.get_trait(&traits::TIMESTAMP_FORMAT))
                .or_else(|| shape.get_trait(&traits::TIMESTAMP_FORMAT));
            let format = match format {
                None => None,
                Some(format) => match format.as_str() {
                    Some("date-time") => Some(Format::DateTime),
                    Some("http-date") => Some(Format::HttpDate),
                    Some("epoch-seconds") => Some(Format::EpochSeconds),
                    _ => {
                        return Err(NodeToDocumentError::new(
                            id,
                            format,
                            Reason::InvalidTimestampFormat,
                        ))
                    }
                },
            };
            let value = timestamp(value, format)
                .map_err(|reason| NodeToDocumentError::new(id, node, reason))?;
            DocumentV2::Timestamp(value)
        }
        (ShapeType::Document, _) => natural(node),
        (ShapeType::List, NodeValue::Array(items)) => {
            let member = shape.member("member").expect("lists have a member");
            let items = items.iter().map(|item| convert(item, member.into()));
            DocumentV2::Array(items.collect::<Result<_, _>>()?)
        }
        (ShapeType::List, _) => return fail(Reason::Expected("an array")),
        (ShapeType::Map, NodeValue::Object(entries)) => {
            let value = shape.member("value").expect("maps have a value member");
            let mut object = DocumentObject::with_capacity(entries.len());
            for (key, entry) in entries.iter() {
                object.insert(key.to_owned(), convert(entry, value.into())?);
            }
            DocumentV2::Object(object)
        }
        (ShapeType::Map, _) => return fail(Reason::Expected("an object")),
        (ShapeType::Structure | ShapeType::Union, NodeValue::Object(entries)) => {
            if shape_type == ShapeType::Union && entries.len() != 1 {
                return fail(Reason::UnionMembers(entries.len()));
            }
            let mut object = DocumentObject::with_capacity(entries.len());
            for (name, entry) in entries.iter() {
                let Some(member) = shape.member(name) else {
                    return Err(NodeToDocumentError::new(
                        shape.id(),
                        entry,
                        Reason::UnknownMember(name.to_owned()),
                    ));
                };
                object.insert(name.to_owned(), convert(entry, member.into())?);
            }
            DocumentV2::Object(object)
        }
        (ShapeType::Structure | ShapeType::Union, _) => return fail(Reason::Expected("an object")),
        (other, _) => return fail(Reason::UnsupportedTarget(other)),
    })
}

/// The Smithy name of an integer shape type, for messages.
fn type_name(shape_type: ShapeType) -> &'static str {
    match shape_type {
        ShapeType::Byte => "byte",
        ShapeType::Short => "short",
        ShapeType::Integer => "integer",
        ShapeType::IntEnum => "intEnum",
        _ => "long",
    }
}

/// A runtime number for an integer.
fn integer(value: i64) -> aws_smithy_types::Number {
    match u64::try_from(value) {
        Ok(value) => aws_smithy_types::Number::PosInt(value),
        Err(_) => aws_smithy_types::Number::NegInt(value),
    }
}

/// A runtime number with the same value and kind as a model number.
fn number(number: &Number) -> aws_smithy_types::Number {
    if let Some(value) = number.as_u64() {
        aws_smithy_types::Number::PosInt(value)
    } else if let Some(value) = number.as_i64() {
        aws_smithy_types::Number::NegInt(value)
    } else {
        aws_smithy_types::Number::Float(number.as_f64())
    }
}

/// Reads a timestamp in `format`, or as epoch seconds or a `date-time` string without one.
fn timestamp(value: &NodeValue, format: Option<Format>) -> Result<DateTime, Reason> {
    match (value, format) {
        (NodeValue::Number(number), None | Some(Format::EpochSeconds)) => {
            Ok(match number.as_i64() {
                Some(seconds) => DateTime::from_secs(seconds),
                None => DateTime::from_secs_f64(number.as_f64()),
            })
        }
        (NodeValue::String(text), None) => DateTime::from_str(text, Format::DateTime)
            .map_err(|err| Reason::InvalidTimestamp(err.to_string())),
        (NodeValue::String(text), Some(format @ (Format::DateTime | Format::HttpDate))) => {
            DateTime::from_str(text, format)
                .map_err(|err| Reason::InvalidTimestamp(err.to_string()))
        }
        (_, None) => Err(Reason::Expected(
            "a number of epoch seconds or a `date-time` string",
        )),
        (_, Some(Format::EpochSeconds)) => Err(Reason::Expected("a number of epoch seconds")),
        (_, Some(Format::HttpDate)) => Err(Reason::Expected("an `http-date` string")),
        (_, Some(_)) => Err(Reason::Expected("a `date-time` string")),
    }
}

/// A document value converted as written.
fn natural(node: &Node) -> DocumentV2 {
    match node.value() {
        NodeValue::Null => DocumentV2::Null,
        NodeValue::Bool(value) => DocumentV2::Bool(*value),
        NodeValue::Number(value) => DocumentV2::Number(number(value)),
        NodeValue::String(value) => DocumentV2::String(value.clone()),
        NodeValue::Array(items) => DocumentV2::Array(items.iter().map(natural).collect()),
        NodeValue::Object(entries) => {
            let mut object = DocumentObject::with_capacity(entries.len());
            for (key, value) in entries.iter() {
                object.insert(key.to_owned(), natural(value));
            }
            DocumentV2::Object(object)
        }
    }
}
