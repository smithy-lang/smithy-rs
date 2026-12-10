/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Claims for the service customizations that plugins implement.

use aws_smithy_lang::ShapeId;
use aws_smithy_types::config_bag::{Storable, StoreAppend};

/// A customization ID that a plugin implements.
///
/// A plugin stores one in its config layer for each ID it implements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedCustomization {
    id: ShapeId,
}

impl ClaimedCustomization {
    /// Creates a claim for `id`.
    pub const fn new(id: ShapeId) -> Self {
        Self { id }
    }

    /// Returns the claimed ID.
    pub fn id(&self) -> &ShapeId {
        &self.id
    }
}

impl Storable for ClaimedCustomization {
    type Storer = StoreAppend<Self>;
}
