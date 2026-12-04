/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{error, own_shapes, require_members};
use crate::diagnostic::DiagnosticCode;
use crate::model::Model;
use crate::prelude;
use crate::shape::MemberView;
use crate::traits;
use crate::validation::{DiagnosticSink, Validator};
use std::collections::HashMap;

/// Enums and intEnums are non-empty, their members target `smithy.api#Unit`, and their
/// effective values are valid and unique.
pub(super) struct EnumMembers;

impl Validator for EnumMembers {
    fn name(&self) -> &str {
        "EnumMembers"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        for shape in own_shapes(model).filter(|s| s.is_enum() || s.is_int_enum()) {
            let int_enum = shape.is_int_enum();
            require_members(shape, diagnostics);
            let mut seen: HashMap<String, MemberView<'_>> = HashMap::new();
            for member in shape.members().iter() {
                if member.target() != prelude::unit_id() {
                    diagnostics.push(error(
                        DiagnosticCode::InvalidTarget,
                        format!(
                            "{} member `{}` must target `smithy.api#Unit`",
                            shape.shape_type(),
                            member.id()
                        ),
                        member.id(),
                        &member.source_location().child("/target"),
                    ));
                }
                let declared = member.get_trait(&traits::ENUM_VALUE);
                let value_location = || match declared {
                    Some(node) if !node.source_location().is_none() => {
                        node.source_location().clone()
                    }
                    _ => member
                        .source_location()
                        .child(&format!("/traits/{}", traits::ENUM_VALUE)),
                };
                let value = match (int_enum, declared) {
                    (false, None) => Some(member.name().to_owned()),
                    (false, Some(node)) if node.as_str().is_some_and(|v| !v.is_empty()) => {
                        node.as_str().map(str::to_owned)
                    }
                    (false, Some(_)) => {
                        diagnostics.push(error(
                            DiagnosticCode::InvalidTrait,
                            format!(
                                "enum member `{}` must have a non-empty string `@enumValue`",
                                member.id()
                            ),
                            member.id(),
                            &value_location(),
                        ));
                        None
                    }
                    (true, None) => {
                        diagnostics.push(error(
                            DiagnosticCode::InvalidShape,
                            format!(
                                "intEnum member `{}` requires an integer `@enumValue`",
                                member.id()
                            ),
                            member.id(),
                            member.source_location(),
                        ));
                        None
                    }
                    (true, Some(node)) => {
                        let value = node
                            .as_number()
                            .and_then(|n| n.as_i64())
                            .and_then(|n| i32::try_from(n).ok());
                        if value.is_none() {
                            diagnostics.push(error(
                                DiagnosticCode::InvalidTrait,
                                format!(
                                    "intEnum member `{}` must have a 32-bit integer `@enumValue`",
                                    member.id()
                                ),
                                member.id(),
                                &value_location(),
                            ));
                        }
                        value.map(|v| v.to_string())
                    }
                };
                let Some(value) = value else { continue };
                match seen.get(&value) {
                    Some(first) => diagnostics.push(
                        error(
                            DiagnosticCode::InvalidShape,
                            format!(
                                "`{}` members `{}` and `{}` have the same value `{value}`",
                                shape.id(),
                                first.name(),
                                member.name()
                            ),
                            member.id(),
                            member.source_location(),
                        )
                        .with_related(first.source_location().clone()),
                    ),
                    None => {
                        seen.insert(value, member);
                    }
                }
            }
        }
    }
}
