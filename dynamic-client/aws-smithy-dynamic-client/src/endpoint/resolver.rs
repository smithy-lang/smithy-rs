/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The default endpoint resolver: an endpoint rules BDD, prepared once, then walked on each call.
// Generated clients get a `DefaultResolver` from codegen's `EndpointBddGenerator`.

use super::expression::{Expr, Lower, LowerError, Scope};
use super::params::{BoundEndpointParams, RuleParameter};
#[cfg(feature = "aws")]
use super::value::RuleValue;
use arc_swap::ArcSwap;
use aws_smithy_lang::endpoint_rules::{BddNode, BddRef, EndpointBdd, Literal, ResultKind};
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::endpoint::error::ResolveEndpointError;
use aws_smithy_runtime_api::client::endpoint::{
    EndpointFuture, EndpointResolverParams, ResolveEndpoint,
};
use aws_smithy_types::endpoint::{Endpoint, EndpointAuthScheme};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

// The name of a header or property of a resolved endpoint, with its values.
type Named<T> = (Cow<'static, str>, T);

#[derive(Debug)]
struct Condition {
    call: Expr,
    assign: Option<usize>,
}

#[derive(Debug)]
enum Outcome {
    Endpoint {
        url: Expr,
        headers: Box<[Named<Box<[Expr]>>]>,
        properties: Box<[Named<Expr>]>,
        // The schemes of the `authSchemes` property, when that property is a tuple of records.
        // Each scheme becomes a typed `EndpointAuthScheme`, as in generated resolvers. A typed
        // scheme stores its fields in a short `Vec`, which is cheaper to build than a `HashMap`.
        auth_schemes: Box<[AuthScheme]>,
    },
    Error(Expr),
}

#[derive(Debug)]
struct AuthScheme {
    name: AuthSchemeName,
    // The fields other than `name`, sorted by name, as generated resolvers sort them.
    fields: Box<[Named<Expr>]>,
}

// The name of an auth scheme. Every name in the AWS models is a literal, so it is borrowed from
// the table below instead of copied for each resolution. A name that a rule assigns stays an
// expression, and is looked up at each resolution.
#[derive(Debug)]
enum AuthSchemeName {
    Static(Cow<'static, str>),
    Dynamic(Expr),
}

// The names that the endpoint rules of the AWS models use for auth schemes, their fields, and
// endpoint headers and properties. A resolved endpoint borrows each of these as a `'static`
// string instead of copying it.
const KNOWN_NAMES: &[&str] = &[
    "sigv4",
    "sigv4a",
    "sigv4-s3express",
    "signingName",
    "signingRegion",
    "signingRegionSet",
    "disableDoubleEncoding",
    "x-amz-account-id",
    "x-amz-outpost-id",
    "authSchemes",
    "backend",
    "metricValues",
];

// Returns `name` as a `'static` string when it is one of the `KNOWN_NAMES`. Any other name is
// owned. A `'static` name makes a resolved endpoint cheap to clone.
fn known_name(name: &str) -> Cow<'static, str> {
    match KNOWN_NAMES.iter().find(|known| **known == name) {
        Some(known) => Cow::Borrowed(known),
        None => Cow::Owned(name.to_owned()),
    }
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
    // The params and endpoint of the last resolution, as generated resolvers keep them. A call
    // with equal params gets a clone of that endpoint.
    last: ArcSwap<Option<(BoundEndpointParams, Endpoint)>>,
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
        // can refer to a name that a condition earlier on the path assigns. An assigned name never
        // shadows a parameter, as the Smithy rules type checker requires.
        for condition in bdd.conditions() {
            if let Some(name) = condition.assign() {
                if slots.get(name).is_some_and(|slot| *slot < parameters.len()) {
                    return Err(LowerError::Invalid(format!(
                        "the condition assigns `{name}`, and `{name}` is a parameter"
                    )));
                }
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
                ResultKind::Endpoint(endpoint) => {
                    let mut auth_schemes = None;
                    let mut properties = Vec::new();
                    for (name, value) in endpoint.properties() {
                        match (name, value) {
                            ("authSchemes", Literal::Tuple(schemes)) => {
                                auth_schemes = Some(
                                    schemes
                                        .iter()
                                        .map(|scheme| auth_scheme(&lower, scheme))
                                        .collect::<Option<Result<Box<[_]>, _>>>(),
                                );
                            }
                            _ => properties.push((known_name(name), lower.literal(value)?)),
                        }
                    }
                    // A scheme that is not a record with a name keeps the whole property as a
                    // document.
                    let auth_schemes = match auth_schemes {
                        Some(Some(schemes)) => schemes?,
                        Some(None) => {
                            let (name, value) = endpoint
                                .properties()
                                .find(|(name, _)| *name == "authSchemes")
                                .expect("the property was just read");
                            properties.push((known_name(name), lower.literal(value)?));
                            Box::default()
                        }
                        None => Box::default(),
                    };
                    Ok(Outcome::Endpoint {
                        url: lower.expression(endpoint.url())?,
                        headers: endpoint
                            .headers()
                            .map(|(name, values)| {
                                let values = values
                                    .iter()
                                    .map(|value| lower.expression(value))
                                    .collect::<Result<_, _>>()?;
                                Ok((known_name(name), values))
                            })
                            .collect::<Result<_, LowerError>>()?,
                        properties: properties.into(),
                        auth_schemes,
                    })
                }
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
            last: ArcSwap::from_pointee(None),
        })
    }

    // Resolves the endpoint for the parameter values of one call.
    pub(crate) fn resolve(&self, params: &BoundEndpointParams) -> Result<Endpoint, String> {
        for (parameter, value) in self.parameters.iter().zip(&params.values) {
            if parameter.required && value.is_none() {
                return Err(format!(
                    "the required endpoint parameter `{}` has no value",
                    parameter.name
                ));
            }
        }
        let mut scope = Scope {
            params: &params.values,
            assigned: vec![None; self.slot_count - params.values.len()],
        };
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
                auth_schemes,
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
                        endpoint =
                            endpoint.property(name.clone(), value.into_owned().into_document());
                    }
                }
                for scheme in auth_schemes.iter() {
                    let name = match &scheme.name {
                        AuthSchemeName::Static(name) => name.clone(),
                        AuthSchemeName::Dynamic(expr) => {
                            let Some(name) = scope.string(expr) else {
                                continue;
                            };
                            known_name(&name)
                        }
                    };
                    let mut typed = EndpointAuthScheme::with_capacity(name, scheme.fields.len());
                    for (field, value) in scheme.fields.iter() {
                        if let Some(value) = scope.eval(value) {
                            typed = typed.put(field.clone(), value.into_owned().into_document());
                        }
                    }
                    endpoint = endpoint.auth_scheme(typed);
                }
                Ok(endpoint.build())
            }
        }
    }
}

