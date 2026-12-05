/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// This module checks an input document against the input schema, before the protocol
// serializes the document.
//
// An error gets its JSON pointer as it returns through each list, map, and structure. So a valid
// input is checked with no allocation.

use super::{model_member, target_schema, timestamp};
use crate::error::{InputError, InputErrorKind};
use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
use aws_smithy_lang::ShapeId;
use aws_smithy_schema::{Schema, ShapeType};
use aws_smithy_types::document::DocumentObject;
use aws_smithy_types::{DocumentV2, Number};

// Checks that `input`, the members of an operation input, matches the input schema `schema`.
pub(crate) fn check_input(
    schemas: &RuntimeSchemaSet,
    schema: &Schema<'_>,
    input: &DocumentV2,
) -> Result<(), InputError> {
    check_value(schemas, schema, input)
}

fn check_value(
    schemas: &RuntimeSchemaSet,
    schema: &Schema<'_>,
    value: &DocumentV2,
) -> Result<(), InputError> {
    let error = |kind| Err(InputError::new(schema, kind));
    match (schema.shape_type(), value) {
        (ShapeType::Boolean, DocumentV2::Bool(_))
        | (ShapeType::String, DocumentV2::String(_))
        | (ShapeType::Float | ShapeType::Double, DocumentV2::Number(_))
        | (ShapeType::Document, _) => Ok(()),
        (ShapeType::Byte, DocumentV2::Number(number)) => fits::<i8>(*number, error),
        (ShapeType::Short, DocumentV2::Number(number)) => fits::<i16>(*number, error),
        (ShapeType::Integer, DocumentV2::Number(number)) => fits::<i32>(*number, error),
        (ShapeType::Long, DocumentV2::Number(number)) => fits::<i64>(*number, error),
        (ShapeType::List, DocumentV2::Array(items)) => {
            let member = schema.member().expect("list schemas have a member");
            let sparse = is_sparse(schemas, schema);
            for (index, item) in items.iter().enumerate() {
                check_entry(schemas, member, item, sparse)
                    .map_err(|error| error.under(&index.to_string()))?;
            }
            Ok(())
        }
        (ShapeType::Map, DocumentV2::Object(entries)) => {
            let member = schema.member().expect("map schemas have a value");
            let sparse = is_sparse(schemas, schema);
            for (key, entry) in entries {
                check_entry(schemas, member, entry, sparse).map_err(|error| error.under(key))?;
            }
            Ok(())
        }
        (ShapeType::Structure | ShapeType::Union, DocumentV2::Object(members)) => {
            let Ok(target) = target_schema(schemas, schema) else {
                return error(InputErrorKind::Unsupported);
            };
            check_members(schemas, target, members)
        }
        // A blob takes only a binary value. A base64 string is the wrong type.
        (ShapeType::Blob, DocumentV2::Blob(_)) => Ok(()),
        (ShapeType::Timestamp, value) if timestamp(value).is_some() => Ok(()),
        (ShapeType::BigInteger, DocumentV2::BigInteger(_)) => Ok(()),
        // A big integer takes a number only when the number is whole.
        (ShapeType::BigInteger, DocumentV2::Number(number)) => match number {
            Number::Float(value) if value.fract() != 0.0 || !value.is_finite() => {
                error(InputErrorKind::InvalidNumber)
            }
            _ => Ok(()),
        },
        (
            ShapeType::BigDecimal,
            DocumentV2::BigDecimal(_) | DocumentV2::BigInteger(_) | DocumentV2::Number(_),
        ) => Ok(()),
        _ => error(InputErrorKind::WrongType),
    }
}

// Checks a list item or a map value. Only a `@sparse` list or map takes a null entry, as in a
// generated client.
fn check_entry(
    schemas: &RuntimeSchemaSet,
    member: &Schema<'_>,
    entry: &DocumentV2,
    sparse: bool,
) -> Result<(), InputError> {
    match entry {
        DocumentV2::Null if sparse => Ok(()),
        DocumentV2::Null => Err(InputError::new(member, InputErrorKind::WrongType)),
        entry => check_value(schemas, member, entry),
    }
}

