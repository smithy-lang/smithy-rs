/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Runs the `@endpointTests` cases of AWS models through the prepared rules, so the dynamic client
// resolves the same endpoints as generated clients.
//
// The models are read from `aws/sdk/aws-models/` in the repository. `Cargo.toml` leaves this file
// out of the published package, because the package has no copy of those models.

use super::params::{BoundEndpointParams, RuleParameter};
use super::resolver::DefaultResolver;
use super::value::RuleValue;
use aws_smithy_lang::endpoint_rules::{CompileOptions, EndpointBdd, EndpointRuleSet};
use aws_smithy_lang::{Model, Node, NodeValue, ShapeId};
use aws_smithy_types::{Document, Number};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const ENDPOINT_TESTS: ShapeId = ShapeId::from_static("smithy.rules#endpointTests");

fn model(name: &str) -> Model {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../aws/sdk/aws-models")
        .join(name);
    Model::from_json_file(&path).unwrap()
}

fn rule_value(node: &Node) -> RuleValue {
    match node.value() {
        NodeValue::String(value) => RuleValue::String(value.clone().into()),
        NodeValue::Bool(value) => RuleValue::Bool(*value),
        NodeValue::Array(items) => RuleValue::Array(items.iter().map(rule_value).collect()),
        other => panic!("an endpoint test parameter has an unexpected value: {other:?}"),
    }
}

fn document(node: &Node) -> Document {
    match node.value() {
        NodeValue::Null => Document::Null,
        NodeValue::Bool(value) => Document::Bool(*value),
        NodeValue::Number(number) => match (number.as_u64(), number.as_i64()) {
            (Some(value), _) => Document::Number(Number::PosInt(value)),
            (_, Some(value)) => Document::Number(Number::NegInt(value)),
            _ => Document::Number(Number::Float(number.as_f64())),
        },
        NodeValue::String(value) => Document::String(value.clone()),
        NodeValue::Array(items) => Document::Array(items.iter().map(document).collect()),
        NodeValue::Object(fields) => Document::Object(
            fields
                .iter()
                .map(|(name, value)| (name.to_owned(), document(value)))
                .collect(),
        ),
    }
}