// Lowers one entry of an `authSchemes` tuple. Returns `None` when the entry is not a record with
// a `name`.
fn auth_scheme(lower: &Lower<'_>, scheme: &Literal) -> Option<Result<AuthScheme, LowerError>> {
    let Literal::Record(fields) = scheme else {
        return None;
    };
    let (_, name) = fields.iter().find(|(field, _)| field == "name")?;
    let mut rest: Vec<_> = fields.iter().filter(|(field, _)| field != "name").collect();
    rest.sort_by(|(a, _), (b, _)| a.cmp(b));
    let fields = rest
        .into_iter()
        .map(|(field, value)| Ok((known_name(field), lower.literal(value)?)))
        .collect::<Result<_, LowerError>>();
    let name = match name {
        Literal::String(template) => match template.as_static() {
            Some(name) => AuthSchemeName::Static(known_name(name)),
            None => match lower.literal(name) {
                Ok(expr) => AuthSchemeName::Dynamic(expr),
                Err(error) => return Some(Err(error)),
            },
        },
        name => match lower.literal(name) {
            Ok(expr) => AuthSchemeName::Dynamic(expr),
            Err(error) => return Some(Err(error)),
        },
    };
    match fields {
        Ok(fields) => Some(Ok(AuthScheme { name, fields })),
        Err(error) => Some(Err(error)),
    }
}

// Evaluates a condition, and assigns its value when it has one. A condition holds when its value
// is `true`, or is set and not a boolean.
fn check(scope: &mut Scope<'_>, condition: &Condition) -> bool {
    let (holds, assigned) = {
        let value = scope.eval(&condition.call);
        let holds = match value.as_deref() {
            Some(super::value::RuleValue::Bool(value)) => *value,
            Some(_) => true,
            None => false,
        };
        // Only an assigned value is copied, because the scope keeps it.
        let assigned = condition
            .assign
            .and_then(|_| value.map(|value| value.into_owned()));
        (holds, assigned)
    };
    if let (Some(slot), Some(value)) = (condition.assign, assigned) {
        scope.assign(slot, value);
    }
    holds
}

