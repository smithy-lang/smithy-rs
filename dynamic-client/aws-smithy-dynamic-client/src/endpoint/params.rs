/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The endpoint parameters of the rules, and the parameter values of one call. Generated clients
// get a `Params` struct with one field for each parameter.

use super::value::RuleValue;
use super::EndpointUrl;
use aws_smithy_dynamic_client_api::endpoint::{
    EndpointParam, EndpointParamValue, EndpointParams, ParamValue,
};
use aws_smithy_lang::endpoint_rules::ParameterType;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_types::config_bag::ConfigBag;
use std::any::Any;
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

/// The endpoint rule-set parameter values of one call.
///
/// Each value comes from the client's config, the operation's input or model, or the parameter's
/// default. The `AWS::Auth::AccountId` value comes from the resolved identity. A resolver from a
/// runtime plugin gets no `AWS::Auth::AccountId` value.
///
/// A resolver set with [`endpoint_resolver`](crate::config::Builder::endpoint_resolver) reads
/// `BoundEndpointParams` from its [`EndpointResolverParams`]:
///
/// ```
/// use aws_smithy_dynamic_client::config::{Config, EndpointParam};
/// use aws_smithy_dynamic_client::BoundEndpointParams;
/// use aws_smithy_runtime_api::box_error::BoxError;
/// use aws_smithy_runtime_api::client::endpoint::{
///     EndpointFuture, EndpointResolverParams, ResolveEndpoint,
/// };
/// use aws_smithy_types::endpoint::Endpoint;
///
/// const REGION: EndpointParam<String> = EndpointParam::from_static("Region");
///
/// #[derive(Debug)]
/// struct RegionalResolver;
///
/// impl ResolveEndpoint for RegionalResolver {
///     fn resolve_endpoint<'a>(&'a self, params: &'a EndpointResolverParams) -> EndpointFuture<'a> {
///         EndpointFuture::ready(endpoint(params))
///     }
/// }
///
/// fn endpoint(params: &EndpointResolverParams) -> Result<Endpoint, BoxError> {
///     let params = params
///         .get::<BoundEndpointParams>()
///         .ok_or("no endpoint rule parameters")?;
///     let region = params.get(&REGION)?.ok_or("Region is unset")?;
///     Ok(Endpoint::builder()
///         .url(format!("https://{region}.example.com"))
///         .build())
/// }
///
/// let config = Config::builder().endpoint_resolver(RegionalResolver).build();
/// ```
///
/// [`EndpointResolverParams`]: aws_smithy_runtime_api::client::endpoint::EndpointResolverParams
#[derive(Clone)]
pub struct BoundEndpointParams {
    // The parameters of the rules. All calls of one client share this list.
    parameters: Arc<[RuleParameter]>,
    // The value of each parameter, in the order of `parameters`.
    pub(crate) values: Vec<Option<RuleValue>>,
    // The slot of the `AWS::Auth::AccountId` parameter, or `None` when the rules have no such
    // parameter. `EndpointParamsInterceptor` finds the slot once for each operation.
    #[cfg(feature = "aws")]
    pub(crate) account_id_slot: Option<usize>,
}

impl BoundEndpointParams {
    // The values of a call that sets no parameter: each parameter's default, or unset.
    pub(crate) fn defaults(parameters: &Arc<[RuleParameter]>) -> Self {
        Self {
            parameters: parameters.clone(),
            values: parameters
                .iter()
                .map(|parameter| parameter.default.clone())
                .collect(),
            #[cfg(feature = "aws")]
            account_id_slot: None,
        }
    }

    // Applies the built-ins that have their own setting, from the values in `cfg`. A built-in
    // with no value in `cfg` keeps its default, except the account ID endpoint mode.
    // `AWS::Auth::AccountId` comes later, from the resolved identity.
    pub(crate) fn apply_built_ins(&mut self, cfg: &ConfigBag) {
        #[cfg(feature = "aws")]
        use aws_types::endpoint_config::{AccountIdEndpointMode, UseDualStack, UseFips};
        #[cfg(feature = "aws")]
        use aws_types::region::Region;
        for (slot, parameter) in self.parameters.iter().enumerate() {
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
        puts: impl Iterator<Item = &'a EndpointParams>,
    ) -> Result<(), EndpointParamsError> {
        // The config bag's iterator can't be reversed, so the puts are collected first.
        let puts: Vec<&EndpointParams> = puts.collect();
        for (name, value) in puts.into_iter().rev().flat_map(EndpointParams::iter) {
            let error = |kind| EndpointParamsError {
                name: name.to_owned(),
                kind,
            };
            let Some(slot) = self
                .parameters
                .iter()
                .position(|parameter| parameter.name == name)
            else {
                let settable = self
                    .parameters
                    .iter()
                    .filter(|parameter| parameter.settable)
                    .map(|parameter| parameter.name.clone())
                    .collect();
                return Err(error(EndpointParamsErrorKind::Unknown { settable }));
            };
            let parameter = &self.parameters[slot];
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

    /// Returns the value of `param`, or `None` when the parameter is unset and has no default.
    ///
    /// # Errors
    ///
    /// Fails when the endpoint rules have no parameter with the name of `param`, or when the
    /// parameter's type is not `T`.
    pub fn get<T: ParamValue>(&self, param: &EndpointParam<T>) -> Result<Option<T>, BoxError> {
        let name = param.name();
        let error = |kind| EndpointParamsError {
            name: name.to_owned(),
            kind,
        };
        let Some(slot) = self
            .parameters
            .iter()
            .position(|parameter| parameter.name == name)
        else {
            let parameters = self
                .parameters
                .iter()
                .map(|parameter| parameter.name.clone())
                .collect();
            return Err(error(EndpointParamsErrorKind::NoSuchParameter { parameters }).into());
        };
        let Some(value) = &self.values[slot] else {
            return Ok(None);
        };
        let kind = self.parameters[slot].kind;
        value_as::<T>(value)
            .map(Some)
            .ok_or_else(|| error(EndpointParamsErrorKind::WrongType { kind }).into())
    }
}

// `DefaultResolver` compares the values of each call with the values of its last call. Both calls
// come from one client, so they share one parameter list. `eq` compares only the values.
impl PartialEq for BoundEndpointParams {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
    }
}

// Prints each parameter name with its value.
impl fmt::Debug for BoundEndpointParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self.parameters.iter().map(|parameter| &parameter.name);
        f.debug_map().entries(names.zip(&self.values)).finish()
    }
}

