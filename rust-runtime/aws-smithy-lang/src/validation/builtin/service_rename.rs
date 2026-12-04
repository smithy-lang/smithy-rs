/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{conflict, error, own_shapes};
use crate::diagnostic::{escape_pointer_token, DiagnosticCode, SourceLocation};
use crate::model::Model;
use crate::shape_id::ShapeId;
use crate::validation::{DiagnosticSink, Validator};
use std::collections::HashMap;

/// Service `rename` keys resolve to root shapes, and values are valid, case-insensitively unique
/// identifiers. Full service-closure eligibility rules are not checked.
pub(super) struct ServiceRename;

impl Validator for ServiceRename {
    fn name(&self) -> &str {
        "ServiceRename"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        for service in own_shapes(model).filter_map(|s| s.as_service()) {
            let mut names: HashMap<String, (&ShapeId, SourceLocation)> = HashMap::new();
            for (id, name) in service.rename() {
                let location = service
                    .source_location()
                    .child(&format!("/rename/{}", escape_pointer_token(id.as_str())));
                if id.is_member() || !model.contains_shape(id) {
                    diagnostics.push(error(
                        DiagnosticCode::UnresolvedReference,
                        format!("rename key `{id}` does not resolve to a root shape"),
                        service.id(),
                        &location,
                    ));
                }
                if !ShapeId::is_valid_identifier(name) {
                    diagnostics.push(error(
                        DiagnosticCode::InvalidProperty,
                        format!("rename of `{id}` to `{name}` is not a valid identifier"),
                        service.id(),
                        &location,
                    ));
                    continue;
                }
                match names.get(&name.to_ascii_lowercase()) {
                    Some((first, first_location)) => diagnostics.push(conflict(
                        format!(
                            "`{id}` and `{first}` are renamed to case-insensitively equal names"
                        ),
                        service.id(),
                        &location,
                        first_location,
                    )),
                    None => {
                        names.insert(name.to_ascii_lowercase(), (id, location));
                    }
                }
            }
        }
    }
}
