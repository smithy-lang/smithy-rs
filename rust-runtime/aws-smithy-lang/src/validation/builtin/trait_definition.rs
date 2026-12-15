/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{error, own_shapes};
use crate::diagnostic::DiagnosticCode;
use crate::model::Model;
use crate::shape::Traits;
use crate::shape_id::ShapeId;
use crate::traits;
use crate::validation::{DiagnosticSink, Validator};

/// An applied trait that resolves to a shape resolves to a trait definition. Missing
/// definitions are errors only with `require_trait_definitions`.
pub(super) struct TraitDefinition {
    pub(super) require_definitions: bool,
}

impl TraitDefinition {
    fn check(
        &self,
        model: &Model,
        owner: &ShapeId,
        applied: Traits<'_>,
        diagnostics: &mut DiagnosticSink<'_>,
    ) {
        for applied in applied.iter() {
            let id = applied.id();
            let location = applied.source_location();
            match model.get_shape(id) {
                Some(definition) if definition.has_trait(&traits::MIXIN) => {
                    diagnostics.push(error(
                        DiagnosticCode::InvalidTrait,
                        format!("`{id}` is a mixin and cannot be applied as a trait to `{owner}`"),
                        owner,
                        location,
                    ))
                }
                Some(definition) if !definition.has_trait(&traits::TRAIT) => {
                    diagnostics.push(error(
                        DiagnosticCode::InvalidTrait,
                        format!("`{id}` is applied as a trait but is not a trait definition"),
                        owner,
                        location,
                    ))
                }
                Some(_) => {}
                None if self.require_definitions => diagnostics.push(error(
                    DiagnosticCode::InvalidTrait,
                    format!("trait `{id}` has no definition"),
                    owner,
                    location,
                )),
                None => {}
            }
        }
    }
}

impl Validator for TraitDefinition {
    fn name(&self) -> &str {
        "TraitDefinition"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        for shape in own_shapes(model) {
            self.check(model, shape.id(), shape.traits(), diagnostics);
            for member in shape.members().iter() {
                self.check(model, member.id(), member.traits(), diagnostics);
            }
        }
    }
}
