/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Lowers a parsed IDL document into the crate's typed [`Document`].
//!
//! Each shape is desugared into the generic JSON AST shape layout (a [`Node`] object with
//! `type`, `traits`, members, and `{"target": ...}` references) and handed to the same
//! [`AstConverter`] the JSON loader uses, so validation of shape bodies, references, and
//! traits is identical for both representations. Lowering only resolves shape IDs and
//! expands IDL sugar: documentation comments, omitted trait values, enum and default value
//! assignments, inline operation input/output, and resource-bound target elision.
//!
//! Positions follow the semantic location policy shared with the JSON loader: an object
//! value is located at its key, a string in an array at itself, an object in an array at its
//! first key, and every other value at the closest enclosing position.

use super::resolve::{resolve_metadata, suffixes, DeclarationIndex, ResourceBindings, Scope};
use super::syntax::{
    Annotations, ApplySyntax, IdlDocument, MemberNameSyntax, MemberSyntax, NodeSyntax,
    PropertySyntax, PropertyValueSyntax, ShapeBodySyntax, ShapeIdSyntax, ShapeKindSyntax,
    ShapeSyntax, Span, StatementSyntax, TraitValueSyntax,
};
use crate::assembler::{merge_trait_values, LoadedDocument};
use crate::ast_converter::{Apply, AstConverter, Entry};
use crate::diagnostic::{
    escape_pointer_token, Diagnostic, DiagnosticCode, DiagnosticSet, LoadError, Position,
    SourceLocation,
};
use crate::json_loader::{Document, DocumentApply};
use crate::model::ModelData;
use crate::node::{Node, NodeObject, NodeValue};
use crate::prelude;
use crate::shape::{ShapeType, TraitMap};
use crate::shape_id::ShapeId;
use crate::traits;
use std::collections::HashSet;

const DEFAULT: &str = "smithy.api#default";

/// A `$name` member of a shape with mixins whose target no bound resource provides. The
/// assembler takes the target from the mixin member with the same name once mixins resolve.
pub(crate) struct ElidedMember {
    /// The member ID.
    pub(crate) id: ShapeId,
    /// Where the member is declared.
    pub(crate) location: SourceLocation,
    /// The traits written on the member, which are applied traits.
    pub(crate) traits: TraitMap,
    /// The trait the member's `= value` assignment (`ValueAssignment` in the IDL grammar)
    /// applies, `@default`, if it has one. As in the reference implementation, it is part of the
    /// definition that writes it rather than an applied trait.
    pub(crate) value_assignment: TraitMap,
}

/// A `$name` member whose target comes from a mixin, as [`Lowerer::elided_member`] receives it.
struct ElidedSyntax<'a> {
    /// The absolute ID of the shape that declares it.
    container: &'a str,
    name: &'a str,
    /// The `traits` object of the traits written on the member.
    traits: Option<Node>,
    /// A `traits` object with the trait the member's `= value` assignment applies, if it has one.
    value_assignment: Option<Node>,
    pointer: String,
    span: Span,
}

/// An unquoted node value that was resolved to an absolute shape ID string.
pub(crate) struct PendingSyntacticId {
    id: String,
    location: SourceLocation,
}

impl PendingSyntacticId {
    /// A [`SyntacticShapeIdTarget`](DiagnosticCode::SyntacticShapeIdTarget) warning if the ID
    /// does not resolve in the assembled model.
    pub(crate) fn check(self, data: &ModelData) -> Option<Diagnostic> {
        let resolves = ShapeId::new(&self.id).is_ok_and(|id| match data.root(&id) {
            None => false,
            Some(shape) => match id.member() {
                None => true,
                Some(name) => shape.members().any(|member| member.name() == name),
            },
        });
        (!resolves).then(|| {
            Diagnostic::warning(
                DiagnosticCode::SyntacticShapeIdTarget,
                format!(
                    "syntactic shape ID `{}` does not target a shape; quote the value if it is \
                     meant to be a string",
                    self.id
                ),
            )
            .with_source_location(self.location)
        })
    }
}

