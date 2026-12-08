/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The host prefix of an operation with `@endpoint(hostPrefix)`. Each call puts the expanded prefix
// in front of the endpoint host, as the generated `<Operation>EndpointParamsInterceptor` does.

use crate::endpoint_lib::diagnostic::DiagnosticCollector;
use crate::endpoint_lib::host::is_valid_host_label;
use aws_smithy_lang::shape::OperationView;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::client::endpoint::EndpointPrefix;
use aws_smithy_types::DocumentV2;

const ENDPOINT: ShapeId = ShapeId::from_static("smithy.api#endpoint");
const HOST_LABEL: ShapeId = ShapeId::from_static("smithy.api#hostLabel");

// The `hostPrefix` template of one operation, split into its parts.
#[derive(Debug)]
pub(crate) struct HostPrefix {
    parts: Vec<Part>,
}

#[derive(Debug)]
enum Part {
    Literal(String),
    // The name of the `@hostLabel` input member that fills the label.
    Label(String),
}

impl HostPrefix {
    // Reads the `@endpoint` trait of `operation`. Returns `None` when the operation has none.
    // Fails when the trait has no `hostPrefix`, when the template doesn't parse, or when a label
    // matches no `@hostLabel` input member.
    //
    // TODO(aws-smithy-lang): Decode `@endpoint` with `get_trait_as`, once the crate has a
    // `TraitCodec` for it. This code reads `hostPrefix` from the trait's node by hand. With a
    // codec type, here named `EndpointTrait`, the read becomes:
    //
    //     operation
    //         .get_trait_as::<EndpointTrait>()?
    //         .map(|endpoint| endpoint.host_prefix())
    pub(crate) fn new(operation: &OperationView<'_>) -> Result<Option<Self>, String> {
        let Some(endpoint) = operation.get_trait(&ENDPOINT) else {
            return Ok(None);
        };
        let template = endpoint
            .as_object()
            .and_then(|endpoint| endpoint.get("hostPrefix"))
            .and_then(|host_prefix| host_prefix.as_str())
            .ok_or_else(|| {
                format!(
                    "the `@endpoint` trait of operation `{}` has no `hostPrefix`",
                    operation.id()
                )
            })?;
        let input = operation.input_shape();
        let mut parts = Vec::new();
        let mut rest = template;
        while !rest.is_empty() {
            let Some(start) = rest.find('{') else {
                parts.push(Part::Literal(rest.to_owned()));
                break;
            };
            if start > 0 {
                parts.push(Part::Literal(rest[..start].to_owned()));
            }
            let invalid = || {
                format!(
                    "the `hostPrefix` `{template}` of operation `{}` has an invalid label",
                    operation.id()
                )
            };
            let end = rest[start..].find('}').ok_or_else(invalid)? + start;
            let label = &rest[start + 1..end];
            if !input
                .member(label)
                .is_some_and(|member| member.has_trait(&HOST_LABEL))
            {
                return Err(format!(
                    "the `hostPrefix` `{template}` of operation `{}` has the label `{label}`, \
                     and the input has no `@hostLabel` member by that name",
                    operation.id()
                ));
            }
            parts.push(Part::Label(label.to_owned()));
            rest = &rest[end + 1..];
        }
        Ok(Some(Self { parts }))
    }

    // Expands the template with the input `members`. Fails when a label member is unset, empty,
    // not a string, or not a valid host label, or when the expanded prefix isn't valid in a host.
    pub(crate) fn expand(&self, members: &DocumentV2) -> Result<EndpointPrefix, String> {
        let mut prefix = String::new();
        for part in &self.parts {
            match part {
                Part::Literal(literal) => prefix.push_str(literal),
                Part::Label(member) => {
                    let value = members
                        .as_object()
                        .and_then(|members| members.get(member))
                        .and_then(DocumentV2::as_string)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| {
                            format!(
                                "the input member `{member}` is unset or empty, but the host \
                                 prefix needs it"
                            )
                        })?;
                    // Generated clients check each label the same way.
                    if !is_valid_host_label(value, false, &mut DiagnosticCollector::new()) {
                        return Err(format!(
                            "the input member `{member}` is not a valid host label"
                        ));
                    }
                    prefix.push_str(value);
                }
            }
        }
        EndpointPrefix::new(prefix).map_err(|error| error.to_string())
    }
}
