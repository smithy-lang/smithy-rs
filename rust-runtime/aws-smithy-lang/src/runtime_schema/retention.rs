/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Which model traits runtime schemas keep in their fallback trait maps, and the documents
//! that hold their values.
//!
//! A trait that `Schema` has a dedicated field for is decoded into [`TraitFacts`] instead
//! and is never retained here. Retained values are copied from the model without
//! interpretation, so retaining a trait cannot fail and a malformed value stays visible as
//! it was written.
//!
//! [`TraitFacts`]: super::facts::TraitFacts

use super::facts::DedicatedTrait;
use crate::node::{Node, NodeValue, Number as NodeNumber};
use crate::ShapeId;
use aws_smithy_types::{Document, Number};

/// Which model traits a [`RuntimeSchemaSet`](super::RuntimeSchemaSet) keeps on its schemas,
/// besides those set on dedicated `Schema` fields.
///
/// A trait that [`Schema`](aws_smithy_schema::Schema) has a dedicated field for, such as
/// `@jsonName` or `@httpHeader`, is always set on that field and is never in a fallback
/// trait map; the [module documentation](super#traits) lists them. Any other trait
/// applied to a selected data shape or member is kept in that schema's fallback trait map
/// ([`Schema::traits`](aws_smithy_schema::Schema::traits)) if this policy or
/// [`retain_trait`](super::RuntimeSchemaSetBuilder::retain_trait) retains it, unless
/// [`omit_trait`](super::RuntimeSchemaSetBuilder::omit_trait) omits it. Set with
/// [`RuntimeSchemaSetBuilder::trait_retention`](super::RuntimeSchemaSetBuilder::trait_retention).
///
/// The map holds each trait as a runtime document entry, copied from the model's value.
/// Read one with [`TraitMap::contains`](aws_smithy_schema::TraitMap::contains),
/// [`string`](aws_smithy_schema::TraitMap::string), or
/// [`document`](aws_smithy_schema::TraitMap::document), which also read the typed entries
/// that generated schemas store for a trait:
///
/// ```
/// # use aws_smithy_lang::runtime_schema::RuntimeSchemaSet;
/// # use aws_smithy_lang::{Model, ShapeId};
/// # let model = Model::from_json_str("m.json", r#"{"smithy": "2.0", "shapes": {
/// #     "example#Busy": {"type": "structure", "members": {}, "traits": {
/// #         "smithy.api#error": "server",
/// #         "smithy.api#retryable": {"throttling": true},
/// #         "smithy.api#documentation": "Try again later."}}
/// # }}"#)?;
/// let schemas = RuntimeSchemaSet::try_from(&model)?;
/// let busy = schemas.schema(&ShapeId::new("example#Busy")?).unwrap();
/// let traits = busy.traits().unwrap();
/// assert_eq!(traits.string_fqn("smithy.api#error"), Some("server"));
/// let retryable = traits.document_fqn("smithy.api#retryable").unwrap();
/// assert_eq!(retryable.as_object().unwrap()["throttling"].as_bool(), Some(true));
/// // Not retained by default.
/// assert!(!traits.contains_fqn("smithy.api#documentation"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TraitRetention {
    /// The traits without a dedicated field that runtime code reads from schemas:
    /// `@required`, `@default`, `@addedDefault`, `@clientOptional`, `@sparse`, `@error`,
    /// `@retryable`, `smithy.rules#contextParam`, and `aws.protocols#awsQueryError`. This
    /// is the default.
    ///
    /// Generated client schemas keep only the last two of these by default; code
    /// generation reads the others from the model instead. Retained traits read the same
    /// way as a generated schema's typed entries for them, so code that reads one works on
    /// both kinds of schema when both keep it.
    #[default]
    SchemaDefaults,
    /// Every trait applied to a selected data shape or member, including documentation
    /// and custom traits.
    ///
    /// This costs more memory than [`SchemaDefaults`](Self::SchemaDefaults), mostly for
    /// `@documentation`. To keep a few more traits, use
    /// [`retain_trait`](super::RuntimeSchemaSetBuilder::retain_trait) instead; to keep
    /// every trait but a few, such as `@documentation`, combine this with
    /// [`omit_trait`](super::RuntimeSchemaSetBuilder::omit_trait).
    All,
}