/// Lowers one parsed document. Every relative shape ID is resolved against `index`.
pub(crate) fn lower(
    document: &IdlDocument,
    index: &DeclarationIndex,
    max_diagnostics: usize,
) -> Result<LoadedDocument, LoadError> {
    let mut lowerer = Lowerer {
        document,
        index,
        converter: AstConverter::new(document.source.clone(), max_diagnostics),
        syntactic_ids: Vec::new(),
        definition_traits: HashSet::new(),
        elided_members: Vec::new(),
        output: Document::default(),
    };
    lowerer.controls()?;
    lowerer.metadata();
    if let Some(scope) = Scope::new(document, index) {
        lowerer.statements(&scope);
    }
    let Lowerer {
        converter,
        syntactic_ids,
        definition_traits,
        elided_members,
        output,
        ..
    } = lowerer;
    let diagnostics = converter.into_diagnostics();
    if diagnostics.has_errors() {
        return Err(LoadError::invalid_model(diagnostics));
    }
    Ok(LoadedDocument {
        document: output,
        diagnostics,
        syntactic_ids,
        definition_traits,
        elided_members,
    })
}

/// How a structure's elided (`$name`) members find their targets.
enum Binding<'a> {
    /// No `for` clause.
    None,
    /// The `for` clause was already reported as invalid.
    Invalid,
    /// Bound to a resource with these identifiers and properties.
    Resource(String, Option<&'a ResourceBindings>),
}

/// Where an elided member's target comes from.
enum Elision {
    /// The bound resource's identifier or property.
    Resource(Node),
    /// A mixin member, once the assembler resolves mixins.
    Mixin,
    /// Nowhere; already reported.
    Failed,
}

struct Lowerer<'a> {
    document: &'a IdlDocument,
    index: &'a DeclarationIndex,
    converter: AstConverter,
    syntactic_ids: Vec<PendingSyntacticId>,
    /// Traits set by value assignments, which the Smithy reference implementation treats as part of
    /// the definition rather than as applied traits (see the assembler's `Merge`).
    definition_traits: HashSet<(ShapeId, ShapeId)>,
    elided_members: Vec<ElidedMember>,
    output: Document,
}

impl<'a> Lowerer<'a> {
    fn position(&self, span: Span) -> Option<Position> {
        Some(self.document.position(span))
    }

    /// A location without a semantic pointer, for syntax with no model counterpart.
    fn located(&self, span: Span) -> SourceLocation {
        SourceLocation::at_position(self.document.source.clone(), self.document.position(span))
    }

    fn at(&self, pointer: String, span: Span) -> SourceLocation {
        self.converter.at(pointer, self.position(span))
    }

    // --- Controls and metadata --------------------------------------------------------------

    fn controls(&mut self) -> Result<(), LoadError> {
        for (key, value) in &self.document.controls {
            let location = self.located(key.span);
            match key.value.as_str() {
                "version" => match value {
                    NodeSyntax::String(version)
                        if matches!(version.value.as_str(), "2" | "2.0") => {}
                    NodeSyntax::String(version) => {
                        let location = self.located(version.span);
                        let message = if is_version(&version.value) {
                            format!(
                                "unsupported Smithy version `{}`; only `2` and `2.0` are supported",
                                version.value
                            )
                        } else {
                            format!(
                                "`$version` value `{}` is not a version number; only `2` and \
                                 `2.0` are supported",
                                version.value
                            )
                        };
                        // Other diagnostics may be artifacts of a different grammar.
                        let mut only = DiagnosticSet::default();
                        only.push(Diagnostic::error_at(
                            DiagnosticCode::UnsupportedVersion,
                            message,
                            Some(location),
                        ));
                        return Err(LoadError::invalid_model(only));
                    }
                    other => self.converter.error(
                        DiagnosticCode::InvalidProperty,
                        format!("`$version` must be a string, found {}", type_name(other)),
                        location,
                    ),
                },
                "operationInputSuffix" | "operationOutputSuffix" => {
                    if !matches!(value, NodeSyntax::String(_)) {
                        self.converter.error(
                            DiagnosticCode::InvalidProperty,
                            format!(
                                "`${}` must be a string, found {}",
                                key.value,
                                type_name(value)
                            ),
                            location,
                        );
                    }
                }
                other => self.converter.push(
                    Diagnostic::warning(
                        DiagnosticCode::UnknownProperty,
                        format!("ignoring unknown control statement `${other}`"),
                    )
                    .with_source_location(location),
                ),
            }
        }
        Ok(())
    }

