/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Endpoint resolution from a service's endpoint rules.
//
// The rules are always evaluated as a BDD, as generated clients evaluate them. A service with
// `@endpointBdd` uses it. A service with only `@endpointRuleSet` gets its BDD from
// `EndpointRuleSet::compile`, once, at `build()`.

mod expression;
mod functions;
mod interceptor;
// Left out of the published package: see the file.
#[cfg(all(test, feature = "aws"))]
mod model_tests;
mod params;
mod resolver;
mod value;

pub(crate) use interceptor::EndpointParamsInterceptor;
pub(crate) use params::RuleParameter;
pub(crate) use resolver::DefaultResolver;

use crate::error::BuildError;
use aws_smithy_lang::endpoint_rules::{
    CompileOptions, EndpointBdd, EndpointRuleSet, Expression, ExpressionKind, Rule, RuleKind,
};
use aws_smithy_lang::shape::ServiceView;
use aws_smithy_runtime_api::box_error::BoxError;
use expression::LowerError;
use functions::Function;
use std::sync::Arc;

// The endpoint rules of a service.
pub(crate) struct ServiceRules {
    pub(crate) parameters: Arc<[RuleParameter]>,
    // `Err` holds the name of a function the rules call and the client lacks. A runtime plugin
    // can still set an endpoint resolver, so `build()` fails only when none does.
    pub(crate) resolver: Result<DefaultResolver, String>,
}

// Returns the endpoint rules of `service`, or `None` when the service has none. Fails when the
// rules don't decode or compile.
pub(crate) fn rules(service: &ServiceView<'_>) -> Result<Option<ServiceRules>, BuildError> {
    let invalid =
        |source: BoxError| BuildError::invalid_endpoint_rules(service.id().clone(), source);
    let traits = service.traits();
    let bdd = match traits
        .get_as::<EndpointBdd>()
        .map_err(|e| invalid(e.into()))?
    {
        Some(bdd) => bdd,
        None => match traits
            .get_as::<EndpointRuleSet>()
            .map_err(|e| invalid(e.into()))?
        {
            // `compile` rejects a function the client lacks, so the client looks for one first.
            Some(rule_set) => match missing_function(&rule_set) {
                Some(function) => {
                    return Ok(Some(ServiceRules {
                        parameters: rule_set
                            .parameters()
                            .iter()
                            .map(RuleParameter::from)
                            .collect(),
                        resolver: Err(function),
                    }))
                }
                None => rule_set
                    .compile(&CompileOptions::default())
                    .map_err(|e| invalid(e.into()))?,
            },
            None => return Ok(None),
        },
    };
    let parameters: Arc<[RuleParameter]> =
        bdd.parameters().iter().map(RuleParameter::from).collect();
    let resolver = match DefaultResolver::new(&bdd, parameters.clone()) {
        Ok(resolver) => Ok(resolver),
        Err(LowerError::UnknownFunction(function)) => Err(function),
        Err(error) => return Err(invalid(error.into())),
    };
    Ok(Some(ServiceRules {
        parameters,
        resolver,
    }))
}

