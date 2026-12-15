/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::ShapeId;
use std::any::Any;
use std::fmt;

/// Trait representing a Smithy trait at runtime.
///
/// Traits provide additional metadata about shapes that affect serialization,
/// validation, and other behaviors.
pub trait Trait: Any + Send + Sync + fmt::Debug {
    /// Returns the Shape ID of this trait.
    ///
    /// Returns `&ShapeId<'static>` rather than `&ShapeId<'_>` because the
    /// `Any` supertrait forces all `Trait` implementors to be `'static`, and
    /// `Any` is required for the `Schema::with_traits(LazyLock<TraitMap>)`
    /// downcast fallback.
    ///
    /// The practical consequence: the typed trait wrappers are generic over
    /// `'a` and so usable on runtime-materialized schemas, but they can only
    /// `impl Trait` for their `'static` instantiation. Custom and unknown
    /// traits stored in a [`TraitMap`](crate::TraitMap) as `dyn Trait` values
    /// therefore need `'static` IDs. A map built at runtime, whose trait IDs
    /// are not `'static`, stores their values as runtime entries instead; see
    /// [`TraitMap::insert_runtime_document`](crate::TraitMap::insert_runtime_document).
    fn trait_id(&self) -> &ShapeId<'static>;

    /// Returns this trait as `&dyn Any` for downcasting.
    fn as_any(&self) -> &dyn Any;
}

/// A [`Trait`] type that represents exactly one Smithy trait, so its shape ID is known
/// without a value.
///
/// The typed wrappers in [`traits`](crate::traits), such as
/// [`SensitiveTrait`](crate::traits::SensitiveTrait) and
/// [`JsonNameTrait`](crate::traits::JsonNameTrait), implement it, which lets
/// [`TraitMap::get_typed`](crate::TraitMap::get_typed) find them by type alone.
/// [`AnnotationTrait`], [`StringTrait`], and [`DocumentTrait`] do not, because each holds
/// any number of different traits; look those up by ID with
/// [`TraitMap::get_as`](crate::TraitMap::get_as).
pub trait IdentifiedTrait: Trait {
    /// The shape ID of the trait. Must equal [`Trait::trait_id`] for every value of the
    /// type, because maps store a trait under its `trait_id` and look it up by type under
    /// this ID.
    const TRAIT_ID: ShapeId<'static>;
}

/// An annotation trait (no value), e.g. `@sensitive`, `@sparse`, `@httpPayload`.
#[derive(Debug, Clone)]
#[allow(dead_code)] // Will be used by generated code
pub struct AnnotationTrait {
    id: ShapeId<'static>,
}

#[allow(dead_code)]
impl AnnotationTrait {
    /// Creates a new annotation trait.
    pub fn new(id: ShapeId<'static>) -> Self {
        Self { id }
    }
}

impl Trait for AnnotationTrait {
    fn trait_id(&self) -> &ShapeId<'static> {
        &self.id
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A trait with a string value, e.g. `@jsonName("foo")`, `@xmlName("bar")`.
#[derive(Debug, Clone)]
#[allow(dead_code)] // Will be used by generated code
pub struct StringTrait {
    id: ShapeId<'static>,
    value: String,
}

#[allow(dead_code)]
impl StringTrait {
    /// Creates a new string-valued trait.
    pub fn new(id: ShapeId<'static>, value: impl Into<String>) -> Self {
        Self {
            id,
            value: value.into(),
        }
    }

    /// Returns the string value of this trait.
    pub fn value(&self) -> &str {
        &self.value
    }
}

impl Trait for StringTrait {
    fn trait_id(&self) -> &ShapeId<'static> {
        &self.id
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A trait with a Document value, used for unknown/custom traits.
///
/// When a trait is included in a schema but has no typed Rust representation,
/// its value is stored as a [`Document`](aws_smithy_types::Document). The ID is
/// `'static`, as in generated code; a map built at runtime stores a document
/// under a runtime ID with
/// [`TraitMap::insert_runtime_document`](crate::TraitMap::insert_runtime_document),
/// and [`TraitMap::document`](crate::TraitMap::document) reads either kind.
#[derive(Debug, Clone)]
#[allow(dead_code)] // Will be used by generated code
pub struct DocumentTrait {
    id: ShapeId<'static>,
    value: aws_smithy_types::Document,
}

#[allow(dead_code)]
impl DocumentTrait {
    /// Creates a new document-valued trait.
    pub fn new(id: ShapeId<'static>, value: aws_smithy_types::Document) -> Self {
        Self { id, value }
    }

    /// Returns the document value of this trait.
    pub fn value(&self) -> &aws_smithy_types::Document {
        &self.value
    }
}

impl Trait for DocumentTrait {
    fn trait_id(&self) -> &ShapeId<'static> {
        &self.id
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