    fn metadata(&mut self) {
        let Some(first) = self.document.metadata.first() else {
            return;
        };
        let first = self.position(first.key.span);
        let mut object = NodeObject::new();
        for statement in &self.document.metadata {
            let value = self
                .node(None, &statement.value)
                .with_position(self.position(statement.key.span));
            object.insert(statement.key.value.clone(), value);
        }
        let mut node = Node::from(object);
        node.assign_locations(
            self.converter.source(),
            &mut String::from("/metadata"),
            first,
        );
        if let NodeValue::Object(metadata) = node.into_value() {
            self.output.metadata = metadata;
        }
    }

    // --- Nodes and traits -------------------------------------------------------------------

    /// Lowers a node value. `scope` is `None` in the metadata section.
    fn node(&mut self, scope: Option<&Scope<'_>>, node: &NodeSyntax) -> Node {
        match node {
            NodeSyntax::Null(_) => Node::null(),
            NodeSyntax::Bool(value, _) => Node::from(*value),
            NodeSyntax::Number(value) => Node::from(value.value),
            NodeSyntax::String(value) => {
                Node::from(value.value.clone()).with_position(self.position(value.span))
            }
            NodeSyntax::SyntacticShapeId(id) => {
                let resolved = match scope {
                    Some(scope) => scope.resolve(id),
                    None => resolve_metadata(id),
                };
                self.syntactic_ids.push(PendingSyntacticId {
                    id: resolved.clone(),
                    location: self.located(id.span),
                });
                Node::from(resolved).with_position(self.position(id.span))
            }
            NodeSyntax::Array(values, _) => Node::from(
                values
                    .iter()
                    .map(|value| self.node(scope, value))
                    .collect::<Vec<_>>(),
            ),
            NodeSyntax::Object(entries, _) => {
                let first = entries.first().and_then(|(key, _)| self.position(key.span));
                let mut object = NodeObject::new();
                for (key, value) in entries {
                    let value = self
                        .node(scope, value)
                        .with_position(self.position(key.span));
                    object.insert(key.value.clone(), value);
                }
                Node::from(object).with_position(first)
            }
        }
    }

    /// The value of a trait applied without one: `{}` for structure and map traits (and for
    /// traits without a known definition, following Smithy Java), `[]` for list traits, and
    /// `null` otherwise.
    fn omitted(&self, id: &str) -> Node {
        match self.index.kind(id) {
            None | Some(ShapeType::Structure | ShapeType::Map) => Node::from(NodeObject::new()),
            Some(ShapeType::List) => Node::from(Vec::new()),
            Some(_) => Node::null(),
        }
    }

    /// The `traits` object of a shape or member, or `None` when it has none.
    ///
    /// `synthesized` holds the traits that `= value` assignments and inline I/O apply, applied
    /// after the explicit traits.
    fn traits(
        &mut self,
        scope: &Scope<'_>,
        annotations: &Annotations,
        synthesized: Vec<(String, Node)>,
        pointer: &dyn Fn() -> String,
    ) -> Option<Node> {
        let mut first = None;
        let mut object = NodeObject::new();
        if let Some(documentation) = &annotations.documentation {
            let position = self.position(documentation.span);
            first = first.or(position);
            object.insert(
                traits::DOCUMENTATION.as_str(),
                Node::from(documentation.value.clone()).with_position(position),
            );
        }
        for applied in &annotations.traits {
            let id = scope.resolve(&applied.id);
            let value = match &applied.value {
                TraitValueSyntax::Omitted { at } => {
                    self.omitted(&id).with_position(self.position(*at))
                }
                TraitValueSyntax::Explicit(value) => self
                    .node(Some(scope), value)
                    .with_position(self.position(applied.span)),
            };
            first = first.or(value.position());
            self.apply_trait(&mut object, id, value, pointer);
        }
        for (id, value) in synthesized {
            first = first.or(value.position());
            self.apply_trait(&mut object, id, value, pointer);
        }
        (!object.is_empty()).then(|| Node::from(object).with_position(first))
    }

