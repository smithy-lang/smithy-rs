/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{own_shapes, require_members};
use crate::model::Model;
use crate::validation::{DiagnosticSink, Validator};

/// Unions have at least one member.
pub(super) struct UnionMembers;

impl Validator for UnionMembers {
    fn name(&self) -> &str {
        "UnionMembers"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        for shape in own_shapes(model).filter(|s| s.is_union()) {
            require_members(shape, diagnostics);
        }
    }
}
