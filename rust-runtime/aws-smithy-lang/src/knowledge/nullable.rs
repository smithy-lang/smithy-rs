/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Whether a member can be null.

use super::KnowledgeIndex;
use crate::model::Model;
use crate::shape::{MemberView, ShapeType, ShapeView};
use crate::traits;
use std::fmt;
use std::marker::PhantomData;

/// Whether members can be null, for a given kind of model consumer.
///
/// A member of a structure is nullable unless the model guarantees a value: it has `@required`,
/// or a `@default` that is not `null`. Clients can't rely on either guarantee for every member,
/// because a client built from an older model can receive values from a service built from a
/// newer one. [`NullabilityCheckMode`] selects the rules for each kind of consumer.
///
/// Members of other containers don't depend on the mode. Union members and map keys are never
/// null. List members and map values are null only in a `@sparse` list or map. Enum members
/// are values, not data, and are never null.
///
/// Rules follow the reference implementation's `NullableIndex`. The index is a cheap handle that
/// reads the member's own traits, its container, and its target, so a query does no other work.
/// It does not return defaults: read a member's default with
/// `member.get_trait(&traits::DEFAULT)`, and treat a `null` value as no default.
///
/// ```
/// use aws_smithy_lang::knowledge::{NullabilityCheckMode, NullableIndex};
/// use aws_smithy_lang::{Model, ShapeId};
///
/// let model = Model::from_idl_str("m.smithy", r#"
/// $version: "2"
/// namespace ex
///
/// structure Widget {
///     @required
///     name: String
///
///     count: Integer = 0
///
///     @required
///     @clientOptional
///     size: Integer
///
///     description: String
/// }
/// "#)?;
///
/// let widget = model
///     .expect_shape(&ShapeId::from_static("ex#Widget"))?
///     .expect_shape()?;
/// let nullable = model.knowledge::<NullableIndex<'_>>();
/// let is_nullable = |name| nullable.is_member_nullable(widget.member(name).unwrap());
///
/// assert!(!is_nullable("name"));
/// assert!(!is_nullable("count"));
/// // A client honors `@clientOptional`; a server does not.
/// assert!(is_nullable("size"));
/// assert!(!nullable.is_member_nullable_with_mode(
///     widget.member("size").unwrap(),
///     NullabilityCheckMode::Server,
/// ));
/// assert!(is_nullable("description"));
/// # Ok::<_, Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Copy)]
pub struct NullableIndex<'m> {
    // Currently just exists to make the lifetimes match other indexes
    model: PhantomData<&'m Model>,
}

impl<'m> NullableIndex<'m> {
    /// Returns `true` if a client can find `member` null: the rules of
    /// [`NullabilityCheckMode::Client`].
    pub fn is_member_nullable(&self, member: MemberView<'m>) -> bool {
        self.is_member_nullable_with_mode(member, NullabilityCheckMode::Client)
    }

    /// Returns `true` if a consumer that follows the rules of `mode` can find `member` null.
    pub fn is_member_nullable_with_mode(
        &self,
        member: MemberView<'m>,
        mode: NullabilityCheckMode,
    ) -> bool {
        let container = member.container();
        match container.shape_type() {
            ShapeType::Structure => mode.is_structure_member_nullable(container, member),
            ShapeType::List => container.has_trait(&traits::SPARSE),
            ShapeType::Map => member.name() != "key" && container.has_trait(&traits::SPARSE),
            _ => false,
        }
    }
}

impl<'m> KnowledgeIndex<'m> for NullableIndex<'m> {
    fn from_model(_model: &'m Model) -> Self {
        Self { model: PhantomData }
    }
}

impl fmt::Debug for NullableIndex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NullableIndex").finish_non_exhaustive()
    }
}