// Converts `value` to `T`, the Rust type of a parameter value. Returns `None` when `value` has
// another type. `ParamValue` comes from `aws-smithy-dynamic-client-api` and has no conversion to
// `T`, so this function converts through `Any`.
fn value_as<T: ParamValue>(value: &RuleValue) -> Option<T> {
    fn cast<T: 'static, U: 'static>(value: U) -> Option<T> {
        let mut value = Some(value);
        (&mut value as &mut dyn Any)
            .downcast_mut::<Option<T>>()?
            .take()
    }
    match value {
        RuleValue::String(value) => cast(value.clone().into_owned()),
        RuleValue::Bool(value) => cast(*value),
        RuleValue::Array(items) => cast(
            items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()?,
        ),
        _ => None,
    }
}

// An `EndpointParams` entry for a parameter that `EndpointParams` can't set, or with a value of
// the wrong type. `BoundEndpointParams::get` also returns this error.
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
    // `BoundEndpointParams::get` asked for a parameter the rules lack. `parameters` holds the names
    // of the rules' parameters.
    NoSuchParameter { parameters: Vec<String> },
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
            EndpointParamsErrorKind::NoSuchParameter { parameters } if parameters.is_empty() => {
                write!(
                    f,
                    "the endpoint rules have no parameters, so they have no parameter `{name}`"
                )
            }
            EndpointParamsErrorKind::NoSuchParameter { parameters } => write!(
                f,
                "the endpoint rules have no parameter `{name}`; their parameters are `{}`",
                parameters.join("`, `")
            ),
        }
    }
}

impl std::error::Error for EndpointParamsError {}

#[cfg(test)]
mod tests {
    use super::{BoundEndpointParams, EndpointParamsError, EndpointParamsErrorKind, RuleParameter};
    use crate::endpoint::value::RuleValue;
    use aws_smithy_dynamic_client_api::endpoint::EndpointParam;
    use aws_smithy_lang::endpoint_rules::ParameterType;
    use std::sync::Arc;

    fn parameter(name: &str, kind: ParameterType) -> RuleParameter {
        RuleParameter {
            name: name.to_owned(),
            kind,
            built_in: None,
            required: false,
            default: None,
            settable: false,
        }
    }

    // Returns params with one value of each parameter type, and an `Unset` parameter with no value.
    fn params() -> BoundEndpointParams {
        let parameters: Arc<[RuleParameter]> = [
            parameter("Name", ParameterType::String),
            parameter("Flag", ParameterType::Boolean),
            parameter("Names", ParameterType::StringArray),
            parameter("Unset", ParameterType::String),
        ]
        .into();
        let mut params = BoundEndpointParams::defaults(&parameters);
        params.values = vec![
            Some(RuleValue::String("gear".into())),
            Some(RuleValue::Bool(true)),
            Some(RuleValue::Array(vec![RuleValue::String("a".into())])),
            None,
        ];
        params
    }

    #[test]
    fn get_returns_the_value_of_each_parameter_type() {
        let params = params();
        let name = EndpointParam::<String>::new("Name");
        let flag = EndpointParam::<bool>::new("Flag");
        let names = EndpointParam::<Vec<String>>::new("Names");
        let unset = EndpointParam::<String>::new("Unset");
        assert_eq!(Some("gear".to_owned()), params.get(&name).unwrap());
        assert_eq!(Some(true), params.get(&flag).unwrap());
        assert_eq!(Some(vec!["a".to_owned()]), params.get(&names).unwrap());
        assert_eq!(None, params.get(&unset).unwrap());
    }

    #[test]
    fn get_fails_on_a_parameter_the_rules_lack() {
        let typo = EndpointParam::<String>::new("Nmae");
        let error = params().get(&typo).unwrap_err();
        let error = error.downcast_ref::<EndpointParamsError>().unwrap();
        let EndpointParamsErrorKind::NoSuchParameter { parameters } = error.kind() else {
            panic!("{error:?}");
        };
        assert_eq!(["Name", "Flag", "Names", "Unset"], parameters.as_slice());
    }

    #[test]
    fn get_fails_on_a_parameter_of_another_type() {
        let name = EndpointParam::<bool>::new("Name");
        let error = params().get(&name).unwrap_err();
        let error = error.downcast_ref::<EndpointParamsError>().unwrap();
        assert!(
            matches!(
                error.kind(),
                EndpointParamsErrorKind::WrongType {
                    kind: ParameterType::String
                }
            ),
            "{error:?}"
        );
    }
}
