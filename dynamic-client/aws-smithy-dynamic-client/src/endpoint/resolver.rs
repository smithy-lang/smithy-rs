/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The default endpoint resolver: an endpoint rules BDD, prepared once, then walked on each call.
// Generated clients get a `DefaultResolver` from codegen's `EndpointBddGenerator`.

use super::expression::{Expr, Lower, LowerError, Scope};
use super::params::{Params, RuleParameter};
#[cfg(feature = "aws")]
use super::value::RuleValue;
use aws_smithy_lang::endpoint_rules::{BddNode, BddRef, EndpointBdd, ResultKind};
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::endpoint::error::ResolveEndpointError;
use aws_smithy_runtime_api::client::endpoint::{
    EndpointFuture, EndpointResolverParams, ResolveEndpoint,
};
use aws_smithy_types::endpoint::Endpoint;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug)]
struct Condition {
    call: Expr,
    assign: Option<usize>,
}

#[derive(Debug)]
enum Outcome {
    Endpoint {
        url: Expr,
        headers: Box<[(String, Box<[Expr]>)]>,
        properties: Box<[(String, Expr)]>,
    },
    Error(Expr),
}

#[derive(Debug)]
pub(crate) struct DefaultResolver {
    parameters: Arc<[RuleParameter]>,
    slot_count: usize,
    conditions: Box<[Condition]>,
    // The outcome of each serialized result index.
    outcomes: Box<[Outcome]>,
    nodes: Box<[BddNode]>,
    root: BddRef,
}

impl DefaultResolver {
    pub(crate) fn new(
        bdd: &EndpointBdd,
        parameters: Arc<[RuleParameter]>,
    ) -> Result<Self, LowerError> {
        let mut slots: HashMap<String, usize> = parameters
            .iter()
            .enumerate()
            .map(|(slot, parameter)| (parameter.name.clone(), slot))
            .collect();
        // Every assigned name gets a slot before any reference is lowered, because a condition
        // can refer to a name that a condition earlier on the path assigns.
        for condition in bdd.conditions() {
            if let Some(name) = condition.assign() {
                let next = slots.len();
                slots.entry(name.to_owned()).or_insert(next);
            }
        }
        let lower = Lower { slots: &slots };
        let conditions = bdd
            .conditions()
            .iter()
            .map(|condition| {
                Ok(Condition {
                    call: lower.expression(condition.function())?,
                    assign: condition.assign().map(|name| slots[name]),
                })
            })
            .collect::<Result<_, LowerError>>()?;
        let outcomes = bdd
            .results()
            .iter()
            .map(|result| match result.kind() {
                ResultKind::Endpoint(endpoint) => Ok(Outcome::Endpoint {
                    url: lower.expression(endpoint.url())?,
                    headers: endpoint
                        .headers()
                        .map(|(name, values)| {
                            let values = values
                                .iter()
                                .map(|value| lower.expression(value))
                                .collect::<Result<_, _>>()?;
                            Ok((name.to_owned(), values))
                        })
                        .collect::<Result<_, LowerError>>()?,
                    properties: endpoint
                        .properties()
                        .map(|(name, value)| Ok((name.to_owned(), lower.literal(value)?)))
                        .collect::<Result<_, LowerError>>()?,
                }),
                ResultKind::Error(message) => Ok(Outcome::Error(lower.expression(message)?)),
                _ => Err(LowerError::Invalid("unknown result kind".to_owned())),
            })
            .collect::<Result<_, LowerError>>()?;
        Ok(Self {
            parameters,
            slot_count: slots.len(),
            conditions,
            outcomes,
            nodes: bdd.bdd().nodes().into(),
            root: bdd.bdd().root(),
        })
    }

