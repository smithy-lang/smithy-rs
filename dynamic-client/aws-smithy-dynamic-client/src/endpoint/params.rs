/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The endpoint parameters of the rules, and the parameter values of one call. Generated clients
// get a `Params` struct with one field for each parameter.

use super::value::RuleValue;
use super::EndpointUrl;
use aws_smithy_dynamic_client_api::endpoint::{EndpointParamValue, EndpointParams};
use aws_smithy_lang::endpoint_rules::ParameterType;
use aws_smithy_types::config_bag::ConfigBag;
use std::fmt;
use std::sync::Arc;

// The built-ins that have their own setting, so `EndpointParams` can't set them.
const BUILT_INS_WITH_A_SETTING: &[&str] = &[
    // Set by `region(..)`.
    #[cfg(feature = "aws")]
    "AWS::Region",
    // Set by the `UseFips`, `UseDualStack`, and `AccountIdEndpointMode` keys.
    #[cfg(feature = "aws")]
    "AWS::UseFIPS",
    #[cfg(feature = "aws")]
    "AWS::UseDualStack",
    #[cfg(feature = "aws")]
    "AWS::Auth::AccountIdEndpointMode",
    // Set from the account ID of the resolved identity.
    #[cfg(feature = "aws")]
    "AWS::Auth::AccountId",
    // Set by `endpoint_url(..)`.
    "SDK::Endpoint",
];

// One parameter of the rules.
#[derive(Debug)]
pub(crate) struct RuleParameter {
    pub(crate) name: String,
    pub(crate) kind: ParameterType,
    pub(crate) built_in: Option<String>,
    pub(crate) required: bool,
    pub(crate) default: Option<RuleValue>,
    // Whether `EndpointParams` can set the parameter. It can set a `@clientContextParams` entry,
    // and a built-in that has no setting of its own.
    pub(crate) settable: bool,
}

impl RuleParameter {
    // `client_context` is whether the service's `@clientContextParams` has the parameter.
    pub(crate) fn new(
        parameter: &aws_smithy_lang::endpoint_rules::Parameter,
        client_context: bool,
    ) -> Self {
        let built_in = parameter.built_in().map(str::to_owned);
        let settable = client_context
            || built_in
                .as_deref()
                .is_some_and(|built_in| !BUILT_INS_WITH_A_SETTING.contains(&built_in));
        Self {
            name: parameter.name().to_owned(),
            kind: parameter.kind(),
            built_in,
            required: parameter.required(),
            default: parameter.default().map(RuleValue::from),
            settable,
        }
    }
}

// The endpoint parameter values of one call, in the order of the rules' parameters.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Params {
    pub(crate) values: Vec<Option<RuleValue>>,
}

impl Params {
    // The values of a call that sets no parameter: each parameter's default, or unset.
    pub(crate) fn defaults(parameters: &Arc<[RuleParameter]>) -> Self {
        Self {
            values: parameters
                .iter()
                .map(|parameter| parameter.default.clone())
                .collect(),
        }
    }

    // Applies the built-ins that have their own setting, from the values in `cfg`. A built-in
    // with no value in `cfg` keeps its default, except the account ID endpoint mode.
    // `AWS::Auth::AccountId` comes later, from the resolved identity.
    pub(crate) fn apply_built_ins(&mut self, parameters: &[RuleParameter], cfg: &ConfigBag) {
        #[cfg(feature = "aws")]
        use aws_types::endpoint_config::{AccountIdEndpointMode, UseDualStack, UseFips};
        #[cfg(feature = "aws")]
        use aws_types::region::Region;
        for (slot, parameter) in parameters.iter().enumerate() {
            let value = match parameter.built_in.as_deref() {
                Some("SDK::Endpoint") => cfg
                    .load::<EndpointUrl>()
                    .map(|url| RuleValue::String(url.0.clone().into())),
                #[cfg(feature = "aws")]
                Some("AWS::Region") => cfg
                    .load::<Region>()
                    .map(|region| RuleValue::String(region.as_ref().to_owned().into())),
                #[cfg(feature = "aws")]
                Some("AWS::UseFIPS") => cfg.load::<UseFips>().map(|v| RuleValue::Bool(v.0)),
                #[cfg(feature = "aws")]
                Some("AWS::UseDualStack") => {
                    cfg.load::<UseDualStack>().map(|v| RuleValue::Bool(v.0))
                }
                #[cfg(feature = "aws")]
                // Without a value in `cfg`, the mode is `preferred`, as in generated clients.
                Some("AWS::Auth::AccountIdEndpointMode") => Some(RuleValue::String(
                    cfg.load::<AccountIdEndpointMode>()
                        .cloned()
                        .unwrap_or_default()
                        .to_string()
                        .into(),
                )),
                _ => None,
            };
            if value.is_some() {
                self.values[slot] = value;
            }
        }
    }