// Returns whether the list or map that the member schema `schema` targets has `@sparse`.
// TODO(aws-smithy-schema): Read `@sparse` from the schema, once runtime schemas carry it.
fn is_sparse(schemas: &RuntimeSchemaSet, schema: &Schema<'_>) -> bool {
    model_member(schemas, schema).is_some_and(|member| member.target_shape().has_trait(&SPARSE))
}

const SPARSE: ShapeId = ShapeId::from_static("smithy.api#sparse");

fn check_members(
    schemas: &RuntimeSchemaSet,
    schema: &Schema<'_>,
    members: &DocumentObject,
) -> Result<(), InputError> {
    let set = || {
        members
            .iter()
            .filter(|(_, value)| !matches!(value, DocumentV2::Null))
    };
    if schema.shape_type() == ShapeType::Union && set().count() != 1 {
        return Err(InputError::new(schema, InputErrorKind::InvalidUnion));
    }
    for (name, value) in set() {
        let Some(member) = schema.member_schema(name) else {
            return Err(InputError::new(schema, InputErrorKind::UnknownMember).under(name));
        };
        // The value of a `@streaming` member doesn't come from the document. A streaming blob comes
        // from `CallBuilder::payload`. The protocol would write an event stream value from the
        // document as a malformed body.
        if member.streaming() {
            return Err(InputError::new(member, InputErrorKind::Unsupported).under(name));
        }
        check_value(schemas, member, value).map_err(|error| error.under(name))?;
    }
    Ok(())
}

fn fits<T: TryFrom<Number>>(
    number: Number,
    error: impl Fn(InputErrorKind) -> Result<(), InputError>,
) -> Result<(), InputError> {
    match T::try_from(number) {
        Ok(_) => Ok(()),
        Err(_) => error(InputErrorKind::InvalidNumber),
    }
}

#[cfg(test)]
mod tests {
    use super::check_input;
    use crate::error::InputErrorKind;
    use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
    use aws_smithy_lang::{Model, ShapeId};
    use aws_smithy_types::{DocumentV2, Number};
    use std::path::PathBuf;

    fn schemas() -> RuntimeSchemaSet {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/sprockets.json");
        let model = Model::from_json_file(&path).unwrap();
        RuntimeSchemaSet::builder(&model)
            .for_service(&ShapeId::new("smithy.example#Sprockets").unwrap())
            .build()
            .unwrap()
    }

    fn object<const N: usize>(members: [(&str, DocumentV2); N]) -> DocumentV2 {
        DocumentV2::Object(
            members
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
        )
    }

    fn string(value: &str) -> DocumentV2 {
        DocumentV2::String(value.to_owned())
    }

    fn number(value: u64) -> DocumentV2 {
        DocumentV2::Number(Number::PosInt(value))
    }

    // Checks `input` against the input of `UpdateSprocket`, and returns the error's path and kind.
    fn check(input: DocumentV2) -> Result<(), (String, InputErrorKind)> {
        let schemas = schemas();
        let id = ShapeId::new("smithy.example#UpdateSprocket").unwrap();
        let schema = schemas.operation(&id).unwrap().input();
        check_input(&schemas, schema, &input)
            .map_err(|error| (error.path().to_owned(), error.kind().clone()))
    }

    #[test]
    fn an_input_that_matches_the_schema_passes() {
        let input = object([
            ("id", string("1")),
            ("size", number(3)),
            (
                "tags",
                DocumentV2::Array(vec![object([("key", string("color"))]), DocumentV2::Null]),
            ),
            ("labels", object([("a", string("b"))])),
            ("shape", object([("round", DocumentV2::Bool(true))])),
            ("note", DocumentV2::Null),
        ]);
        assert_eq!(Ok(()), check(input));
    }

    #[test]
    fn a_value_of_the_wrong_type_fails_with_its_path() {
        let input = object([("id", number(1))]);
        assert_eq!(
            Err(("/id".to_owned(), InputErrorKind::WrongType)),
            check(input)
        );
    }

