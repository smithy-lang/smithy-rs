/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{error, own_shapes};
use crate::diagnostic::{escape_pointer_token, DiagnosticCode};
use crate::model::Model;
use crate::prelude;
use crate::shape::ShapeType;
use crate::validation::{DiagnosticSink, Validator};

/// `smithy.api#Unit` is only targeted by operation input/output and by union, enum, and
/// intEnum members.
pub(super) struct UnitTarget;

impl Validator for UnitTarget {
    fn name(&self) -> &str {
        "UnitTarget"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        let unit = prelude::unit_id();
        for shape in own_shapes(model) {
            let allowed = matches!(
                shape.shape_type(),
                ShapeType::Union | ShapeType::Enum | ShapeType::IntEnum
            );
            if !allowed {
                for member in shape.members().iter().filter(|m| m.target() == unit) {
                    diagnostics.push(error(
                        DiagnosticCode::InvalidTarget,
                        format!(
                            "`{}` cannot target `smithy.api#Unit`; only union, enum, and intEnum \
                             members and operation input/output can",
                            member.id()
                        ),
                        member.id(),
                        &member.source_location().child("/target"),
                    ));
                }
            }
            if let Some(resource) = shape.as_resource() {
                for (name, target) in resource.properties().filter(|(_, t)| *t == unit) {
                    diagnostics.push(error(
                        DiagnosticCode::InvalidTarget,
                        format!(
                            "resource property `{name}` must target a data shape, but `{target}` \
                             is the unit type"
                        ),
                        shape.id(),
                        &shape.source_location().child(&format!(
                            "/properties/{}/target",
                            escape_pointer_token(name)
                        )),
                    ));
                }
            }
        }
    }
}