    // Applies each `put` of `EndpointParams`. The config bag gives the puts newest first, and a
    // later `put` wins. A parameter that `unset` cleared goes back to its default. Fails on the
    // first parameter that `EndpointParams` can't set, or that has a value of the wrong type.
    pub(crate) fn apply<'a>(
        &mut self,
        parameters: &[RuleParameter],
        puts: impl Iterator<Item = &'a EndpointParams>,
    ) -> Result<(), EndpointParamsError> {
        // The config bag's iterator can't be reversed, so the puts are collected first.
        let puts: Vec<&EndpointParams> = puts.collect();
        for (name, value) in puts.into_iter().rev().flat_map(EndpointParams::iter) {
            let error = |kind| EndpointParamsError {
                name: name.to_owned(),
                kind,
            };
            let Some(slot) = parameters
                .iter()
                .position(|parameter| parameter.name == name)
            else {
                let settable = parameters
                    .iter()
                    .filter(|parameter| parameter.settable)
                    .map(|parameter| parameter.name.clone())
                    .collect();
                return Err(error(EndpointParamsErrorKind::Unknown { settable }));
            };
            let parameter = &parameters[slot];
            if !parameter.settable {
                return Err(error(match &parameter.built_in {
                    Some(built_in) => EndpointParamsErrorKind::HasASetting {
                        built_in: built_in.clone(),
                    },
                    None => EndpointParamsErrorKind::SetByTheOperation,
                }));
            }
            self.values[slot] = match (value, parameter.kind) {
                (None, _) => parameter.default.clone(),
                (Some(EndpointParamValue::String(value)), ParameterType::String) => {
                    Some(RuleValue::String(value.to_owned().into()))
                }
                (Some(EndpointParamValue::Bool(value)), ParameterType::Boolean) => {
                    Some(RuleValue::Bool(value))
                }
                (Some(EndpointParamValue::StringArray(values)), ParameterType::StringArray) => {
                    Some(RuleValue::Array(
                        values
                            .iter()
                            .cloned()
                            .map(|value| RuleValue::String(value.into()))
                            .collect(),
                    ))
                }
                (Some(_), kind) => return Err(error(EndpointParamsErrorKind::WrongType { kind })),
            };
        }
        Ok(())
    }
}

// An `EndpointParams` entry for a parameter that `EndpointParams` can't set, or with a value of
// the wrong type.
#[derive(Debug)]
pub(crate) struct EndpointParamsError {
    name: String,
    kind: EndpointParamsErrorKind,
}

#[cfg(test)]
impl EndpointParamsError {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn kind(&self) -> &EndpointParamsErrorKind {
        &self.kind
    }
}

#[derive(Debug)]
pub(crate) enum EndpointParamsErrorKind {
    // The rules have no parameter by this name. `settable` lists the names `EndpointParams` can
    // set.
    Unknown { settable: Vec<String> },
    // A built-in with its own setting, such as `region(..)` for `AWS::Region`.
    HasASetting { built_in: String },
    // A parameter the operation sets, from its input or from the model.
    SetByTheOperation,
    // The value's type differs from the parameter's type.
    WrongType { kind: ParameterType },
}

impl fmt::Display for EndpointParamsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.name;
        match &self.kind {
            EndpointParamsErrorKind::Unknown { settable } if settable.is_empty() => write!(
                f,
                "the endpoint rules have no parameter `{name}`, and `EndpointParams` can set no \
                 parameter of these rules"
            ),
            EndpointParamsErrorKind::Unknown { settable } => write!(
                f,
                "the endpoint rules have no parameter `{name}`; `EndpointParams` can set `{}`",
                settable.join("`, `")
            ),
            EndpointParamsErrorKind::HasASetting { built_in } => write!(
                f,
                "the endpoint parameter `{name}` is the `{built_in}` built-in, which has its own \
                 setting, so `EndpointParams` can't set it"
            ),
            EndpointParamsErrorKind::SetByTheOperation => write!(
                f,
                "the endpoint parameter `{name}` is set by the operation, from its input or from \
                 the model, so `EndpointParams` can't set it"
            ),
            EndpointParamsErrorKind::WrongType { kind } => write!(
                f,
                "the endpoint parameter `{name}` takes a `{}` value",
                kind.as_str()
            ),
        }
    }
}

impl std::error::Error for EndpointParamsError {}
