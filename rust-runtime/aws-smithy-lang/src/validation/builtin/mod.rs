/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! The built-in `StructuralV1` validators.
//!
//! Each validator checks the model's own shapes (the embedded prelude is trusted; a unit test
//! checks that it passes) through the same public views a custom validator uses. The rules that
//! make views infallible run earlier, as critical checks in the assembler.

mod case_conflict;
mod enum_members;
mod error_target;
mod length_trait;
mod map_key;
mod service_rename;
mod trait_definition;
mod union_members;
mod unit_target;

use crate::diagnostic::{Diagnostic, DiagnosticCode, SourceLocation};
use crate::model::Model;
use crate::shape::ShapeView;
use crate::shape_id::ShapeId;
use crate::validation::{DiagnosticSink, Validator};
use std::sync::Arc;

use case_conflict::CaseConflict;
use enum_members::EnumMembers;
use error_target::ErrorTarget;
use length_trait::LengthTrait;
use map_key::MapKey;
use service_rename::ServiceRename;
use trait_definition::TraitDefinition;
use union_members::UnionMembers;
use unit_target::UnitTarget;

/// The built-in validators, in the order they run.
pub(crate) fn builtin_validators(require_trait_definitions: bool) -> Vec<Arc<dyn Validator>> {
    vec![
        Arc::new(CaseConflict),
        Arc::new(TraitDefinition {
            require_definitions: require_trait_definitions,
        }),
        Arc::new(MapKey),
        Arc::new(UnionMembers),
        Arc::new(EnumMembers),
        Arc::new(UnitTarget),
        Arc::new(ErrorTarget),
        Arc::new(ServiceRename),
        Arc::new(LengthTrait),
    ]
}

fn error(
    code: DiagnosticCode,
    message: String,
    id: &ShapeId,
    location: &SourceLocation,
) -> Diagnostic {
    Diagnostic::error(code, message)
        .with_shape_id(id.clone())
        .with_source_location(location.clone())
}

fn own_shapes(model: &Model) -> impl Iterator<Item = ShapeView<'_>> {
    model.non_prelude_shapes()
}

fn conflict(
    message: String,
    id: &ShapeId,
    location: &SourceLocation,
    first: &SourceLocation,
) -> Diagnostic {
    error(DiagnosticCode::CaseConflict, message, id, location).with_related(first.clone())
}

fn require_members(shape: ShapeView<'_>, diagnostics: &mut DiagnosticSink<'_>) {
    if shape.members().is_empty() {
        diagnostics.push(error(
            DiagnosticCode::InvalidShape,
            format!(
                "{} `{}` must have at least one member",
                shape.shape_type(),
                shape.id()
            ),
            shape.id(),
            shape.source_location(),
        ));
    }
}
