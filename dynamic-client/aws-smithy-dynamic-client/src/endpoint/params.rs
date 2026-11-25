/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The endpoint parameters of the rules, and the parameter values of one call. Generated clients
// get a `Params` struct with one field for each parameter.

use super::value::RuleValue;
use std::sync::Arc;

// One parameter of the rules.
#[derive(Debug)]
pub(crate) struct RuleParameter {
    pub(crate) name: String,
    pub(crate) built_in: Option<String>,
    pub(crate) required: bool,
    pub(crate) default: Option<RuleValue>,
}

impl From<&aws_smithy_lang::endpoint_rules::Parameter> for RuleParameter {
    fn from(parameter: &aws_smithy_lang::endpoint_rules::Parameter) -> Self {
        Self {
            name: parameter.name().to_owned(),
            built_in: parameter.built_in().map(str::to_owned),
            required: parameter.required(),
            default: parameter.default().map(RuleValue::from),
        }
    }
}

// The endpoint parameter values of one call, in the order of the rules' parameters.
#[derive(Clone, Debug)]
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
}