    #[test]
    fn a_nested_error_has_the_full_path() {
        let tags = DocumentV2::Array(vec![
            object([("key", string("color"))]),
            object([("key", number(5))]),
        ]);
        let input = object([("tags", tags)]);
        assert_eq!(
            Err(("/tags/1/key".to_owned(), InputErrorKind::WrongType)),
            check(input)
        );
    }

    #[test]
    fn a_number_out_of_range_fails() {
        let input = object([("size", number(300))]);
        assert_eq!(
            Err(("/size".to_owned(), InputErrorKind::InvalidNumber)),
            check(input)
        );
    }

    #[test]
    fn an_unknown_member_fails() {
        let input = object([("nope", string("x"))]);
        assert_eq!(
            Err(("/nope".to_owned(), InputErrorKind::UnknownMember)),
            check(input)
        );
    }

    #[test]
    fn a_union_with_two_members_fails() {
        let shape = object([("round", DocumentV2::Bool(true)), ("sides", number(4))]);
        let input = object([("shape", shape)]);
        assert_eq!(
            Err(("/shape".to_owned(), InputErrorKind::InvalidUnion)),
            check(input)
        );
    }

    #[test]
    fn a_null_value_in_a_map_without_sparse_fails() {
        let input = object([("labels", object([("a", DocumentV2::Null)]))]);
        assert_eq!(
            Err(("/labels/a".to_owned(), InputErrorKind::WrongType)),
            check(input)
        );
    }

    #[test]
    fn a_key_with_a_slash_or_a_tilde_is_escaped_in_the_path() {
        let input = object([("labels", object([("a/b~c", number(1))]))]);
        assert_eq!(
            Err(("/labels/a~1b~0c".to_owned(), InputErrorKind::WrongType)),
            check(input)
        );
    }

    #[test]
    fn a_blob_takes_a_blob_and_not_a_string() {
        let input = object([("data", DocumentV2::Blob(b"hello".to_vec()))]);
        assert_eq!(Ok(()), check(input));
        let input = object([("data", string("aGVsbG8="))]);
        assert_eq!(
            Err(("/data".to_owned(), InputErrorKind::WrongType)),
            check(input)
        );
    }

    #[test]
    fn a_timestamp_takes_a_timestamp_epoch_seconds_or_a_date_time_string() {
        use aws_smithy_types::DateTime;
        for value in [
            DocumentV2::Timestamp(DateTime::from_secs(1_700_000_000)),
            number(1_700_000_000),
            DocumentV2::Number(Number::Float(1_700_000_000.5)),
            string("2023-11-14T22:13:20Z"),
        ] {
            assert_eq!(Ok(()), check(object([("at", value)])));
        }
        for value in [string("yesterday"), DocumentV2::Bool(true)] {
            assert_eq!(
                Err(("/at".to_owned(), InputErrorKind::WrongType)),
                check(object([("at", value)]))
            );
        }
    }

    #[test]
    fn a_big_integer_takes_a_whole_number() {
        use std::str::FromStr;
        let big = aws_smithy_types::BigInteger::from_str("123456789012345678901234567890").unwrap();
        for value in [DocumentV2::BigInteger(big), number(5)] {
            assert_eq!(Ok(()), check(object([("big", value)])));
        }
        let input = object([("big", DocumentV2::Number(Number::Float(1.5)))]);
        assert_eq!(
            Err(("/big".to_owned(), InputErrorKind::InvalidNumber)),
            check(input)
        );
    }

    #[test]
    fn a_big_decimal_takes_any_number() {
        use std::str::FromStr;
        let exact = aws_smithy_types::BigDecimal::from_str("0.1000000000000000000001").unwrap();
        for value in [
            DocumentV2::BigDecimal(exact),
            number(5),
            DocumentV2::Number(Number::Float(1.25)),
        ] {
            assert_eq!(Ok(()), check(object([("exact", value)])));
        }
        assert_eq!(
            Err(("/exact".to_owned(), InputErrorKind::WrongType)),
            check(object([("exact", string("1.25"))]))
        );
    }
}
