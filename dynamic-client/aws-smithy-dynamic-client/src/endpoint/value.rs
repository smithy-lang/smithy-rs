/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The values of the endpoint rules language. Generated resolvers use Rust types for these, such
// as `String` and `Partition`. The dynamic client knows the rules only at runtime, so one value
// type holds them all.

use aws_smithy_lang::endpoint_rules::ParameterValue;
use aws_smithy_types::{Document, Number};
use std::borrow::Cow;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RuleValue {
    // A string. It is borrowed when it comes from static data, such as the partitions file.
    String(Cow<'static, str>),
    Bool(bool),
    Integer(i64),
    Array(Vec<RuleValue>),
    // The fields of a record, such as the result of `aws.partition`, in their declared order. The
    // field names of a function's record are static, so building the record copies no names.
    Record(Vec<(Cow<'static, str>, RuleValue)>),
}

// A step of a path into a value, as `getAttr` and `{Name#path}` read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Path {
    Key(String),
    // A negative index counts from the end of an array.
    Index(i32),
}

impl From<&ParameterValue> for RuleValue {
    fn from(value: &ParameterValue) -> Self {
        match value {
            ParameterValue::String(value) => RuleValue::String(value.clone().into()),
            ParameterValue::Boolean(value) => RuleValue::Bool(*value),
            ParameterValue::StringArray(values) => RuleValue::Array(
                values
                    .iter()
                    .cloned()
                    .map(|value| RuleValue::String(value.into()))
                    .collect(),
            ),
            _ => unreachable!("the parameter value kinds are string, boolean, and string array"),
        }
    }
}

impl RuleValue {
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            RuleValue::String(value) => Some(value.as_ref()),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            RuleValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub(crate) fn as_usize(&self) -> Option<usize> {
        match self {
            RuleValue::Integer(value) => usize::try_from(*value).ok(),
            _ => None,
        }
    }

    pub(crate) fn get(&self, path: &[Path]) -> Option<&RuleValue> {
        path.iter()
            .try_fold(self, |value, step| match (step, value) {
                (Path::Key(key), RuleValue::Record(fields)) => {
                    fields.iter().find(|(name, _)| name == key).map(|(_, v)| v)
                }
                (Path::Index(index), RuleValue::Array(items)) => {
                    let index = if *index < 0 {
                        items.len().checked_sub(index.unsigned_abs() as usize)?
                    } else {
                        *index as usize
                    };
                    items.get(index)
                }
                _ => None,
            })
    }

    // Returns the value as an endpoint property or an auth scheme field. `Endpoint` and
    // `EndpointAuthScheme` in `aws-smithy-types` store properties and fields as `Document` values.
    // `Endpoint::properties()` returns the stored values by reference, so a move to `DocumentV2`
    // would break code downstream of `aws-smithy-types`, a 1.x crate. A rule value fits in a
    // `Document` with no loss.
    // TODO(dynamic-client): Return a `DocumentV2` once `Endpoint` and `EndpointAuthScheme` take
    // `DocumentV2` values, as https://github.com/smithy-lang/smithy-rs/issues/5071 asks, so the
    // crate uses one document type.
    pub(crate) fn into_document(self) -> Document {
        match self {
            RuleValue::String(value) => Document::String(value.into_owned()),
            RuleValue::Bool(value) => Document::Bool(value),
            RuleValue::Integer(value) if value < 0 => Document::Number(Number::NegInt(value)),
            RuleValue::Integer(value) => Document::Number(Number::PosInt(value as u64)),
            RuleValue::Array(items) => {
                Document::Array(items.into_iter().map(RuleValue::into_document).collect())
            }
            RuleValue::Record(fields) => Document::Object(
                fields
                    .into_iter()
                    .map(|(name, value)| (name.into_owned(), value.into_document()))
                    .collect(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Path, RuleValue};

    fn letters() -> RuleValue {
        RuleValue::Array(vec![
            RuleValue::String("a".to_owned().into()),
            RuleValue::String("b".to_owned().into()),
        ])
    }

    #[test]
    fn a_path_reads_record_keys_and_array_indexes() {
        let record = RuleValue::Record(vec![("letters".into(), letters())]);
        let path = [Path::Key("letters".to_owned()), Path::Index(1)];
        assert_eq!(Some("b"), record.get(&path).and_then(RuleValue::as_str));
    }

    #[test]
    fn a_negative_index_counts_from_the_end() {
        assert_eq!(
            Some("b"),
            letters()
                .get(&[Path::Index(-1)])
                .and_then(RuleValue::as_str)
        );
        assert_eq!(None, letters().get(&[Path::Index(-3)]));
    }
}