/// The kind of model consumer that a [`NullableIndex`] query is for. Each mode changes only
/// the rules for structure members.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NullabilityCheckMode {
    /// A client, or another consumer that can be built from a different version of the model
    /// than the one that produced its data. The default.
    ///
    /// A member with `@clientOptional`, and every member of an `@input` structure, is nullable.
    /// Otherwise the [`Server`](Self::Server) rules apply. A service can therefore later remove
    /// `@required` from such a member, or add one to an input, without breaking the client.
    #[default]
    Client,
    /// Like [`Client`](Self::Client), but every member that targets a structure or union is
    /// also nullable. Such a member can't be given a `@default`, so if it loses `@required` in a
    /// later model it can only become nullable.
    ClientCareful,
    /// Smithy IDL 1.0 rules for a client. Every member of an `@input` structure is nullable;
    /// otherwise the rules of [`ClientZeroValueV1NoInput`](Self::ClientZeroValueV1NoInput)
    /// apply.
    ClientZeroValueV1,
    /// Smithy IDL 1.0 rules, ignoring `@input`. A member is non-null only if its `@default` is
    /// the IDL 1.0 zero value of its target: `false` for a boolean, or zero for a byte, short,
    /// integer, intEnum, long, float, or double (not for a bigInteger or bigDecimal). A member
    /// with `@addedDefault` or `@clientOptional` is always nullable, and `@required` is ignored.
    ClientZeroValueV1NoInput,
    /// A service, or another consumer that is always built from the model that produced its
    /// data. A member is non-null if it has `@required`, or a `@default` other than `null`.
    /// `@clientOptional` and `@input` are ignored.
    Server,
}

impl NullabilityCheckMode {
    fn is_structure_member_nullable(
        self,
        container: ShapeView<'_>,
        member: MemberView<'_>,
    ) -> bool {
        match self {
            Self::Client => {
                member.has_trait(&traits::CLIENT_OPTIONAL)
                    || container.has_trait(&traits::INPUT)
                    || Self::Server.is_structure_member_nullable(container, member)
            }
            Self::ClientCareful => {
                matches!(
                    member.target_shape().shape_type(),
                    ShapeType::Structure | ShapeType::Union
                ) || Self::Client.is_structure_member_nullable(container, member)
            }
            Self::ClientZeroValueV1 => {
                container.has_trait(&traits::INPUT)
                    || Self::ClientZeroValueV1NoInput
                        .is_structure_member_nullable(container, member)
            }
            Self::ClientZeroValueV1NoInput => {
                member.has_trait(&traits::ADDED_DEFAULT)
                    || member.has_trait(&traits::CLIENT_OPTIONAL)
                    || !has_v1_zero_default(member)
            }
            Self::Server => {
                let non_null_default = member
                    .get_trait(&traits::DEFAULT)
                    .is_some_and(|default| !default.is_null());
                !member.has_trait(&traits::REQUIRED) && !non_null_default
            }
        }
    }
}

/// Returns `true` if the member's `@default` is the Smithy IDL 1.0 zero value of its target.
fn has_v1_zero_default(member: MemberView<'_>) -> bool {
    let Some(default) = member.get_trait(&traits::DEFAULT) else {
        return false;
    };
    match member.target_shape().shape_type() {
        ShapeType::Boolean => default.as_bool() == Some(false),
        ShapeType::Byte
        | ShapeType::Short
        | ShapeType::Integer
        | ShapeType::IntEnum
        | ShapeType::Long
        | ShapeType::Float
        | ShapeType::Double => default.as_number().is_some_and(|n| n.as_f64() == 0.0),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_is_a_cheap_handle() {
        fn assert<T: Copy + Send + Sync + fmt::Debug>(_: &T) {}
        let model = Model::from_json_str("m.json", r#"{"smithy": "2.0", "shapes": {}}"#).unwrap();
        let index = model.knowledge::<NullableIndex<'_>>();
        assert(&index);
        assert_eq!(format!("{index:?}"), "NullableIndex { .. }");
        assert_eq!(std::mem::size_of::<NullableIndex<'_>>(), 0);
        assert_eq!(
            NullabilityCheckMode::default(),
            NullabilityCheckMode::Client
        );
    }
}