    /// Adds a trait, merging a repeated application with the assembler's trait rules.
    fn apply_trait(
        &mut self,
        traits: &mut NodeObject,
        id: String,
        value: Node,
        pointer: &dyn Fn() -> String,
    ) {
        let Some(previous) = traits.get(&id) else {
            traits.insert(id, value);
            return;
        };
        let location = self.converter.at(
            format!("{}/traits/{}", pointer(), escape_pointer_token(&id)),
            value.position(),
        );
        let merged = merge_trait_values(previous, value, |_, _| {
            Diagnostic::error(
                DiagnosticCode::TraitConflict,
                format!("conflicting `{id}` trait values"),
            )
            .with_source_location(location)
        });
        match merged {
            Ok(Some(merged)) => {
                traits.insert(id, merged);
            }
            Ok(None) => {}
            Err(diagnostic) => self.converter.push(diagnostic),
        }
    }

    /// `[{"target": ...}, ...]` for a `with [...]` clause.
    fn mixins(&mut self, scope: &Scope<'_>, mixins: &[ShapeIdSyntax]) -> Option<Node> {
        let first = self.position(mixins.first()?.span);
        let values = mixins
            .iter()
            .map(|id| {
                let position = self.position(id.span);
                let target = Node::from(scope.resolve(id)).with_position(position);
                Node::from(NodeObject::from_iter([("target", target)])).with_position(position)
            })
            .collect::<Vec<_>>();
        Some(Node::from(values).with_position(first))
    }

    // --- Shapes -----------------------------------------------------------------------------

    fn statements(&mut self, scope: &Scope<'_>) {
        for statement in &self.document.statements {
            match statement {
                StatementSyntax::Apply(apply) => self.apply(scope, apply),
                StatementSyntax::Shape(shape) => self.shape(scope, shape),
            }
        }
    }

    fn apply(&mut self, scope: &Scope<'_>, apply: &ApplySyntax) {
        let target = scope.resolve(&apply.target);
        let annotations = Annotations {
            documentation: None,
            traits: apply.traits.clone(),
        };
        let pointer = shape_pointer(&target);
        let traits = self.traits(scope, &annotations, Vec::new(), &|| pointer.clone());
        // The JSON AST form of the statement, so both forms of `apply` are converted alike.
        let mut object = NodeObject::new();
        object.insert(
            "type",
            Node::from("apply").with_position(self.position(apply.span)),
        );
        if let Some(traits) = traits {
            object.insert("traits", traits);
        }
        let node = Node::from(object).with_position(self.position(apply.target.span));
        let Some(Entry::Apply(apply)) = self.converter.convert_entry(&target, node) else {
            return;
        };
        // Like the reference implementation, a statement outside the prelude namespace cannot
        // apply traits to any shape in it, even one a model adds, with or without the prelude.
        let namespace = self.document.namespace.as_ref().map(|n| n.value.as_str());
        if namespace != Some(prelude::NAMESPACE) && apply.target.namespace() == prelude::NAMESPACE {
            for (id, value) in &apply.traits {
                self.converter.push(
                    Diagnostic::error(
                        DiagnosticCode::PreludeConflict,
                        format!(
                            "cannot apply `{id}` to the immutable prelude shape `{}`",
                            apply.target
                        ),
                    )
                    .with_shape_id(apply.target.clone())
                    .with_source_location(value.source_location().clone()),
                );
            }
            return;
        }
        let shapes_before = self.output.shapes.len();
        self.output.applies.push(DocumentApply {
            shapes_before,
            apply,
        });
    }