// Runs every `@endpointTests` case of the service in `model`, and returns how many ran.
fn run(model: &Model, (resolver, parameters): &(DefaultResolver, Arc<[RuleParameter]>)) -> usize {
    let service = model.services().next().unwrap();
    let tests = service.get_trait(&ENDPOINT_TESTS).unwrap();
    let cases = tests
        .as_object()
        .and_then(|tests| tests.get("testCases"))
        .and_then(|cases| cases.as_array())
        .unwrap();
    let mut failures = Vec::new();
    for case in cases {
        let case = case.as_object().unwrap();
        let name = case
            .get("documentation")
            .and_then(|doc| doc.as_str())
            .unwrap_or("(no documentation)");
        let params = case.get("params").and_then(|p| p.as_object());
        let mut values = BoundEndpointParams::defaults(parameters);
        for (index, parameter) in parameters.iter().enumerate() {
            if let Some(node) = params.and_then(|params| params.get(&parameter.name)) {
                values.values[index] = Some(rule_value(node));
            }
        }
        let expect = case.get("expect").and_then(|e| e.as_object()).unwrap();
        let result = resolver.resolve(&values);
        let problem = match (expect.get("endpoint"), expect.get("error"), result) {
            (Some(expected), _, Ok(endpoint)) => {
                let expected = expected.as_object().unwrap();
                let url = expected.get("url").and_then(|url| url.as_str()).unwrap();
                let headers: HashMap<String, Vec<String>> = expected
                    .get("headers")
                    .and_then(|h| h.as_object())
                    .map(|headers| {
                        headers
                            .iter()
                            .map(|(name, values)| {
                                let values = values.as_array().unwrap().iter();
                                let values = values.map(|v| v.as_str().unwrap().to_owned());
                                (name.to_owned(), values.collect())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let actual_headers: HashMap<String, Vec<String>> = endpoint
                    .headers()
                    .map(|(name, values)| (name.to_owned(), values.map(str::to_owned).collect()))
                    .collect();
                let properties = expected
                    .get("properties")
                    .map(document)
                    .unwrap_or(Document::Object(HashMap::new()));
                let mut actual_properties: HashMap<String, Document> = endpoint
                    .properties()
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect();
                // The typed auth schemes are the `authSchemes` property of the rules.
                if !endpoint.auth_schemes().is_empty() {
                    let schemes = endpoint.auth_schemes().iter();
                    actual_properties.insert(
                        "authSchemes".to_owned(),
                        Document::Array(schemes.map(|scheme| scheme.as_document()).collect()),
                    );
                }
                let actual_properties = Document::Object(actual_properties);
                if endpoint.url() != url {
                    Some(format!("url `{}`, expected `{url}`", endpoint.url()))
                } else if actual_headers != headers {
                    Some(format!("headers {actual_headers:?}, expected {headers:?}"))
                } else if actual_properties != properties {
                    Some(format!(
                        "properties {actual_properties:?}, expected {properties:?}"
                    ))
                } else {
                    None
                }
            }
            (_, Some(expected), Err(message)) => {
                let expected = expected.as_str().unwrap();
                (message != expected).then(|| format!("error `{message}`, expected `{expected}`"))
            }
            (_, _, Ok(endpoint)) => {
                Some(format!("endpoint `{}`, expected an error", endpoint.url()))
            }
            (_, _, Err(message)) => Some(format!("error `{message}`, expected an endpoint")),
        };
        if let Some(problem) = problem {
            failures.push(format!("{name}: {problem}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{}: {} failures:\n{}",
        service.id(),
        failures.len(),
        failures.join("\n")
    );
    cases.len()
}

fn prepare(bdd: &EndpointBdd) -> (DefaultResolver, Arc<[RuleParameter]>) {
    let parameters: Arc<[RuleParameter]> = bdd
        .parameters()
        .iter()
        .map(|parameter| RuleParameter::new(parameter, false))
        .collect();
    (
        DefaultResolver::new(bdd, parameters.clone()).unwrap(),
        parameters,
    )
}

fn bdd(model: &Model) -> (DefaultResolver, Arc<[RuleParameter]>) {
    let service = model.services().next().unwrap();
    prepare(&service.traits().get_as::<EndpointBdd>().unwrap().unwrap())
}

fn compiled_rule_set(model: &Model) -> (DefaultResolver, Arc<[RuleParameter]>) {
    let service = model.services().next().unwrap();
    let rule_set = service
        .traits()
        .get_as::<EndpointRuleSet>()
        .unwrap()
        .unwrap();
    prepare(&rule_set.compile(&CompileOptions::default()).unwrap())
}

// The names of the model files in `aws/sdk/aws-models/` whose service has `@endpointTests`.
fn models_with_endpoint_tests() -> Vec<String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models");
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".json") && !name.starts_with("sdk-"))
        .filter(|name| {
            model(name)
                .services()
                .next()
                .is_some_and(|service| service.has_trait(&ENDPOINT_TESTS))
        })
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no model has endpoint tests");
    names
}

#[test]
fn endpoint_tests_of_every_model_pass_with_the_model_bdd() {
    for name in models_with_endpoint_tests() {
        let model = model(&name);
        assert!(run(&model, &bdd(&model)) > 0, "{name} ran no cases");
    }
}

// S3 and S3 Control are left out, because compiling their rule sets takes seconds in a debug
// build.
#[test]
fn endpoint_tests_of_every_model_pass_with_the_compiled_rule_set() {
    for name in models_with_endpoint_tests() {
        if name == "s3.json" || name == "s3-control.json" {
            continue;
        }
        let model = model(&name);
        assert!(
            run(&model, &compiled_rule_set(&model)) > 0,
            "{name} ran no cases"
        );
    }
}

// The calls below run the `operationInputs` of the same `@endpointTests` cases through a client, so
// the checks cover the parts that `run` skips: the built-ins from the config, `@staticContextParams`,
// `@contextParam` members, and the interceptor that binds them.
//
// A case passes when the endpoint that the client resolved for the call matches the case's
// `expect`. The test reads the resolved endpoint from the call's config bag, so it does not depend
// on the HTTP binding of the operation.
#[cfg(feature = "aws")]
mod operation_inputs {
    use super::{document, model, ENDPOINT_TESTS};
    use crate::config::{
        AccountIdEndpointMode, BehaviorVersion, Config, EndpointParam, EndpointParams, Region,
        UseDualStack, UseFips,
    };
    use crate::endpoint::params::RuleParameter;
    use crate::DynamicClient;
    use aws_credential_types::Credentials;
    use aws_smithy_http_client::test_util::infallible_client_fn;
    use aws_smithy_lang::endpoint_rules::EndpointBdd;
    use aws_smithy_lang::{Node, ShapeId};
    use aws_smithy_runtime_api::box_error::BoxError;
    use aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextRef;
    use aws_smithy_runtime_api::client::interceptors::Intercept;
    use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
    use aws_smithy_types::body::SdkBody;
    use aws_smithy_types::config_bag::ConfigBag;
    use aws_smithy_types::endpoint::Endpoint;
    use aws_smithy_types::Document;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    const OPERATION_CONTEXT_PARAMS: ShapeId =
        ShapeId::from_static("smithy.rules#operationContextParams");

    // Records the endpoint that each attempt of a call resolved.
    #[derive(Debug, Default)]
    struct SeeEndpoint {
        seen: Arc<Mutex<Vec<Endpoint>>>,
    }

    impl Intercept for SeeEndpoint {
        fn name(&self) -> &'static str {
            "SeeEndpoint"
        }

        fn read_before_signing(
            &self,
            _context: &BeforeTransmitInterceptorContextRef<'_>,
            _runtime_components: &RuntimeComponents,
            cfg: &mut ConfigBag,
        ) -> Result<(), BoxError> {
            if let Some(endpoint) = cfg.load::<Endpoint>() {
                self.seen.lock().unwrap().push(endpoint.clone());
            }
            Ok(())
        }
    }

    // The per-call config for the `builtInParams` of one case. A built-in that has a setting of
    // its own uses that setting. Any other built-in goes through `EndpointParams`, by the name of
    // the parameter that has the built-in.
    fn call_config(
        built_ins: &std::collections::HashMap<String, Document>,
        parameters: &[RuleParameter],
    ) -> crate::config::Builder {
        let mut config = Config::builder();
        let mut endpoint_params = EndpointParams::new();
        let mut account_id = None;
        for (built_in, value) in built_ins {
            match (built_in.as_str(), value) {
                ("SDK::Endpoint", Document::String(url)) => {
                    config = config.endpoint_url(url.clone());
                }
                ("AWS::Region", Document::String(region)) => {
                    config = config.region(Region::new(region.clone()));
                }
                ("AWS::UseFIPS", Document::Bool(value)) => config = config.put(UseFips(*value)),
                ("AWS::UseDualStack", Document::Bool(value)) => {
                    config = config.put(UseDualStack(*value));
                }
                ("AWS::Auth::AccountIdEndpointMode", Document::String(mode)) => {
                    config = config.put(mode.parse::<AccountIdEndpointMode>().unwrap());
                }
                ("AWS::Auth::AccountId", Document::String(id)) => account_id = Some(id.clone()),
                (built_in, value) => {
                    let parameter = parameters
                        .iter()
                        .find(|parameter| parameter.built_in.as_deref() == Some(built_in))
                        .unwrap_or_else(|| panic!("no parameter has the built-in `{built_in}`"));
                    endpoint_params = match value {
                        Document::Bool(value) => endpoint_params
                            .set(&EndpointParam::<bool>::new(&parameter.name), *value),
                        Document::String(value) => endpoint_params.set(
                            &EndpointParam::<String>::new(&parameter.name),
                            value.clone(),
                        ),
                        other => panic!("`{built_in}` has an unexpected value: {other:?}"),
                    };
                }
            }
        }
        let credentials = Credentials::builder()
            .access_key_id("AKIDEXAMPLE")
            .secret_access_key("secret")
            .provider_name("operation-inputs-test");
        let credentials = match account_id {
            Some(id) => credentials.account_id(id),
            None => credentials,
        };
        config
            .credentials_provider(credentials.build())
            .put(endpoint_params)
    }

    // The built-ins of the case, as documents.
    fn built_ins(input: &Node) -> std::collections::HashMap<String, Document> {
        input
            .as_object()
            .and_then(|input| input.get("builtInParams"))
            .and_then(|built_ins| built_ins.as_object())
            .map(|built_ins| {
                built_ins
                    .iter()
                    .map(|(name, value)| (name.to_owned(), document(value)))
                    .collect()
            })
            .unwrap_or_default()
    }

    // Runs every `operationInputs` entry of the model's `@endpointTests`. Returns the number of
    // calls that ran, the number skipped, and the failures.
    async fn run(name: &str) -> (usize, usize, Vec<String>) {
        let model = model(name);
        let service = model.services().next().unwrap();
        let bdd = service.traits().get_as::<EndpointBdd>().unwrap().unwrap();
        let parameters: Vec<RuleParameter> = bdd
            .parameters()
            .iter()
            .map(|parameter| RuleParameter::new(parameter, false))
            .collect();
        let see = SeeEndpoint::default();
        let seen = see.seen.clone();
        let http_client = infallible_client_fn(|_| {
            http::Response::builder()
                .status(200)
                .body(SdkBody::from("{}"))
                .unwrap()
        });
        let client = DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../aws/sdk/aws-models")
                    .join(name),
            )
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .interceptor(see)
                    .runtime_plugin(crate::client::customization::test_claims(service.id())),
            )
            .build()
            .unwrap();
        let cases = service
            .get_trait(&ENDPOINT_TESTS)
            .and_then(|tests| tests.as_object())
            .and_then(|tests| tests.get("testCases"))
            .and_then(|cases| cases.as_array())
            .unwrap();
        let (mut ran, mut skipped, mut failures) = (0, 0, Vec::new());
        for case in cases {
            let case = case.as_object().unwrap();
            let documentation = case
                .get("documentation")
                .and_then(|doc| doc.as_str())
                .unwrap_or("(no documentation)");
            let expect = case.get("expect").and_then(|e| e.as_object()).unwrap();
            let Some(inputs) = case.get("operationInputs").and_then(|i| i.as_array()) else {
                continue;
            };
            for input in inputs {
                let operation = input
                    .as_object()
                    .and_then(|input| input.get("operationName"))
                    .and_then(|name| name.as_str())
                    .unwrap();
                let operation_shape = model
                    .expect_shape(
                        &ShapeId::new(&format!("{}#{operation}", service.id().namespace()))
                            .unwrap(),
                    )
                    .unwrap();
                // An `@operationContextParams` binding needs JMESPath over the input, which the
                // client doesn't evaluate yet.
                if operation_shape.has_trait(&OPERATION_CONTEXT_PARAMS) {
                    skipped += 1;
                    continue;
                }
                let members = input
                    .as_object()
                    .and_then(|input| input.get("operationParams"))
                    .map(document)
                    .unwrap_or_else(|| Document::Object(Default::default()));
                seen.lock().unwrap().clear();
                let result = client
                    .call(operation)
                    .input(members)
                    .config_override(call_config(&built_ins(input), &parameters))
                    .send()
                    .await;
                ran += 1;
                let resolved = seen.lock().unwrap().first().cloned();
                let problem = match (expect.get("endpoint"), expect.get("error"), resolved) {
                    (Some(expected), _, Some(endpoint)) => {
                        let expected = expected.as_object().unwrap();
                        let url = expected.get("url").and_then(|url| url.as_str()).unwrap();
                        (endpoint.url() != url)
                            .then(|| format!("url `{}`, expected `{url}`", endpoint.url()))
                    }
                    (Some(_), _, None) => Some(format!("no endpoint, call result {result:?}")),
                    (_, Some(_), None) => result
                        .is_ok()
                        .then(|| "the call succeeded, expected an error".to_owned()),
                    (_, _, Some(endpoint)) => {
                        Some(format!("endpoint `{}`, expected an error", endpoint.url()))
                    }
                    _ => None,
                };
                if let Some(problem) = problem {
                    failures.push(format!("{documentation} ({operation}): {problem}"));
                }
            }
        }
        (ran, skipped, failures)
    }

    #[tokio::test]
    async fn the_operation_inputs_of_every_model_resolve_the_expected_endpoints() {
        for name in ["dynamodb.json", "s3.json", "s3-control.json", "sts.json"] {
            let (ran, skipped, failures) = run(name).await;
            eprintln!(
                "{name}: {ran} ran, {skipped} skipped, {} failed",
                failures.len()
            );
            assert!(ran > 0, "{name} ran no cases");
            assert!(failures.is_empty(), "{name}:\n{}", failures.join("\n"));
        }
    }
}
