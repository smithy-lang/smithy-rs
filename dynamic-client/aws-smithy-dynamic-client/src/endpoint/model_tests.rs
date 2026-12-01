/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Runs the `@endpointTests` cases of AWS models through the prepared rules, so the dynamic client
// resolves the same endpoints as generated clients.
//
// The models are read from `aws/sdk/aws-models/` in the repository. `Cargo.toml` leaves this file
// out of the published package, because the package has no copy of those models.

use super::params::{Params, RuleParameter};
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
        let mut values = Params::defaults(parameters);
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