/// The [`TraitRetention`] of a set, plus the IDs that
/// [`retain_trait`](super::RuntimeSchemaSetBuilder::retain_trait) added and
/// [`omit_trait`](super::RuntimeSchemaSetBuilder::omit_trait) removed.
#[derive(Clone, Debug, Default)]
pub(super) struct TraitPolicy {
    /// Which traits to keep.
    pub(super) retention: TraitRetention,
    /// Further traits to keep, without duplicates.
    pub(super) extra: Vec<ShapeId>,
    /// Traits never to keep, without duplicates. These win over `retention` and `extra`.
    pub(super) omitted: Vec<ShapeId>,
}

impl TraitPolicy {
    /// Adds `id` to the traits kept, unless it is a dedicated trait, which is never kept.
    pub(super) fn retain(&mut self, id: &ShapeId) {
        if DedicatedTrait::from_fqn(id.as_str()).is_none() && !self.extra.contains(id) {
            self.extra.push(id.clone());
        }
    }

    /// Removes `id` from the traits kept, whatever `retention` and `extra` say. A dedicated
    /// trait is never kept, so omitting one changes nothing.
    pub(super) fn omit(&mut self, id: &ShapeId) {
        if DedicatedTrait::from_fqn(id.as_str()).is_none() && !self.omitted.contains(id) {
            self.omitted.push(id.clone());
        }
    }

    /// Whether a schema keeps trait `id` in its fallback trait map.
    ///
    /// Called for every trait applied to every schema built, so the default policy does not
    /// look for dedicated traits: no schema default and no extra ID is one. Omitted IDs are
    /// checked only for a trait that would otherwise be kept.
    pub(super) fn retains(&self, id: &ShapeId) -> bool {
        let kept = match self.retention {
            TraitRetention::All => DedicatedTrait::from_fqn(id.as_str()).is_none(),
            TraitRetention::SchemaDefaults => {
                is_schema_default(id.as_str()) || self.extra.iter().any(|extra| extra == id)
            }
        };
        kept && !self.omitted.iter().any(|omitted| omitted == id)
    }
}

/// Whether `fqn` is one of the [`TraitRetention::SchemaDefaults`].
///
/// `smithy.rules#contextParam` and `aws.protocols#awsQueryError` are the entries of
/// `DEFAULT_INCLUDED_TRAITS` in `SchemaTraitFilter.kt` that have no dedicated `Schema`
/// field; keep those in sync. The others are core traits that runtime code, such as the
/// dynamic client, reads from schemas.
fn is_schema_default(fqn: &str) -> bool {
    matches!(
        fqn,
        "smithy.api#required"
            | "smithy.api#default"
            | "smithy.api#addedDefault"
            | "smithy.api#clientOptional"
            | "smithy.api#sparse"
            | "smithy.api#error"
            | "smithy.api#retryable"
            | "smithy.rules#contextParam"
            | "aws.protocols#awsQueryError"
    )
}

/// A trait value as a document: the same JSON value, except that object members lose their
/// order, because a `Document` object is a `HashMap`.
///
/// Recursive. Loaded models nest values at most 100 deep, and a deeper node built in code
/// would already overflow the stack in `Node`'s own recursive `Drop`.
pub(super) fn document(node: &Node) -> Document {
    match node.value() {
        NodeValue::Null => Document::Null,
        NodeValue::Bool(value) => Document::Bool(*value),
        NodeValue::Number(value) => Document::Number(number(value)),
        NodeValue::String(value) => Document::String(value.clone()),
        NodeValue::Array(items) => Document::Array(items.iter().map(document).collect()),
        NodeValue::Object(members) => Document::Object(
            members
                .iter()
                .map(|(name, value)| (name.to_owned(), document(value)))
                .collect(),
        ),
    }
}