    fn shape(&mut self, scope: &Scope<'_>, shape: &ShapeSyntax) {
        let id = scope.local(&shape.name.value);
        let pointer = shape_pointer(&id);
        let mut object = NodeObject::new();
        object.insert(
            "type",
            Node::from(shape.kind.as_str()).with_position(self.position(shape.span)),
        );
        if let Some(traits) =
            self.traits(scope, &shape.annotations, Vec::new(), &|| pointer.clone())
        {
            object.insert("traits", traits);
        }
        if let Some(mixins) = self.mixins(scope, &shape.mixins) {
            object.insert("mixins", mixins);
        }
        match &shape.body {
            ShapeBodySyntax::None => {}
            ShapeBodySyntax::Members(members) => {
                let binding = self.binding(scope, shape.resource.as_ref());
                let entries = self.members(
                    scope,
                    &id,
                    shape.kind,
                    members,
                    &binding,
                    !shape.mixins.is_empty(),
                    &pointer,
                );
                if matches!(
                    shape.kind,
                    ShapeKindSyntax::List | ShapeKindSyntax::Set | ShapeKindSyntax::Map
                ) {
                    for (name, member) in entries {
                        object.insert(name, member);
                    }
                } else {
                    let first = entries.first().and_then(|(_, member)| member.position());
                    let members: NodeObject = entries.into_iter().collect();
                    object.insert("members", Node::from(members).with_position(first));
                }
            }
            ShapeBodySyntax::Properties(properties) => {
                if shape.kind == ShapeKindSyntax::Operation {
                    self.inline_shapes(scope, shape, properties);
                }
                for property in properties {
                    let value = match &property.value {
                        PropertyValueSyntax::Node(value) => {
                            self.property(scope, shape.kind, &property.name.value, value)
                        }
                        PropertyValueSyntax::InlineStructure { span, .. } => {
                            let Some(suffix) = self.inline_suffix(property) else {
                                continue;
                            };
                            let generated = format!("{id}{suffix}");
                            let position = self.position(*span);
                            let target = Node::from(generated).with_position(position);
                            Node::from(NodeObject::from_iter([("target", target)]))
                        }
                    };
                    object.insert(
                        property.name.value.clone(),
                        value.with_position(self.position(property.name.span)),
                    );
                }
            }
        }
        let node = Node::from(object).with_position(self.position(shape.name.span));
        self.convert(id, node, shape.name.span);
    }

    /// Converts a lowered shape node and adds it to the document.
    fn convert(&mut self, id: String, node: Node, span: Span) {
        if self.output.shapes.contains_key(id.as_str()) {
            // Explicit duplicates are syntax errors; this is a generated inline shape
            // colliding with a declaration in the same file.
            let location = self.at(shape_pointer(&id), span);
            self.converter.error(
                DiagnosticCode::ShapeConflict,
                format!("`{id}` is defined more than once in this file"),
                location,
            );
            return;
        }
        if let Some(Entry::Shape(shape)) = self.converter.convert_entry(&id, node) {
            self.output.shapes.insert(shape.id().clone(), shape);
        }
    }

