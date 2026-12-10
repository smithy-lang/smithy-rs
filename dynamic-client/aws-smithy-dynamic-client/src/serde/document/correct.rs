/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// This module fills the members a response left out, as generated clients do when they build an
// output.
//
// A member with `@default` gets its default value. Otherwise, a `@required` member gets the zero
// value of its type, so a caller can read every required member of an output.

use super::{model_member, target_schema, timestamp};
use aws_smithy_lang::node::{Node, NodeValue};
use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
use aws_smithy_lang::shape::{MemberView, ShapeType as ModelShapeType};
use aws_smithy_lang::ShapeId;
use aws_smithy_schema::Schema;
use aws_smithy_types::base64;
use aws_smithy_types::document::DocumentObject;
use aws_smithy_types::{BigDecimal, BigInteger, DateTime, DocumentV2, Number};

const REQUIRED: ShapeId = ShapeId::from_static("smithy.api#required");
const DEFAULT: ShapeId = ShapeId::from_static("smithy.api#default");
const ENUM: ShapeId = ShapeId::from_static("smithy.api#enum");

// Fills the members of `schema`, a structure or union schema, that `members` leaves out.
// TODO(aws-smithy-schema): Compute the fill values once per structure, and keep them in a schema
// extension, once schemas carry `@default` and `@required`.
pub(in crate::serde) fn fill_missing(
    schemas: &RuntimeSchemaSet,
    schema: &Schema<'_>,
    members: &mut DocumentObject,
) {
    if schema.is_union() {
        return;
    }
    for member_schema in schema.members() {
        let name = member_schema
            .member_name()
            .expect("structure members have names");
        if members.contains_key(name) || member_schema.streaming() {
            continue;
        }
        let Some(member) = model_member(schemas, member_schema) else {
            continue;
        };
        // TODO(aws-smithy-lang): Ask a `NullableIndex` whether the member is nullable and what its
        // default is, once one exists. It also covers `@clientOptional` and `@addedDefault`.
        let value = match member.get_trait(&DEFAULT) {
            Some(default) if !default.is_null() => default_value(&member, default),
            _ if member.has_trait(&REQUIRED) => zero_value(schemas, member_schema, &member),
            _ => None,
        };
        if let Some(value) = value {
            members.insert(name.to_owned(), value);
        }
    }
}

// Returns the value of a member's `@default` trait.
fn default_value(member: &MemberView<'_>, default: &Node) -> Option<DocumentV2> {
    let value = document(default);
    match member.target_shape().shape_type() {
        // The Smithy spec says a blob default is a base64 string, so the blob holds the decoded
        // bytes.
        ModelShapeType::Blob => base64::decode(value.as_string()?)
            .ok()
            .map(DocumentV2::Blob),
        ModelShapeType::Timestamp => timestamp(&value).map(DocumentV2::Timestamp),
        ModelShapeType::BigInteger => value.coerce_big_integer().ok().map(DocumentV2::BigInteger),
        ModelShapeType::BigDecimal => value.coerce_big_decimal().ok().map(DocumentV2::BigDecimal),
        _ => Some(value),
    }
}

// Returns the zero value of a required member, as `ErrorCorrection.kt` gives the value.
fn zero_value(
    schemas: &RuntimeSchemaSet,
    schema: &Schema<'_>,
    member: &MemberView<'_>,
) -> Option<DocumentV2> {
    let target = member.target_shape();
    let value = match target.shape_type() {
        // TODO(aws-smithy-lang): Use `ShapeView::is_enum()`, once one exists, for both enum forms.
        ModelShapeType::Enum => DocumentV2::String("no value was set".to_owned()),
        ModelShapeType::String if target.has_trait(&ENUM) => {
            DocumentV2::String("no value was set".to_owned())
        }
        ModelShapeType::String => DocumentV2::String(String::new()),
        ModelShapeType::Boolean => DocumentV2::Bool(false),
        ModelShapeType::Byte
        | ModelShapeType::Short
        | ModelShapeType::Integer
        | ModelShapeType::IntEnum
        | ModelShapeType::Long => DocumentV2::Number(Number::PosInt(0)),
        ModelShapeType::Float | ModelShapeType::Double => DocumentV2::Number(Number::Float(0.0)),
        ModelShapeType::Document => DocumentV2::Null,
        ModelShapeType::List => DocumentV2::Array(Vec::new()),
        ModelShapeType::Map => DocumentV2::Object(DocumentObject::new()),
        ModelShapeType::Structure => {
            let target = target_schema(schemas, schema).ok()?;
            let mut members = DocumentObject::new();
            fill_missing(schemas, target, &mut members);
            DocumentV2::Object(members)
        }
        ModelShapeType::Blob => DocumentV2::Blob(Vec::new()),
        ModelShapeType::Timestamp => DocumentV2::Timestamp(DateTime::from_secs(0)),
        ModelShapeType::BigInteger => DocumentV2::BigInteger(BigInteger::default()),
        ModelShapeType::BigDecimal => DocumentV2::BigDecimal(BigDecimal::default()),
        // A document has no unknown union variant.
        ModelShapeType::Union => return None,
        _ => return None,
    };
    Some(value)
}

// TODO(aws-smithy-lang): Use a `Node` to document conversion behind the `runtime-schema` feature,
// once one exists. The conversion takes the target shape, so `default_value` becomes:
//
//     fn default_value(member: &MemberView<'_>, default: &Node) -> Option<DocumentV2> {
//         default.to_document_v2(&member.target_shape()).ok()
//     }
fn document(node: &Node) -> DocumentV2 {
    match node.value() {
        NodeValue::Null => DocumentV2::Null,
        NodeValue::Bool(value) => DocumentV2::Bool(*value),
        NodeValue::Number(number) => DocumentV2::Number(match (number.as_u64(), number.as_i64()) {
            (Some(value), _) if !number.is_float() => Number::PosInt(value),
            (_, Some(value)) if !number.is_float() => Number::NegInt(value),
            _ => Number::Float(number.as_f64()),
        }),
        NodeValue::String(value) => DocumentV2::String(value.clone()),
        NodeValue::Array(items) => DocumentV2::Array(items.iter().map(document).collect()),
        NodeValue::Object(entries) => DocumentV2::Object(
            entries
                .iter()
                .map(|(key, value)| (key.to_owned(), document(value)))
                .collect(),
        ),
    }
}