impl ResolveEndpoint for DefaultResolver {
    fn resolve_endpoint<'a>(&'a self, params: &'a EndpointResolverParams) -> EndpointFuture<'a> {
        let result = match params.get::<BoundEndpointParams>() {
            Some(params) => {
                if let Some((last, endpoint)) = self.last.load().as_ref() {
                    if last == params {
                        return EndpointFuture::ready(Ok(endpoint.clone()));
                    }
                }
                match self.resolve(params) {
                    Ok(endpoint) => {
                        self.last
                            .store(Arc::new(Some((params.clone(), endpoint.clone()))));
                        Ok(endpoint)
                    }
                    Err(message) => Err(ResolveEndpointError::message(message).into()),
                }
            }
            None => Err(BoxError::from(
                "the endpoint params are not the dynamic client's endpoint params",
            )),
        };
        EndpointFuture::ready(result)
    }

    // Sets the `AWS::Auth::AccountId` parameter from the resolved identity, as generated resolvers
    // do.
    #[cfg(feature = "aws")]
    fn finalize_params<'a>(
        &'a self,
        params: &'a mut EndpointResolverParams,
    ) -> Result<(), BoxError> {
        bind_account_id(params);
        Ok(())
    }
}

// Sets the `AWS::Auth::AccountId` parameter from the account ID of the resolved identity. The
// identity holds credentials, so this function puts an empty identity in its place in `params`.
// When the rules have no `AWS::Auth::AccountId` parameter, this function changes nothing.
#[cfg(feature = "aws")]
fn bind_account_id(params: &mut EndpointResolverParams) {
    use aws_credential_types::attributes::AccountId;
    use aws_smithy_runtime_api::client::identity::Identity;
    let Some(slot) = params
        .get::<BoundEndpointParams>()
        .and_then(|params| params.account_id_slot)
    else {
        return;
    };
    let identity = params
        .get_property_mut::<Identity>()
        .map(|identity| std::mem::replace(identity, Identity::new((), None)));
    let account_id = identity
        .as_ref()
        .and_then(|identity| identity.property::<AccountId>());
    if let (Some(account_id), Some(params)) = (account_id, params.get_mut::<BoundEndpointParams>())
    {
        params.values[slot] = Some(RuleValue::String(account_id.as_str().to_owned().into()));
    }
}

// The wrapper around a resolver set by `endpoint_resolver(..)`. `Outer::finalize_params` sets the
// `AWS::Auth::AccountId` parameter from the resolved identity, so the wrapped resolver can read
// the account ID. Generated clients wrap a resolver set on their config the same way, in
// `DowncastParams`.
#[derive(Debug)]
pub(crate) struct Outer<R>(pub(crate) R);

impl<R: ResolveEndpoint> ResolveEndpoint for Outer<R> {
    fn resolve_endpoint<'a>(&'a self, params: &'a EndpointResolverParams) -> EndpointFuture<'a> {
        self.0.resolve_endpoint(params)
    }

    // The wrapped resolver's own `finalize_params` runs first, so the wrapped resolver still sees
    // the identity.
    fn finalize_params<'a>(
        &'a self,
        params: &'a mut EndpointResolverParams,
    ) -> Result<(), BoxError> {
        self.0.finalize_params(params)?;
        #[cfg(feature = "aws")]
        bind_account_id(params);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::DefaultResolver;
    use crate::endpoint::expression::LowerError;
    use crate::endpoint::params::{BoundEndpointParams, RuleParameter};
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

    fn defaults(resolver: &DefaultResolver) -> BoundEndpointParams {
        BoundEndpointParams::defaults(&resolver.parameters)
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
        let mut params = defaults(&resolver);
        params.values = vec![Some(RuleValue::String("bad host".to_owned().into()))];
        assert_eq!(
            Err("no URL for bad host".to_owned()),
            resolver.resolve(&params)
        );
    }

    #[test]
    fn a_required_parameter_with_no_value_fails() {
        let resolver = resolver(URL_RULES).unwrap();
        let mut params = defaults(&resolver);
        params.values = vec![None];
        let error = resolver.resolve(&params).unwrap_err();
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
        let endpoint = resolver.resolve(&defaults(&resolver)).unwrap();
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