    /// Resolves a `for` clause.
    fn binding(&mut self, scope: &Scope<'_>, resource: Option<&ShapeIdSyntax>) -> Binding<'a> {
        let Some(resource) = resource else {
            return Binding::None;
        };
        let id = scope.resolve(resource);
        let index = self.index;
        if index.kind(&id) == Some(ShapeType::Resource) {
            let bindings = index.resource(&id);
            Binding::Resource(id, bindings)
        } else {
            self.converter.error(
                DiagnosticCode::InvalidTarget,
                format!("`for` must reference a resource, but `{id}` is not a resource"),
                self.located(resource.span),
            );
            Binding::Invalid
        }
    }

    /// Lowers members to `(name, {"target": ..., "traits": ...})` entries. `container` is the
    /// absolute ID of the shape that declares them.
    #[allow(clippy::too_many_arguments)]
    fn members(
        &mut self,
        scope: &Scope<'_>,
        container: &str,
        kind: ShapeKindSyntax,
        members: &[MemberSyntax],
        binding: &Binding<'_>,
        has_mixins: bool,
        pointer: &str,
    ) -> Vec<(String, Node)> {
        let is_enum = matches!(kind, ShapeKindSyntax::Enum | ShapeKindSyntax::IntEnum);
        let top_level = matches!(
            kind,
            ShapeKindSyntax::List | ShapeKindSyntax::Set | ShapeKindSyntax::Map
        );
        let mut entries = Vec::with_capacity(members.len());
        for member in members {
            let name = member.name.value();
            let name_span = member.name.span();
            // Pointers are only needed for diagnostics, so they are built on demand.
            let member_pointer = || {
                if top_level {
                    format!("{pointer}/{}", escape_pointer_token(name))
                } else {
                    format!("{pointer}/members/{}", escape_pointer_token(name))
                }
            };
            let mut from_mixin = false;
            let target = match (&member.target, &member.name) {
                (Some(target), _) => Some(
                    Node::from(scope.resolve(target)).with_position(self.position(target.span)),
                ),
                (None, _) if is_enum => {
                    Some(Node::from(prelude::UNIT.as_str()).with_position(self.position(name_span)))
                }
                (None, MemberNameSyntax::Elided(_)) => {
                    match self.elided(binding, name, has_mixins, member_pointer(), name_span) {
                        Elision::Resource(target) => Some(target),
                        Elision::Mixin => {
                            from_mixin = true;
                            None
                        }
                        Elision::Failed => None,
                    }
                }
                (None, MemberNameSyntax::Named(_)) => {
                    // The parser requires a target for every other named member.
                    self.converter.error(
                        DiagnosticCode::MissingProperty,
                        format!("member `{name}` is missing a target"),
                        self.at(member_pointer(), name_span),
                    );
                    None
                }
            };
            let mut value_assignment = Vec::new();
            if let Some(value) = &member.value {
                let trait_id = if is_enum {
                    traits::ENUM_VALUE.as_str().to_owned()
                } else {
                    DEFAULT.to_owned()
                };
                let value = self
                    .node(Some(scope), value)
                    .with_position(self.position(value.span()));
                // An invalid ID is reported when the shape is converted. A `$name` member whose
                // target comes from a mixin keeps the assignment with its definition instead (see
                // `ElidedMember`).
                if let (false, Ok(member), Ok(trait_shape)) = (
                    from_mixin,
                    ShapeId::new(&format!("{container}${name}")),
                    ShapeId::new(&trait_id),
                ) {
                    self.definition_traits.insert((member, trait_shape));
                }
                value_assignment.push((trait_id, value));
            }
            let Some(target) = target else {
                if from_mixin {
                    // The assignment stays out of the written traits: it belongs to the
                    // definition, so a written trait with the same ID must not merge with it (see
                    // `ElidedMember`).
                    let no_annotations = Annotations {
                        documentation: None,
                        traits: Vec::new(),
                    };
                    let elided = ElidedSyntax {
                        container,
                        name,
                        traits: self.traits(
                            scope,
                            &member.annotations,
                            Vec::new(),
                            &member_pointer,
                        ),
                        value_assignment: self.traits(
                            scope,
                            &no_annotations,
                            value_assignment,
                            &member_pointer,
                        ),
                        pointer: member_pointer(),
                        span: name_span,
                    };
                    self.elided_member(elided);
                } else {
                    // The member has no target, so it isn't kept, but its written traits are still
                    // checked, as in the reference implementation. Its value assignment is left
                    // out, so it can't conflict with a written trait. The reference implementation
                    // never reports that conflict, on any member, because a written trait replaces
                    // the assignment. This crate still reports it for a declared member (see the
                    // known differences in `tests/fixtures/java/README.md`).
                    self.traits(scope, &member.annotations, Vec::new(), &member_pointer);
                }
                continue;
            };
            let traits = self.traits(
                scope,
                &member.annotations,
                value_assignment,
                &member_pointer,
            );
            let mut object = NodeObject::new();
            object.insert("target", target);
            if let Some(traits) = traits {
                object.insert("traits", traits);
            }
            entries.push((
                name.to_owned(),
                Node::from(object).with_position(self.position(name_span)),
            ));
        }
        entries
    }

    /// The target of a `$name` member, as in the reference implementation: the bound
    /// resource's property or identifier with that name (see [`ResourceBindings::target`]), or
    /// else (for a shape with mixins) the mixin member with that name.
    fn elided(
        &mut self,
        binding: &Binding<'_>,
        name: &str,
        has_mixins: bool,
        pointer: String,
        span: Span,
    ) -> Elision {
        let message = match binding {
            Binding::Resource(_, Some(bindings)) if bindings.target(name).is_some() => {
                let target = bindings.target(name).expect("checked above").to_owned();
                return Elision::Resource(Node::from(target).with_position(self.position(span)));
            }
            // Already reported.
            Binding::Invalid => return Elision::Failed,
            _ if has_mixins => return Elision::Mixin,
            Binding::Resource(resource, _) => format!(
                "cannot elide the target of `${name}`: resource `{resource}` has no identifier \
                 or property named `{name}`"
            ),
            Binding::None => {
                format!("cannot elide the target of `${name}` without a `for` resource binding")
            }
        };
        self.converter.error(
            DiagnosticCode::InvalidProperty,
            message,
            self.at(pointer, span),
        );
        Elision::Failed
    }

    /// Records a `$name` member whose target comes from a mixin. Its traits are converted as
    /// the traits of an `apply` to the member, which the assembler merges like the traits written
    /// on any other member.
    fn elided_member(&mut self, elided: ElidedSyntax<'_>) {
        let ElidedSyntax {
            container,
            name,
            traits,
            value_assignment,
            pointer,
            span,
        } = elided;
        let id = format!("{container}${name}");
        let location = self.at(pointer, span);
        let written = self.as_apply(&id, traits, span);
        let value_assignment = self.as_apply(&id, value_assignment, span);
        if let (Some(written), Some(value_assignment)) = (written, value_assignment) {
            self.elided_members.push(ElidedMember {
                id: written.target,
                location,
                traits: written.traits,
                value_assignment: value_assignment.traits,
            });
        }
    }

    /// Converts a `traits` object as the traits of an `apply` to `id`, which gives them their
    /// locations and checks them like any other traits.
    fn as_apply(&mut self, id: &str, traits: Option<Node>, span: Span) -> Option<Apply> {
        let mut object = NodeObject::new();
        object.insert(
            "type",
            Node::from("apply").with_position(self.position(span)),
        );
        if let Some(traits) = traits {
            object.insert("traits", traits);
        }
        let node = Node::from(object).with_position(self.position(span));
        match self.converter.convert_entry(id, node) {
            Some(Entry::Apply(apply)) => Some(apply),
            _ => None,
        }
    }

    // --- Entity properties ------------------------------------------------------------------

    /// Lowers a service, resource, or operation property to its JSON AST form.
    fn property(
        &mut self,
        scope: &Scope<'_>,
        kind: ShapeKindSyntax,
        name: &str,
        value: &NodeSyntax,
    ) -> Node {
        use ShapeKindSyntax::{Operation, Resource, Service};
        match (kind, name) {
            (Service, "operations" | "resources" | "errors")
            | (Resource, "operations" | "collectionOperations" | "resources")
            | (Operation, "errors") => match value {
                NodeSyntax::Array(values, _) => Node::from(
                    values
                        .iter()
                        .map(|value| self.reference(scope, value))
                        .collect::<Vec<_>>(),
                ),
                other => self.node(Some(scope), other),
            },
            (Resource, "create" | "put" | "read" | "update" | "delete" | "list")
            | (Operation, "input" | "output") => self.reference(scope, value),
            (Resource, "identifiers" | "properties") => match value {
                NodeSyntax::Object(entries, _) => {
                    let first = entries.first().and_then(|(key, _)| self.position(key.span));
                    let mut object = NodeObject::new();
                    for (key, value) in entries {
                        let value = self
                            .reference(scope, value)
                            .with_position(self.position(key.span));
                        object.insert(key.value.clone(), value);
                    }
                    Node::from(object).with_position(first)
                }
                other => self.node(Some(scope), other),
            },
            // Plain values (`version`, `rename`) and unknown properties, which the converter
            // reports.
            _ => self.node(Some(scope), value),
        }
    }

    /// `{"target": ...}` for a reference. A value that is not a shape ID is kept so the
    /// converter reports it.
    fn reference(&mut self, scope: &Scope<'_>, value: &NodeSyntax) -> Node {
        let target = match scope.reference(value) {
            Some(target) => Node::from(target).with_position(self.position(value.span())),
            None => self.node(Some(scope), value),
        };
        let position = target.position();
        Node::from(NodeObject::from_iter([("target", target)])).with_position(position)
    }

    /// The generated-name suffix of an inline `input` or `output` property.
    fn inline_suffix(&self, property: &PropertySyntax) -> Option<&'a str> {
        let (input, output) = suffixes(self.document);
        match property.name.value.as_str() {
            "input" => Some(input),
            "output" => Some(output),
            _ => None,
        }
    }