    // Resolves the endpoint for the parameter values of one call.
    pub(crate) fn resolve(&self, params: &Params) -> Result<Endpoint, String> {
        for (parameter, value) in self.parameters.iter().zip(&params.values) {
            if parameter.required && value.is_none() {
                return Err(format!(
                    "the required endpoint parameter `{}` has no value",
                    parameter.name
                ));
            }
        }
        let mut scope = Scope {
            slots: params.values.clone(),
        };
        scope.slots.resize(self.slot_count, None);
        let mut next = self.root;
        let outcome = loop {
            match next {
                BddRef::Terminal(_) => break None,
                BddRef::Result(result) => {
                    break result.serialized_index().map(|index| &self.outcomes[index])
                }
                BddRef::Node(reference) => {
                    let node = &self.nodes[reference.index()];
                    let holds = check(&mut scope, &self.conditions[node.condition()]);
                    // A complemented edge inverts the branch.
                    next = if holds != reference.is_complemented() {
                        node.high()
                    } else {
                        node.low()
                    };
                }
            }
        };
        match outcome {
            None => Err("No endpoint rule matched".to_owned()),
            Some(Outcome::Error(message)) => Err(scope
                .string(message)
                .unwrap_or_else(|| "the endpoint rules returned an error".to_owned())),
            Some(Outcome::Endpoint {
                url,
                headers,
                properties,
            }) => {
                let url = scope
                    .string(url)
                    .ok_or_else(|| "the endpoint URL is not a string".to_owned())?;
                let mut endpoint = Endpoint::builder().url(url);
                for (name, values) in headers.iter() {
                    for value in values.iter() {
                        let value = scope.string(value).ok_or_else(|| {
                            format!("the endpoint header `{name}` is not a string")
                        })?;
                        endpoint = endpoint.header(name.clone(), value);
                    }
                }
                for (name, value) in properties.iter() {
                    if let Some(value) = scope.eval(value) {
                        endpoint = endpoint.property(name.clone(), value.into_document());
                    }
                }
                Ok(endpoint.build())
            }
        }
    }
}

// Evaluates a condition, and assigns its value when it has one. A condition holds when its value
// is `true`, or is set and not a boolean.
fn check(scope: &mut Scope, condition: &Condition) -> bool {
    let value = scope.eval(&condition.call);
    let holds = match &value {
        Some(super::value::RuleValue::Bool(value)) => *value,
        Some(_) => true,
        None => false,
    };
    if let (Some(slot), Some(value)) = (condition.assign, value) {
        scope.slots[slot] = Some(value);
    }
    holds
}

impl ResolveEndpoint for DefaultResolver {
    fn resolve_endpoint<'a>(&'a self, params: &'a EndpointResolverParams) -> EndpointFuture<'a> {
        let result = match params.get::<Params>() {
            Some(params) => self
                .resolve(params)
                .map_err(|message| ResolveEndpointError::message(message).into()),
            None => Err(BoxError::from(
                "the endpoint params are not the dynamic client's endpoint params",
            )),
        };
        EndpointFuture::ready(result)
    }

