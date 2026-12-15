/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{error, own_shapes};
use crate::diagnostic::DiagnosticCode;
use crate::model::Model;
use crate::prelude;
use crate::shape::ShapeType;
use crate::validation::{DiagnosticSink, Validator};

/// Map keys target `string` or `enum`.
pub(super) struct MapKey;

impl Validator for MapKey {
    fn name(&self) -> &str {
        "MapKey"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        for map in own_shapes(model).filter_map(|s| s.as_map()) {
            let key = map.key();
            let target = key.target_shape();
            // A Unit key is reported by `UnitTarget`.
            if !matches!(target.shape_type(), ShapeType::String | ShapeType::Enum)
                && key.target() != prelude::unit_id()
            {
                diagnostics.push(error(
                    DiagnosticCode::InvalidTarget,
                    format!(
                        "map key `{}` must target a string or enum, but `{}` is a {}",
                        key.id(),
                        key.target(),
                        target.shape_type()
                    ),
                    key.id(),
                    &key.source_location().child("/target"),
                ));
            }
        }
    }
}