    /// Converts an operation's inline input, then output, structures, matching Smithy Java's
    /// load order (both precede the operation itself).
    fn inline_shapes(
        &mut self,
        scope: &Scope<'_>,
        shape: &ShapeSyntax,
        properties: &[PropertySyntax],
    ) {
        for name in ["input", "output"] {
            for property in properties {
                if property.name.value == name {
                    self.inline_shape(scope, shape, property);
                }
            }
        }
        for property in properties {
            if matches!(property.value, PropertyValueSyntax::InlineStructure { .. })
                && self.inline_suffix(property).is_none()
            {
                self.converter.error(
                    DiagnosticCode::InvalidProperty,
                    format!(
                        "only `input` and `output` can be defined inline, not `{}`",
                        property.name.value
                    ),
                    self.at(
                        format!(
                            "{}/{}",
                            shape_pointer(&scope.local(&shape.name.value)),
                            escape_pointer_token(&property.name.value)
                        ),
                        property.name.span,
                    ),
                );
            }
        }
    }

    fn inline_shape(
        &mut self,
        scope: &Scope<'_>,
        operation: &ShapeSyntax,
        property: &PropertySyntax,
    ) {
        let PropertyValueSyntax::InlineStructure {
            annotations,
            members,
            resource,
            mixins,
            span,
        } = &property.value
        else {
            return;
        };
        let Some(suffix) = self.inline_suffix(property) else {
            return;
        };
        let id = format!("{}{suffix}", scope.local(&operation.name.value));
        let pointer = shape_pointer(&id);
        let position = self.position(*span);
        let marker = if property.name.value == "input" {
            traits::INPUT.as_str().to_owned()
        } else {
            traits::OUTPUT.as_str().to_owned()
        };
        let mut object = NodeObject::new();
        object.insert("type", Node::from("structure").with_position(position));
        let synthesized = vec![(
            marker,
            Node::from(NodeObject::new()).with_position(position),
        )];
        if let Some(traits) = self.traits(scope, annotations, synthesized, &|| pointer.clone()) {
            object.insert("traits", traits);
        }
        if let Some(mixins) = self.mixins(scope, mixins) {
            object.insert("mixins", mixins);
        }
        let binding = self.binding(scope, resource.as_ref());
        let entries = self.members(
            scope,
            &id,
            ShapeKindSyntax::Structure,
            members,
            &binding,
            !mixins.is_empty(),
            &pointer,
        );
        let first = entries.first().and_then(|(_, member)| member.position());
        let members: NodeObject = entries.into_iter().collect();
        object.insert("members", Node::from(members).with_position(first));
        self.convert(id, Node::from(object).with_position(position), *span);
    }
}

fn shape_pointer(id: &str) -> String {
    format!("/shapes/{}", escape_pointer_token(id))
}

/// `1*DIGIT ["." 1*DIGIT]`
fn is_version(value: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match value.split_once('.') {
        Some((major, minor)) => digits(major) && digits(minor),
        None => digits(value),
    }
}

fn type_name(node: &NodeSyntax) -> &'static str {
    match node {
        NodeSyntax::Null(_) => "null",
        NodeSyntax::Bool(..) => "boolean",
        NodeSyntax::Number(_) => "number",
        NodeSyntax::String(_) | NodeSyntax::SyntacticShapeId(_) => "string",
        NodeSyntax::Array(..) => "array",
        NodeSyntax::Object(..) => "object",
    }
}