    // Sets the `AWS::Auth::AccountId` parameter from the account ID of the resolved identity, as
    // generated resolvers do. The identity holds credentials, so the resolver swaps it out of
    // `params`, and the endpoint params no longer hold it.
    #[cfg(feature = "aws")]
    fn finalize_params<'a>(
        &'a self,
        params: &'a mut EndpointResolverParams,
    ) -> Result<(), BoxError> {
        use aws_credential_types::attributes::AccountId;
        use aws_smithy_runtime_api::client::identity::Identity;
        let identity = params
            .get_property_mut::<Identity>()
            .map(|identity| std::mem::replace(identity, Identity::new((), None)));
        let account_id = identity
            .as_ref()
            .and_then(|identity| identity.property::<AccountId>());
        let slot = self
            .parameters
            .iter()
            .position(|parameter| parameter.built_in.as_deref() == Some("AWS::Auth::AccountId"));
        if let (Some(account_id), Some(slot), Some(params)) =
            (account_id, slot, params.get_mut::<Params>())
        {
            params.values[slot] = Some(RuleValue::String(account_id.as_str().to_owned()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::DefaultResolver;
    use crate::endpoint::expression::LowerError;
    use crate::endpoint::params::{Params, RuleParameter};
    use crate::endpoint::value::RuleValue;
    use aws_smithy_lang::endpoint_rules::{CompileOptions, EndpointRuleSet};
    use aws_smithy_lang::Model;
    use aws_smithy_types::{Document, Number};

    // Prepares `rules`, the JSON of an `@endpointRuleSet` value, through the BDD compiler.
    fn resolver(rules: &str) -> Result<DefaultResolver, LowerError> {
        let model = format!(
            r#"{{"smithy": "2.0", "shapes": {{"ex#S": {{"type": "service",
                "traits": {{"smithy.rules#endpointRuleSet": {rules}}}}}}}}}"#
        );
        let model = Model::from_json_str("rules.json", &model).unwrap();
        let service = model.services().next().unwrap();
        let rule_set = service
            .traits()
            .get_as::<EndpointRuleSet>()
            .unwrap()
            .unwrap();
        let bdd = rule_set.compile(&CompileOptions::default()).unwrap();
        let parameters = bdd
            .parameters()
            .iter()
            .map(|parameter| RuleParameter::new(parameter, false))
            .collect();
        DefaultResolver::new(&bdd, parameters)
    }

    fn defaults(resolver: &DefaultResolver) -> Params {
        Params::defaults(&resolver.parameters)
    }

    const URL_RULES: &str = r#"{
        "version": "1.0",
        "parameters": {"Host": {"type": "string", "required": true, "default": "h.example.com"}},
        "rules": [
            {"type": "endpoint",
             "conditions": [{"fn": "parseURL", "argv": ["https://{Host}/base"], "assign": "url"}],
             "endpoint": {
                 "url": "https://{url#authority}{url#path}/x",
                 "headers": {"x-host": ["{Host}"]},
                 "properties": {"p": {"k": [1, true, "{Host}"]}}}},
            {"type": "error", "conditions": [], "error": "no URL for {Host}"}
        ]
    }"#;

    #[test]
    fn an_endpoint_has_its_templates_attributes_headers_and_properties() {
        let resolver = resolver(URL_RULES).unwrap();
        let endpoint = resolver.resolve(&defaults(&resolver)).unwrap();
        assert_eq!("https://h.example.com/base/x", endpoint.url());
        let headers: Vec<_> = endpoint
            .headers()
            .map(|(name, values)| {
                (
                    name.to_owned(),
                    values.map(str::to_owned).collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            vec![("x-host".to_owned(), vec!["h.example.com".to_owned()])],
            headers
        );
        let expected = Document::Object(
            [(
                "k".to_owned(),
                Document::Array(vec![
                    Document::Number(Number::PosInt(1)),
                    Document::Bool(true),
                    Document::String("h.example.com".to_owned()),
                ]),
            )]
            .into(),
        );
        assert_eq!(Some(&expected), endpoint.properties().get("p"));
    }

    #[test]
    fn an_error_rule_gives_its_message() {
        let resolver = resolver(URL_RULES).unwrap();
        let params = Params {
            values: vec![Some(RuleValue::String("bad host".to_owned()))],
        };
        assert_eq!(
            Err("no URL for bad host".to_owned()),
            resolver.resolve(&params)
        );
    }

    #[test]
    fn a_required_parameter_with_no_value_fails() {
        let resolver = resolver(URL_RULES).unwrap();
        let error = resolver
            .resolve(&Params { values: vec![None] })
            .unwrap_err();
        assert!(error.contains("`Host`"), "{error}");
    }

    #[test]
    fn a_getattr_path_with_a_negative_index_reads_from_the_end() {
        let resolver = resolver(
            r#"{
            "version": "1.1",
            "parameters": {},
            "rules": [
                {"type": "endpoint",
                 "conditions": [
                     {"fn": "split", "argv": ["a-b-c", "-", 0], "assign": "parts"},
                     {"fn": "stringEquals", "argv": [
                         {"fn": "getAttr", "argv": [{"ref": "parts"}, "[-1]"]},
                         "c"
                     ]}
                 ],
                 "endpoint": {"url": "https://last.example.com"}},
                {"type": "error", "conditions": [], "error": "no match"}
            ]
        }"#,
        )
        .unwrap();
        let endpoint = resolver.resolve(&Params { values: vec![] }).unwrap();
        assert_eq!("https://last.example.com", endpoint.url());
    }

    // The BDD compiler rejects a function it doesn't know. So only a function the compiler
    // knows and the client lacks reaches the resolver: an `aws.*` function without the `aws`
    // feature.
    #[cfg(not(feature = "aws"))]
    #[test]
    fn an_aws_function_fails_to_prepare_without_the_aws_feature() {
        let result = resolver(
            r#"{
            "version": "1.0",
            "parameters": {},
            "rules": [
                {"type": "endpoint",
                 "conditions": [{"fn": "aws.partition", "argv": ["us-east-1"], "assign": "p"}],
                 "endpoint": {"url": "https://example.com"}},
                {"type": "error", "conditions": [], "error": "no match"}
            ]
        }"#,
        );
        assert!(
            matches!(&result, Err(LowerError::UnknownFunction(name)) if name == "aws.partition"),
            "{result:?}"
        );
    }
}
