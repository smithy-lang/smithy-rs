/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Sets the endpoint parameters of each call to one operation. Generated clients have one such
// interceptor for each operation, named `<Operation>EndpointParamsInterceptor`.

use super::host_prefix::HostPrefix;
use super::params::{BoundEndpointParams, RuleParameter};
use super::value::RuleValue;
use crate::DynamicInput;
use aws_smithy_dynamic_client_api::endpoint::EndpointParams;
use aws_smithy_lang::endpoint_rules::{ContextParam, StaticContextParams};
use aws_smithy_lang::shape::OperationView;
use aws_smithy_lang::traits::TraitDecodeError;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::endpoint::EndpointResolverParams;
use aws_smithy_runtime_api::client::interceptors::context::BeforeSerializationInterceptorContextRef;
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_types::config_bag::ConfigBag;
use aws_smithy_types::DocumentV2;
use std::sync::Arc;

const REQUIRED: ShapeId = ShapeId::from_static("smithy.api#required");

// Each parameter starts at its default. The interceptor then applies the built-ins, the
// `EndpointParams` values, the `@contextParam` input members, and the `@staticContextParams`
// values, in that order. A later source overwrites an earlier one. That follows the rules engine
// spec, which ranks `@staticContextParams` as more specific than `@contextParam`:
// https://smithy.io/2.0/additional-specs/rules-engine/parameters.html#binding-parameter-values
//
// TODO(dynamic-client): Bind `@operationContextParams` once the client evaluates JMESPath paths
// over the input.
#[derive(Debug)]
pub(crate) struct EndpointParamsInterceptor {
    // `None` when the service has no endpoint rules. Each call then stores empty params. Only an
    // endpoint resolver from a runtime plugin can resolve such a call.
    parameters: Option<Arc<[RuleParameter]>>,
    // `Err` holds the error of a binding trait that doesn't decode. Each call fails with it.
    bindings: Result<Bindings, Arc<TraitDecodeError>>,
    // The operation's host prefix, or `None` when it has no `@endpoint` trait. `Err` holds the
    // error from `HostPrefix::new`. Each call fails with it.
    host_prefix: Result<Option<HostPrefix>, String>,
    // The slot of the `AWS::Auth::AccountId` parameter, or `None` when the rules have no such
    // parameter. `read_before_execution` copies the slot into the params of each call, for the
    // resolver's `finalize_params`.
    #[cfg(feature = "aws")]
    account_id_slot: Option<usize>,
}

// The bindings of one operation, by parameter slot.
#[derive(Debug)]
struct Bindings {
    // The value of each `@staticContextParams` entry.
    statics: Vec<(usize, RuleValue)>,
    // Each `@contextParam` member.
    members: Vec<ContextMember>,
}

// An input member with `@contextParam`.
#[derive(Debug)]
struct ContextMember {
    slot: usize,
    name: String,
    // Whether the member has `@required`. Then a call with the member unset or blank fails, as
    // in generated clients.
    required: bool,
}

impl EndpointParamsInterceptor {
    pub(crate) fn new(
        parameters: Option<Arc<[RuleParameter]>>,
        operation: &OperationView<'_>,
    ) -> Self {
        let bindings =
            bindings(parameters.as_deref().unwrap_or_default(), operation).map_err(Arc::new);
        #[cfg(feature = "aws")]
        let account_id_slot = parameters
            .as_deref()
            .unwrap_or_default()
            .iter()
            .position(|parameter| parameter.built_in.as_deref() == Some("AWS::Auth::AccountId"));
        Self {
            parameters,
            bindings,
            host_prefix: HostPrefix::new(operation),
            #[cfg(feature = "aws")]
            account_id_slot,
        }
    }
}

// Reads the binding traits of `operation`. Skips a binding for a parameter the rules lack.
fn bindings(
    parameters: &[RuleParameter],
    operation: &OperationView<'_>,
) -> Result<Bindings, TraitDecodeError> {
    let slot = |name: &str| {
        parameters
            .iter()
            .position(|parameter| parameter.name == name)
    };
    let mut statics = Vec::new();
    if let Some(params) = operation.traits().get_as::<StaticContextParams>()? {
        for param in params.iter() {
            if let Some(slot) = slot(param.name()) {
                statics.push((slot, RuleValue::from(param.value())));
            }
        }
    }
    let mut members = Vec::new();
    for member in operation.input_shape().members().iter() {
        if let Some(param) = member.traits().get_as::<ContextParam>()? {
            if let Some(slot) = slot(param.name()) {
                members.push(ContextMember {
                    slot,
                    name: member.name().to_owned(),
                    required: member.has_trait(&REQUIRED),
                });
            }
        }
    }
    Ok(Bindings { statics, members })
}

impl Intercept for EndpointParamsInterceptor {
    fn name(&self) -> &'static str {
        "EndpointParamsInterceptor"
    }

    fn read_before_execution(
        &self,
        context: &BeforeSerializationInterceptorContextRef<'_>,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let input = context
            .input()
            .downcast_ref::<DynamicInput>()
            .expect("the input of a call is a `DynamicInput`");
        if let Some(host_prefix) = self.host_prefix.as_ref().map_err(|error| error.clone())? {
            let prefix = host_prefix.expand(input.members())?;
            cfg.interceptor_state().store_put(prefix);
        }
        let Some(parameters) = &self.parameters else {
            // The orchestrator panics when the interceptor state has no endpoint resolver params.
            // A service without rules has no parameters. The endpoint resolver that a runtime
            // plugin sets for such a service reads no parameters, so empty params are enough.
            cfg.interceptor_state()
                .store_put(EndpointResolverParams::new(()));
            return Ok(());
        };
        let bindings = self.bindings.as_ref().map_err(|error| error.clone())?;
        let mut params = BoundEndpointParams::defaults(parameters);
        #[cfg(feature = "aws")]
        {
            params.account_id_slot = self.account_id_slot;
        }
        params.apply_built_ins(cfg);
        params.apply(cfg.load::<EndpointParams>())?;
        let members = input.members().as_object();
        for ContextMember {
            slot,
            name: member,
            required,
        } in &bindings.members
        {
            let value = members.and_then(|members| members.get(member));
            let blank = match value {
                None | Some(DocumentV2::Null) => true,
                Some(DocumentV2::String(value)) => value.trim().is_empty(),
                Some(_) => false,
            };
            if *required && blank {
                return Err(format!(
                    "the input member `{member}` is required by the endpoint parameter `{}`, but \
                     it is unset or blank",
                    parameters[*slot].name
                )
                .into());
            }
            let value = match value {
                None | Some(DocumentV2::Null) => continue,
                Some(DocumentV2::String(value)) => RuleValue::String(value.clone().into()),
                Some(DocumentV2::Bool(value)) => RuleValue::Bool(*value),
                Some(_) => {
                    return Err(format!(
                        "the endpoint parameter `{}` takes a string or a boolean, but the input \
                         member `{member}` holds another type",
                        parameters[*slot].name
                    )
                    .into())
                }
            };
            params.values[*slot] = Some(value);
        }
        // The static values come last, because the rules engine spec makes them more specific
        // than an input member.
        for (slot, value) in &bindings.statics {
            params.values[*slot] = Some(value.clone());
        }
        cfg.interceptor_state()
            .store_put(EndpointResolverParams::new(params));
        Ok(())
    }
}
