/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{conflict, own_shapes};
use crate::model::Model;
use crate::shape::{MemberView, ShapeView};
use crate::validation::{DiagnosticSink, Validator};
use std::collections::HashMap;

/// Shape IDs, and the members of each shape, are case-insensitively unique.
pub(super) struct CaseConflict;

impl Validator for CaseConflict {
    fn name(&self) -> &str {
        "CaseConflict"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        let mut seen: HashMap<String, ShapeView<'_>> = HashMap::new();
        // Prelude first, so a conflict is reported on the model's own shape.
        for shape in model.prelude_shapes().chain(own_shapes(model)) {
            let key = shape.id().as_str().to_ascii_lowercase();
            match seen.get(&key) {
                Some(first) => diagnostics.push(conflict(
                    format!(
                        "`{}` conflicts case-insensitively with `{}`",
                        shape.id(),
                        first.id()
                    ),
                    shape.id(),
                    shape.source_location(),
                    first.source_location(),
                )),
                None => {
                    seen.insert(key, shape);
                }
            }
        }
        for shape in own_shapes(model) {
            let mut members: HashMap<String, MemberView<'_>> = HashMap::new();
            for member in shape.members().iter() {
                let key = member.name().to_ascii_lowercase();
                match members.get(&key) {
                    Some(first) => diagnostics.push(conflict(
                        format!(
                            "member `{}` of `{}` conflicts case-insensitively with `{}`",
                            member.name(),
                            shape.id(),
                            first.name()
                        ),
                        member.id(),
                        member.source_location(),
                        first.source_location(),
                    )),
                    None => {
                        members.insert(key, member);
                    }
                }
            }
        }
    }
}