// Returns the first function that the rule set calls and the client lacks, or `None` when the
// client has every function.
fn missing_function(rule_set: &EndpointRuleSet) -> Option<String> {
    fn in_expression(expression: &Expression) -> Option<String> {
        let ExpressionKind::Function { name, arguments } = expression.kind() else {
            return None;
        };
        if name != "getAttr" && Function::from_name(name).is_none() {
            return Some(name.clone());
        }
        arguments.iter().find_map(in_expression)
    }
    let mut stack: Vec<&Rule> = rule_set.rules().iter().collect();
    while let Some(rule) = stack.pop() {
        let found = rule
            .conditions()
            .iter()
            .find_map(|condition| in_expression(condition.function()));
        if found.is_some() {
            return found;
        }
        let found = match rule.kind() {
            RuleKind::Tree(children) => {
                stack.extend(children.iter());
                None
            }
            RuleKind::Endpoint(endpoint) => in_expression(endpoint.url()).or_else(|| {
                endpoint
                    .headers()
                    .flat_map(|(_, values)| values.iter())
                    .find_map(in_expression)
            }),
            RuleKind::Error(error) => in_expression(error),
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use crate::config::{BehaviorVersion, Config};
    use crate::{BuildError, DynamicClient};
    use aws_smithy_http_client::test_util::infallible_client_fn;
    use aws_smithy_lang::ShapeId;
    use aws_smithy_types::body::SdkBody;
    use aws_smithy_types::Document;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    // The URI of each request a test client sent, in order.
    type Sent = Arc<Mutex<Vec<String>>>;

    // Builds a client for `service` of the endpoints test model, with `config` layered over the
    // test config. The test config sets no endpoint resolver.
    fn build(
        service: &str,
        config: crate::config::Builder,
    ) -> Result<(DynamicClient, Sent), BuildError> {
        let sent = Sent::default();
        let seen = sent.clone();
        let http_client = infallible_client_fn(move |request| {
            seen.lock().unwrap().push(request.uri().to_string());
            http_1x::Response::builder()
                .status(200)
                .body(SdkBody::from("{}"))
                .unwrap()
        });
        let client = DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/endpoints.json"),
            )
            .service(ShapeId::new(service).unwrap())
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client),
            )
            .config(config)
            .build()?;
        Ok((client, sent))
    }

    #[tokio::test]
    async fn a_call_goes_to_the_endpoint_the_rule_set_resolves() {
        let (client, sent) = build("smithy.example#Gauges", Config::builder()).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(
            vec!["https://prod.gauges.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn a_runtime_plugin_endpoint_resolver_wins_over_the_rules() {
        use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
        use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
        use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
        let plugin = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://override.example.com"),
            )),
        );
        let (client, sent) = build(
            "smithy.example#Gauges",
            Config::builder().runtime_plugin(plugin),
        )
        .unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["https://override.example.com/"], *sent.lock().unwrap());
    }

    #[tokio::test]
    async fn a_runtime_plugin_resolver_lets_a_rule_set_with_an_unknown_function_build() {
        use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
        use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
        use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
        let plugin = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://override.example.com"),
            )),
        );
        let config = Config::builder().runtime_plugin(plugin);
        let (client, sent) = build("smithy.example#Custom", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["https://override.example.com/"], *sent.lock().unwrap());
    }

    #[test]
    fn a_rule_set_with_an_unknown_function_fails_build() {
        use crate::error::BuildErrorKind;
        let error = build("smithy.example#Custom", Config::builder())
            .err()
            .unwrap();
        let BuildErrorKind::UnknownEndpointFunction { function, .. } = error.kind() else {
            panic!("{error:?}");
        };
        assert_eq!("example.lookup", function);
    }

    #[tokio::test]
    async fn static_context_params_win_over_defaults() {
        let (client, sent) = build("smithy.example#Bound", Config::builder()).unwrap();
        client.call("GetWidget").send().await.unwrap();
        assert_eq!(
            vec!["https://static.beta.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn a_context_param_member_wins_over_static_context_params() {
        let (client, sent) = build("smithy.example#Bound", Config::builder()).unwrap();
        client
            .call("GetWidget")
            .input(Document::Object(
                [("name".to_owned(), Document::String("gear".to_owned()))].into(),
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            vec!["https://gear.beta.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn a_context_param_member_of_another_type_fails_the_call() {
        use aws_smithy_runtime_api::client::result::SdkError;
        use aws_smithy_types::Number;
        let (client, sent) = build("smithy.example#Bound", Config::builder()).unwrap();
        // Without the member, the call uses the static value and succeeds.
        client.call("GetCount").send().await.unwrap();
        let input =
            Document::Object([("count".to_owned(), Document::Number(Number::PosInt(1)))].into());
        let error = client
            .call("GetCount")
            .input(input)
            .send()
            .await
            .unwrap_err();
        assert!(
            matches!(error, SdkError::ConstructionFailure(_)),
            "{error:?}"
        );
        assert_eq!(
            vec!["https://static.prod.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn a_required_context_param_member_that_is_unset_or_blank_fails_the_call() {
        use aws_smithy_runtime_api::client::result::SdkError;
        let (client, sent) = build("smithy.example#Bound", Config::builder()).unwrap();
        let bucket = |value: &str| {
            Document::Object([("bucket".to_owned(), Document::String(value.to_owned()))].into())
        };
        for input in [
            Document::Object(Default::default()),
            bucket(""),
            bucket("   "),
        ] {
            let error = client
                .call("GetBucket")
                .input(input)
                .send()
                .await
                .unwrap_err();
            assert!(
                matches!(error, SdkError::ConstructionFailure(_)),
                "{error:?}"
            );
        }
        assert!(sent.lock().unwrap().is_empty());
        client
            .call("GetBucket")
            .input(bucket("pail"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            vec!["https://pail.prod.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn the_region_built_in_comes_from_the_config() {
        use crate::config::Region;
        let config = Config::builder().region(Region::new("us-west-2"));
        let (client, sent) = build("smithy.example#Bound", config).unwrap();
        client.call("GetWidget").send().await.unwrap();
        assert_eq!(
            vec!["https://static.beta.us-west-2.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn a_per_call_region_override_changes_the_endpoint() {
        use crate::config::Region;
        let config = Config::builder().region(Region::new("us-west-2"));
        let (client, sent) = build("smithy.example#Bound", config).unwrap();
        client
            .call("GetWidget")
            .config_override(Config::builder().region(Region::new("eu-west-1")))
            .send()
            .await
            .unwrap();
        assert_eq!(
            vec!["https://static.beta.eu-west-1.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[cfg(feature = "aws")]
    #[tokio::test]
    async fn an_aws_function_resolves_with_the_aws_feature() {
        let (client, sent) = build("smithy.example#Partitioned", Config::builder()).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["https://gauges.amazonaws.com/"], *sent.lock().unwrap());
    }

    #[cfg(not(feature = "aws"))]
    #[tokio::test]
    async fn a_runtime_plugin_resolver_lets_rules_with_a_missing_function_build() {
        use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
        use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
        use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
        let plugin = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://override.example.com"),
            )),
        );
        let config = Config::builder().runtime_plugin(plugin);
        let (client, sent) = build("smithy.example#Partitioned", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["https://override.example.com/"], *sent.lock().unwrap());
    }

    #[cfg(not(feature = "aws"))]
    #[test]
    fn an_aws_function_fails_build_without_the_aws_feature() {
        use crate::error::BuildErrorKind;
        let error = build("smithy.example#Partitioned", Config::builder())
            .err()
            .unwrap();
        let BuildErrorKind::UnknownEndpointFunction { function, .. } = error.kind() else {
            panic!("{error:?}");
        };
        assert_eq!("aws.partition", function);
    }
}
