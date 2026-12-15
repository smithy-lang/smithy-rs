/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{error, own_shapes};
use crate::diagnostic::DiagnosticCode;
use crate::model::Model;
use crate::shape_id::ShapeId;
use crate::traits;
use crate::validation::{DiagnosticSink, Validator};

/// Service and operation `errors` target structures with the `@error` trait.
pub(super) struct ErrorTarget;

impl Validator for ErrorTarget {
    fn name(&self) -> &str {
        "ErrorTarget"
    }

    fn validate(&self, model: &Model, diagnostics: &mut DiagnosticSink<'_>) {
        for shape in own_shapes(model) {
            let (errors, what): (Vec<&ShapeId>, _) = if let Some(service) = shape.as_service() {
                (service.common_errors().collect(), "service")
            } else if let Some(operation) = shape.as_operation() {
                (operation.direct_errors().collect(), "operation")
            } else {
                continue;
            };
            for (index, id) in errors.into_iter().enumerate() {
                let target = model
                    .expect_shape(id)
                    .expect("critical checks resolved errors");
                if !target.has_trait(&traits::ERROR) {
                    diagnostics.push(error(
                        DiagnosticCode::InvalidTarget,
                        format!(
                            "{what} `errors` must target an error structure, but `{id}` has no \
                             `@error` trait"
                        ),
                        shape.id(),
                        &shape
                            .source_location()
                            .child(&format!("/errors/{index}/target")),
                    ));
                }
            }
        }
    }
}