/// A node number as a document number. Exact: a node integer fits `u64` or `i64`, and any
/// other node number is an `f64`.
fn number(value: &NodeNumber) -> Number {
    match (value.as_u64(), value.as_i64()) {
        (Some(value), _) => Number::PosInt(value),
        (None, Some(value)) => Number::NegInt(value),
        (None, None) => Number::Float(value.as_f64()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_keep_every_value() {
        // Without the prelude, which is slow to parse under Miri.
        let model = crate::Model::assembler()
            .disable_prelude()
            .add_json_str(
                "t.json",
                r#"{"smithy": "2.0", "metadata": {"value": {"null": null, "bool": true,
                    "max": 18446744073709551615, "min": -9223372036854775808, "float": 1.5,
                    "string": "s", "list": [1, -1, [], {}], "object": {"a": {"b": "c"}}}}}"#,
            )
            .assemble()
            .into_result()
            .unwrap();
        let node = model.metadata_value("value").unwrap();
        let object = |members: &[(&str, Document)]| {
            Document::Object(
                members
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect(),
            )
        };
        let expected = object(&[
            ("null", Document::Null),
            ("bool", Document::Bool(true)),
            ("max", Document::Number(Number::PosInt(u64::MAX))),
            ("min", Document::Number(Number::NegInt(i64::MIN))),
            ("float", Document::Number(Number::Float(1.5))),
            ("string", Document::String("s".into())),
            (
                "list",
                Document::Array(vec![
                    Document::Number(Number::PosInt(1)),
                    Document::Number(Number::NegInt(-1)),
                    Document::Array(Vec::new()),
                    object(&[]),
                ]),
            ),
            (
                "object",
                object(&[("a", object(&[("b", Document::String("c".into()))]))]),
            ),
        ]);
        assert_eq!(document(node), expected);
    }

    #[test]
    fn schema_defaults_have_no_dedicated_field() {
        for fqn in [
            "smithy.api#required",
            "smithy.api#default",
            "smithy.api#addedDefault",
            "smithy.api#clientOptional",
            "smithy.api#sparse",
            "smithy.api#error",
            "smithy.api#retryable",
            "smithy.rules#contextParam",
            "aws.protocols#awsQueryError",
        ] {
            assert!(is_schema_default(fqn), "{fqn}");
            assert!(DedicatedTrait::from_fqn(fqn).is_none(), "{fqn}");
        }
    }

    #[test]
    fn dedicated_traits_are_never_retained() {
        let id = |fqn: &str| ShapeId::new(fqn).unwrap();
        let mut policy = TraitPolicy {
            retention: TraitRetention::All,
            extra: Vec::new(),
            omitted: Vec::new(),
        };
        assert!(!policy.retains(&id("smithy.api#jsonName")));
        assert!(policy.retains(&id("smithy.api#documentation")));
        assert!(policy.retains(&id("smithy.api#required")));

        policy.retention = TraitRetention::SchemaDefaults;
        assert!(!policy.retains(&id("smithy.api#jsonName")));
        assert!(!policy.retains(&id("smithy.api#documentation")));
        assert!(policy.retains(&id("smithy.api#required")));
        policy.retain(&id("smithy.api#documentation"));
        policy.retain(&id("smithy.api#documentation"));
        policy.retain(&id("smithy.api#jsonName"));
        assert_eq!(policy.extra.len(), 1);
        assert!(policy.retains(&id("smithy.api#documentation")));
        assert!(!policy.retains(&id("smithy.api#jsonName")));
    }

    #[test]
    fn omitted_traits_are_never_retained() {
        let id = |fqn: &str| ShapeId::new(fqn).unwrap();
        let documentation = id("smithy.api#documentation");
        let required = id("smithy.api#required");
        for retention in [TraitRetention::All, TraitRetention::SchemaDefaults] {
            let mut policy = TraitPolicy {
                retention,
                ..TraitPolicy::default()
            };
            // An omission wins over `retain`, whichever comes first.
            policy.omit(&documentation);
            policy.retain(&documentation);
            policy.retain(&required);
            policy.omit(&required);
            policy.omit(&required);
            // A dedicated trait is never retained, so there is nothing to omit.
            policy.omit(&id("smithy.api#jsonName"));
            assert_eq!(policy.omitted, [documentation.clone(), required.clone()]);
            assert!(!policy.retains(&documentation), "{retention:?}");
            assert!(!policy.retains(&required), "{retention:?}");
            assert!(policy.retains(&id("smithy.api#error")), "{retention:?}");
        }
    }
}
