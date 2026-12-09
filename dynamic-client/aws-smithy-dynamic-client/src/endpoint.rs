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
mod host_prefix;
mod interceptor;
// Left out of the published package: see the file.
#[cfg(all(test, feature = "aws"))]
mod model_tests;
mod params;
mod resolver;
mod value;

pub(crate) use interceptor::EndpointParamsInterceptor;
pub use params::BoundEndpointParams;
pub(crate) use params::{EndpointParamsError, RuleParameter};
pub(crate) use resolver::{DefaultResolver, Outer};

use crate::error::BuildError;
use aws_smithy_dynamic_client_api::endpoint::EndpointParams;
use aws_smithy_lang::endpoint_rules::{
    ClientContextParams, CompileOptions, EndpointBdd, EndpointRuleSet, Expression, ExpressionKind,
    Parameter, Rule, RuleKind,
};
use aws_smithy_lang::shape::ServiceView;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::endpoint::SharedEndpointResolver;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_types::config_bag::{ConfigBag, Layer, Storable, StoreReplace};
use expression::LowerError;
use functions::Function;
use std::fmt;
use std::sync::Arc;

// The endpoint rules of a service, as `build()` sets them up.
pub(crate) struct ServiceEndpoints {
    pub(crate) parameters: Arc<[RuleParameter]>,
    // The rules that make the default resolver, when the service has rules.
    rules: Option<Rules>,
    // The name of a function the rules call and the client lacks. A runtime plugin can still set
    // an endpoint resolver, so `build()` fails only when none does.
    missing_function: Option<String>,
}

// The endpoint rules of a service, in the form the model holds.
enum Rules {
    Bdd(EndpointBdd),
    RuleSet(EndpointRuleSet),
}

impl ServiceEndpoints {
    // Reads the endpoint rules of `service` and their parameters. Returns `None` when the
    // service has no rules. Fails when the rules don't decode. `build()` makes the default
    // resolver after it applies the runtime plugins, so a plugin resolver doesn't pay for rules
    // it replaces.
    pub(crate) fn configure(service: &ServiceView<'_>) -> Result<Option<Self>, BuildError> {
        let invalid =
            |source: BoxError| BuildError::invalid_endpoint_rules(service.id().clone(), source);
        let traits = service.traits();
        let client_context = traits
            .get_as::<ClientContextParams>()
            .map_err(|e| invalid(e.into()))?;
        let parameter = |parameter: &Parameter| {
            let in_client_context = client_context
                .as_ref()
                .is_some_and(|params| params.get(parameter.name()).is_some());
            RuleParameter::new(parameter, in_client_context)
        };
        let bdd = match traits
            .get_as::<EndpointBdd>()
            .map_err(|e| invalid(e.into()))?
        {
            Some(bdd) => bdd,
            None => match traits
                .get_as::<EndpointRuleSet>()
                .map_err(|e| invalid(e.into()))?
            {
                Some(rule_set) => {
                    let parameters = rule_set.parameters().iter().map(parameter).collect();
                    let missing_function = missing_function(&rule_set);
                    return Ok(Some(Self {
                        parameters,
                        rules: Some(Rules::RuleSet(rule_set)),
                        missing_function,
                    }));
                }
                None => return Ok(None),
            },
        };
        let parameters: Arc<[RuleParameter]> = bdd.parameters().iter().map(parameter).collect();
        Ok(Some(Self {
            parameters,
            rules: Some(Rules::Bdd(bdd)),
            missing_function: None,
        }))
    }

    // Builds the default resolver when no runtime plugin or `endpoint_url` set one, stores it on
    // `components`, and returns it so `build()` can add it to the runtime plugins of each call.
    pub(crate) fn install_resolver(
        &mut self,
        service: &ShapeId,
        components: &mut RuntimeComponentsBuilder,
    ) -> Result<Option<SharedEndpointResolver>, BuildError> {
        if self.missing_function.is_some() || components.endpoint_resolver().is_some() {
            return Ok(None);
        }
        let Some(rules) = self.rules.take() else {
            return Ok(None);
        };
        let invalid =
            |source: BoxError| BuildError::invalid_endpoint_rules(service.clone(), source);
        let bdd = match rules {
            Rules::Bdd(bdd) => bdd,
            Rules::RuleSet(rule_set) => rule_set
                .compile(&CompileOptions::default())
                .map_err(|e| invalid(e.into()))?,
        };
        match DefaultResolver::new(&bdd, self.parameters.clone()) {
            Ok(resolver) => {
                let resolver = SharedEndpointResolver::new(resolver);
                components.set_endpoint_resolver(Some(resolver.clone()));
                Ok(Some(resolver))
            }
            Err(LowerError::UnknownFunction(function)) => {
                self.missing_function = Some(function);
                Ok(None)
            }
            Err(error) => Err(invalid(error.into())),
        }
    }

    // Checks the config once `build()` has applied the runtime plugins. Rules that call a
    // function the client lacks can't resolve endpoints. So the check fails on a missing function
    // when no runtime plugin set an endpoint resolver of its own. It also fails on an
    // `EndpointParams` value the rules don't allow.
    pub(crate) fn validate(
        &self,
        service: &ShapeId,
        components: &RuntimeComponentsBuilder,
        cfg: &ConfigBag,
    ) -> Result<(), BuildError> {
        if let Some(function) = &self.missing_function {
            if components.endpoint_resolver().is_none() {
                return Err(BuildError::unknown_endpoint_function(
                    service.clone(),
                    function.clone(),
                ));
            }
        }
        // The endpoint params interceptor checks `EndpointParams` again on each call, with the
        // per-call values.
        BoundEndpointParams::defaults(&self.parameters)
            .apply(cfg.load::<EndpointParams>())
            .map_err(|error| BuildError::invalid_endpoint_param(service.clone(), error))
    }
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

// The `endpoint_url` of a config, stored as the value of a parameter with the `SDK::Endpoint`
// built-in.
#[derive(Clone, Debug)]
pub(crate) struct EndpointUrl(pub(crate) String);

impl Storable for EndpointUrl {
    type Storer = StoreReplace<Self>;
}

// Applies the `endpoint_url` of a config to the parts of that config. `parameters` holds the
// parameters of the service's endpoint rules, or `None` when the service has none. A parameter
// with the `SDK::Endpoint` built-in gets the URL, as the Smithy rules engine requires. Otherwise,
// a static endpoint resolver replaces the rules, as `endpoint_url` does in generated smithy-rs
// clients outside the AWS SDK. Fails when the static endpoint has no scheme or no host.
//
// A resolver already in `components` comes from `endpoint_resolver(..)` of the same config. That
// resolver replaces the URL, as in generated clients, so this function sets no static resolver.
pub(crate) fn apply_endpoint_url(
    url: String,
    parameters: Option<&[RuleParameter]>,
    layer: &mut Layer,
    components: &mut RuntimeComponentsBuilder,
) -> Result<(), InvalidEndpointUrl> {
    if parameters
        .into_iter()
        .flatten()
        .any(|parameter| parameter.built_in.as_deref() == Some("SDK::Endpoint"))
    {
        layer.store_put(EndpointUrl(url));
        return Ok(());
    }
    if components.endpoint_resolver().is_some() {
        return Ok(());
    }
    match url.parse::<http_1x::Uri>() {
        Ok(uri) if uri.scheme().is_some() && uri.host().is_some() => {
            components.set_endpoint_resolver(Some(StaticUriEndpointResolver::uri(url)));
            Ok(())
        }
        Ok(_) => Err(InvalidEndpointUrl { url, source: None }),
        Err(source) => Err(InvalidEndpointUrl {
            url,
            source: Some(source),
        }),
    }
}

// An `endpoint_url` with no scheme or no host, or one that doesn't parse.
#[derive(Debug)]
pub(crate) struct InvalidEndpointUrl {
    url: String,
    source: Option<http_1x::uri::InvalidUri>,
}

impl fmt::Display for InvalidEndpointUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the endpoint URL `{}` needs a scheme and a host, such as `https://example.com`",
            self.url
        )
    }
}

impl std::error::Error for InvalidEndpointUrl {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use crate::config::{BehaviorVersion, Config, EndpointParam, EndpointParams};
    use crate::{BoundEndpointParams, BuildError, DynamicClient};
    use aws_smithy_http_client::test_util::infallible_client_fn;
    use aws_smithy_lang::endpoint_rules::ParameterType;
    use aws_smithy_lang::ShapeId;
    use aws_smithy_runtime_api::client::endpoint::{
        EndpointFuture, EndpointResolverParams, ResolveEndpoint,
    };
    use aws_smithy_types::body::SdkBody;
    use aws_smithy_types::endpoint::Endpoint;
    use aws_smithy_types::DocumentV2;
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

    // An endpoint resolver that sends every call to one URL, and records the bound endpoint params
    // of each call.
    #[derive(Debug, Default)]
    struct Recorder(Arc<Mutex<Vec<BoundEndpointParams>>>);

    impl ResolveEndpoint for Recorder {
        fn resolve_endpoint<'a>(
            &'a self,
            params: &'a EndpointResolverParams,
        ) -> EndpointFuture<'a> {
            let params = params.get::<BoundEndpointParams>().unwrap();
            self.0.lock().unwrap().push(params.clone());
            EndpointFuture::ready(Ok(Endpoint::builder()
                .url("https://recorded.example.com")
                .build()))
        }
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
    fn a_rule_set_that_does_not_compile_fails_build() {
        use crate::error::BuildErrorKind;
        let error = build("smithy.example#BadRules", Config::builder())
            .err()
            .unwrap();
        assert!(
            matches!(error.kind(), BuildErrorKind::InvalidEndpointRules { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_plugin_resolver_skips_the_rule_set_compile() {
        use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
        use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
        use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
        // The rule set of `BadRules` doesn't compile, but this resolver replaces it.
        let plugin = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://override.example.com"),
            )),
        );
        let config = Config::builder().runtime_plugin(plugin);
        let (client, sent) = build("smithy.example#BadRules", config).unwrap();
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
    async fn a_static_context_param_wins_over_a_context_param_member() {
        let (client, sent) = build("smithy.example#Bound", Config::builder()).unwrap();
        client
            .call("GetWidget")
            .input(DocumentV2::Object(
                [("name".to_owned(), DocumentV2::String("gear".to_owned()))].into(),
            ))
            .send()
            .await
            .unwrap();
        // The rules engine spec makes `@staticContextParams` more specific than `@contextParam`.
        assert_eq!(
            vec!["https://static.beta.example.com/"],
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
        let input = DocumentV2::Object(
            [("count".to_owned(), DocumentV2::Number(Number::PosInt(1)))].into(),
        );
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
            DocumentV2::Object([("bucket".to_owned(), DocumentV2::String(value.to_owned()))].into())
        };
        for input in [
            DocumentV2::Object(Default::default()),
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

    const ACCELERATE: EndpointParam<bool> = EndpointParam::from_static("Accelerate");
    const FLAG: EndpointParam<String> = EndpointParam::from_static("Flag");

    #[tokio::test]
    async fn a_runtime_plugin_resolver_reads_the_bound_endpoint_params() {
        use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
        use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
        const STAGE: EndpointParam<String> = EndpointParam::from_static("Stage");
        const NAME: EndpointParam<String> = EndpointParam::from_static("Name");
        let recorder = Recorder::default();
        let recorded = recorder.0.clone();
        let plugin = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(recorder)),
        );
        let config = Config::builder()
            .runtime_plugin(plugin)
            .put(EndpointParams::new().set(&ACCELERATE, true));
        #[cfg(feature = "aws")]
        let config = config.region(crate::config::Region::new("us-west-2"));
        let (client, _) = build("smithy.example#Bound", config).unwrap();
        client.call("GetWidget").send().await.unwrap();
        client
            .call("GetBucket")
            .input(DocumentV2::Object(
                [("bucket".to_owned(), DocumentV2::String("pail".to_owned()))].into(),
            ))
            .send()
            .await
            .unwrap();
        let recorded = recorded.lock().unwrap();
        let [widget, bucket] = recorded.as_slice() else {
            panic!("{recorded:?}");
        };
        // `GetWidget` sets `Stage` and `Name` with `@staticContextParams`.
        assert_eq!(Some("beta".to_owned()), widget.get(&STAGE).unwrap());
        assert_eq!(Some("static".to_owned()), widget.get(&NAME).unwrap());
        // `GetBucket` sets `Name` from its `@contextParam` member, and `Stage` keeps its default.
        assert_eq!(Some("prod".to_owned()), bucket.get(&STAGE).unwrap());
        assert_eq!(Some("pail".to_owned()), bucket.get(&NAME).unwrap());
        for params in [widget, bucket] {
            assert_eq!(Some(true), params.get(&ACCELERATE).unwrap());
            assert_eq!(None, params.get(&FLAG).unwrap());
            #[cfg(feature = "aws")]
            assert_eq!(
                Some("us-west-2".to_owned()),
                params.get(&EndpointParam::<String>::new("Region")).unwrap()
            );
        }
    }

    #[tokio::test]
    async fn an_endpoint_resolver_lets_a_rule_set_with_an_unknown_function_build() {
        let config = Config::builder().endpoint_resolver(Recorder::default());
        let (client, sent) = build("smithy.example#Custom", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["https://recorded.example.com/"], *sent.lock().unwrap());
    }

    #[tokio::test]
    async fn an_endpoint_resolver_replaces_an_endpoint_url() {
        let config = Config::builder()
            .endpoint_resolver(Recorder::default())
            .endpoint_url("http://localhost:4566");
        let (client, sent) = build("smithy.example#Gauges", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["https://recorded.example.com/"], *sent.lock().unwrap());
    }

    #[tokio::test]
    async fn an_endpoint_resolver_reads_the_endpoint_url_as_the_sdk_endpoint_built_in() {
        let recorder = Recorder::default();
        let recorded = recorder.0.clone();
        let config = Config::builder()
            .endpoint_url("https://custom.example.com")
            .endpoint_resolver(recorder);
        let (client, _) = build("smithy.example#CustomEndpoint", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        let endpoint = EndpointParam::<String>::new("Endpoint");
        assert_eq!(
            Some("https://custom.example.com".to_owned()),
            recorded.lock().unwrap()[0].get(&endpoint).unwrap()
        );
    }

    #[tokio::test]
    async fn a_per_call_endpoint_resolver_applies_only_to_that_call() {
        let (client, sent) = build("smithy.example#Gauges", Config::builder()).unwrap();
        client
            .call("GetGauge")
            .config_override(Config::builder().endpoint_resolver(Recorder::default()))
            .send()
            .await
            .unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(
            vec![
                "https://recorded.example.com/",
                "https://prod.gauges.example.com/"
            ],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn endpoint_params_set_a_client_context_param() {
        let config = Config::builder().put(EndpointParams::new().set(&ACCELERATE, true));
        let (client, sent) = build("smithy.example#Bound", config).unwrap();
        client.call("GetWidget").send().await.unwrap();
        assert_eq!(
            vec!["https://accelerate.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn endpoint_params_set_a_built_in_without_a_setting() {
        let config = Config::builder().put(EndpointParams::new().set(&FLAG, "red"));
        let (client, sent) = build("smithy.example#Bound", config).unwrap();
        client.call("GetWidget").send().await.unwrap();
        assert_eq!(vec!["https://red.flag.example.com/"], *sent.lock().unwrap());
    }

    #[tokio::test]
    async fn a_per_call_set_wins_over_the_client_set() {
        let config = Config::builder().put(EndpointParams::new().set(&FLAG, "red"));
        let (client, sent) = build("smithy.example#Bound", config).unwrap();
        client
            .call("GetWidget")
            .config_override(Config::builder().put(EndpointParams::new().set(&FLAG, "blue")))
            .send()
            .await
            .unwrap();
        assert_eq!(
            vec!["https://blue.flag.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn a_per_call_unset_goes_back_to_the_default() {
        let config = Config::builder().put(EndpointParams::new().set(&ACCELERATE, true));
        let (client, sent) = build("smithy.example#Bound", config).unwrap();
        client
            .call("GetWidget")
            .config_override(Config::builder().put(EndpointParams::new().unset(&ACCELERATE)))
            .send()
            .await
            .unwrap();
        assert_eq!(
            vec!["https://static.beta.example.com/"],
            *sent.lock().unwrap()
        );
    }

    #[test]
    fn build_fails_on_a_parameter_endpoint_params_cannot_set() {
        use crate::endpoint::params::EndpointParamsErrorKind as Kind;
        use crate::error::BuildErrorKind;
        // The parameters, the name the error has, and a check of the error kind.
        type Case = (EndpointParams, &'static str, fn(&Kind) -> bool);
        let cases: [Case; 3] = [
            (
                EndpointParams::new().set(&EndpointParam::<String>::new("Name"), "gear"),
                "Name",
                |kind| matches!(kind, Kind::SetByTheOperation),
            ),
            (
                EndpointParams::new().set(&EndpointParam::<String>::new("Stage"), "beta"),
                "Stage",
                |kind| matches!(kind, Kind::SetByTheOperation),
            ),
            (
                EndpointParams::new().set(&EndpointParam::<String>::new("Accelerate"), "yes"),
                "Accelerate",
                |kind| matches!(kind, Kind::WrongType { kind } if *kind == ParameterType::Boolean),
            ),
        ];
        for (params, name, expected) in cases {
            let error = build("smithy.example#Bound", Config::builder().put(params))
                .err()
                .unwrap();
            let BuildErrorKind::InvalidEndpointParam { source, .. } = error.kind() else {
                panic!("{error:?}");
            };
            assert_eq!(name, source.name());
            assert!(expected(source.kind()), "{source:?}");
        }
    }

    #[test]
    fn build_fails_on_an_unknown_parameter() {
        use crate::endpoint::params::EndpointParamsErrorKind;
        use crate::error::BuildErrorKind;
        let typo = EndpointParam::<bool>::new("Acelerate");
        let config = Config::builder().put(EndpointParams::new().set(&typo, true));
        let error = build("smithy.example#Bound", config).err().unwrap();
        let BuildErrorKind::InvalidEndpointParam { source, .. } = error.kind() else {
            panic!("{error:?}");
        };
        let EndpointParamsErrorKind::Unknown { settable } = source.kind() else {
            panic!("{source:?}");
        };
        // Without the `aws` feature, the client has no `region(..)` setter.
        let expected: &[&str] = if cfg!(feature = "aws") {
            &["Accelerate", "Flag"]
        } else {
            &["Region", "Accelerate", "Flag"]
        };
        assert_eq!(expected, settable.as_slice());
    }

    #[cfg(feature = "aws")]
    #[test]
    fn build_fails_on_a_built_in_with_its_own_setting() {
        use crate::endpoint::params::EndpointParamsErrorKind;
        use crate::error::BuildErrorKind;
        let region = EndpointParam::<String>::new("Region");
        let config = Config::builder().put(EndpointParams::new().set(&region, "us-west-2"));
        let error = build("smithy.example#Bound", config).err().unwrap();
        let BuildErrorKind::InvalidEndpointParam { source, .. } = error.kind() else {
            panic!("{error:?}");
        };
        let EndpointParamsErrorKind::HasASetting { built_in } = source.kind() else {
            panic!("{source:?}");
        };
        assert_eq!("AWS::Region", built_in);
    }

    #[tokio::test]
    async fn a_per_call_parameter_endpoint_params_cannot_set_fails_the_call() {
        use aws_smithy_runtime_api::client::result::SdkError;
        let (client, sent) = build("smithy.example#Bound", Config::builder()).unwrap();
        let unknown = EndpointParam::<bool>::new("Acelerate");
        let error = client
            .call("GetWidget")
            .config_override(Config::builder().put(EndpointParams::new().set(&unknown, true)))
            .send()
            .await
            .unwrap_err();
        assert!(
            matches!(error, SdkError::ConstructionFailure(_)),
            "{error:?}"
        );
        assert!(sent.lock().unwrap().is_empty());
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

    #[tokio::test]
    async fn an_endpoint_url_replaces_rules_without_the_sdk_endpoint_built_in() {
        let config = Config::builder().endpoint_url("http://localhost:4566");
        let (client, sent) = build("smithy.example#Gauges", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["http://localhost:4566/"], *sent.lock().unwrap());
    }

    #[tokio::test]
    async fn the_endpoint_url_is_the_sdk_endpoint_built_in() {
        let config = Config::builder().endpoint_url("https://custom.example.com");
        let (client, sent) = build("smithy.example#CustomEndpoint", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(
            vec!["https://custom.example.com/rules/"],
            *sent.lock().unwrap()
        );
    }

    #[test]
    fn endpoint_params_cannot_set_the_sdk_endpoint_built_in() {
        use crate::endpoint::params::EndpointParamsErrorKind;
        use crate::error::BuildErrorKind;
        let endpoint = EndpointParam::<String>::new("Endpoint");
        let config = Config::builder()
            .put(EndpointParams::new().set(&endpoint, "https://custom.example.com"));
        let error = build("smithy.example#CustomEndpoint", config)
            .err()
            .unwrap();
        let BuildErrorKind::InvalidEndpointParam { source, .. } = error.kind() else {
            panic!("{error:?}");
        };
        let EndpointParamsErrorKind::HasASetting { built_in } = source.kind() else {
            panic!("{source:?}");
        };
        assert_eq!("SDK::Endpoint", built_in);
    }

    #[tokio::test]
    async fn an_endpoint_url_is_the_endpoint_of_a_service_without_rules() {
        let config = Config::builder().endpoint_url("http://localhost:4566");
        let (client, sent) = build("smithy.example#Unruled", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["http://localhost:4566/"], *sent.lock().unwrap());
    }

    #[tokio::test]
    async fn a_per_call_endpoint_url_applies_only_to_that_call() {
        let config = Config::builder().endpoint_url("http://localhost:4566");
        let (client, sent) = build("smithy.example#Gauges", config).unwrap();
        client
            .call("GetGauge")
            .config_override(Config::builder().endpoint_url("http://localhost:9000"))
            .send()
            .await
            .unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(
            vec!["http://localhost:9000/", "http://localhost:4566/"],
            *sent.lock().unwrap()
        );
    }

    #[test]
    fn build_fails_on_an_endpoint_url_without_a_scheme() {
        use crate::error::BuildErrorKind;
        let config = Config::builder().endpoint_url("localhost:4566");
        let error = build("smithy.example#Gauges", config).err().unwrap();
        assert!(
            matches!(error.kind(), BuildErrorKind::InvalidEndpointUrl { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_per_call_endpoint_url_without_a_scheme_fails_the_call() {
        use aws_smithy_runtime_api::client::result::SdkError;
        let (client, sent) = build("smithy.example#Gauges", Config::builder()).unwrap();
        let error = client
            .call("GetGauge")
            .config_override(Config::builder().endpoint_url("localhost:4566"))
            .send()
            .await
            .unwrap_err();
        assert!(
            matches!(error, SdkError::ConstructionFailure(_)),
            "{error:?}"
        );
        assert!(sent.lock().unwrap().is_empty());
    }

    fn named(name: &str) -> DocumentV2 {
        DocumentV2::Object([("name".to_owned(), DocumentV2::String(name.to_owned()))].into())
    }

    #[tokio::test]
    async fn a_host_prefix_goes_in_front_of_the_endpoint_host() {
        let (client, sent) = build("smithy.example#Prefixed", Config::builder()).unwrap();
        client.call("GetData").send().await.unwrap();
        client
            .call("GetNamed")
            .input(named("gear"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            vec![
                "https://data.prod.gauges.example.com/",
                "https://gear-api.prod.gauges.example.com/"
            ],
            *sent.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn a_host_prefix_applies_to_an_endpoint_url() {
        let config = Config::builder().endpoint_url("http://localhost:4566");
        let (client, sent) = build("smithy.example#Prefixed", config).unwrap();
        client.call("GetData").send().await.unwrap();
        assert_eq!(vec!["http://data.localhost:4566/"], *sent.lock().unwrap());
    }

    #[tokio::test]
    async fn a_host_label_that_is_missing_empty_or_not_valid_in_a_host_fails_the_call() {
        use aws_smithy_runtime_api::client::result::SdkError;
        let (client, sent) = build("smithy.example#Prefixed", Config::builder()).unwrap();
        let inputs = [
            DocumentV2::Object(Default::default()),
            named(""),
            named("a/b"),
            named("evil.example.com"),
            named("user@evil.example.com"),
            named("a:8080"),
            named("a_b"),
            named(&"a".repeat(64)),
        ];
        for input in inputs {
            let error = client
                .call("GetNamed")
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
    }

    #[cfg(not(feature = "aws"))]
    #[tokio::test]
    async fn an_endpoint_url_lets_rules_with_a_missing_function_build() {
        let config = Config::builder().endpoint_url("http://localhost:4566");
        let (client, sent) = build("smithy.example#Partitioned", config).unwrap();
        client.call("GetGauge").send().await.unwrap();
        assert_eq!(vec!["http://localhost:4566/"], *sent.lock().unwrap());
    }

    #[cfg(feature = "aws")]
    mod sdk_config_endpoint_url {
        use super::build;
        use crate::config::{Builder, Config};
        use aws_types::origin::Origin;
        use aws_types::service_config::{LoadServiceConfig, ServiceConfigKey};
        use aws_types::SdkConfig;
        use std::sync::{Arc, Mutex};

        // The service ID, env name, and profile name of each lookup.
        type Lookups = Arc<Mutex<Vec<(String, String, String)>>>;

        // Returns `url` for every service, and records each lookup.
        #[derive(Debug)]
        struct ServiceUrl {
            url: Option<&'static str>,
            lookups: Lookups,
        }

        impl LoadServiceConfig for ServiceUrl {
            fn load_config(&self, key: ServiceConfigKey<'_>) -> Option<String> {
                self.lookups.lock().unwrap().push((
                    key.service_id().to_owned(),
                    key.env().to_owned(),
                    key.profile().to_owned(),
                ));
                self.url.map(str::to_owned)
            }
        }

        // Returns an `SdkConfig` with the shared URL `shared`, whose origin is `origin`. Its
        // service config loader returns `service` for every service.
        fn sdk_config(
            shared: Option<&str>,
            origin: Origin,
            service: Option<&'static str>,
        ) -> (SdkConfig, Lookups) {
            let lookups = Lookups::default();
            let mut builder = SdkConfig::builder().service_config(ServiceUrl {
                url: service,
                lookups: lookups.clone(),
            });
            builder.set_endpoint_url(shared.map(str::to_owned));
            builder.insert_origin("endpoint_url", origin);
            (builder.build(), lookups)
        }

        #[tokio::test]
        async fn a_service_url_wins_over_the_shared_url() {
            let (sdk_config, lookups) = sdk_config(
                Some("https://shared.example.com"),
                Origin::shared_environment_variable(),
                Some("https://service.example.com"),
            );
            let config = Builder::from(&sdk_config);
            let (client, sent) = build("smithy.example#CustomEndpoint", config).unwrap();
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://service.example.com/rules/"],
                *sent.lock().unwrap()
            );
            assert_eq!(
                vec![(
                    "Custom Endpoint".to_owned(),
                    "AWS_ENDPOINT_URL".to_owned(),
                    "endpoint_url".to_owned()
                )],
                *lookups.lock().unwrap()
            );
        }

        #[tokio::test]
        async fn a_shared_url_set_in_code_wins_over_a_service_url() {
            let (sdk_config, lookups) = sdk_config(
                Some("https://shared.example.com"),
                Origin::shared_config(),
                Some("https://service.example.com"),
            );
            let config = Builder::from(&sdk_config);
            let (client, sent) = build("smithy.example#CustomEndpoint", config).unwrap();
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://shared.example.com/rules/"],
                *sent.lock().unwrap()
            );
            assert!(lookups.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn the_shared_url_is_used_without_a_service_url() {
            let (sdk_config, _) = sdk_config(
                Some("https://shared.example.com"),
                Origin::shared_environment_variable(),
                None,
            );
            let config = Builder::from(&sdk_config);
            let (client, sent) = build("smithy.example#CustomEndpoint", config).unwrap();
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://shared.example.com/rules/"],
                *sent.lock().unwrap()
            );
        }

        #[tokio::test]
        async fn an_endpoint_url_layered_after_the_sdk_config_wins() {
            let (sdk_config, _) =
                sdk_config(None, Origin::unknown(), Some("https://service.example.com"));
            let config = Builder::from(&sdk_config)
                .merge(Config::builder().endpoint_url("https://later.example.com"));
            let (client, sent) = build("smithy.example#CustomEndpoint", config).unwrap();
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://later.example.com/rules/"],
                *sent.lock().unwrap()
            );
        }

        #[tokio::test]
        async fn an_sdk_config_without_a_url_keeps_an_earlier_endpoint_url() {
            let (sdk_config, _) = sdk_config(None, Origin::unknown(), None);
            let config = Config::builder()
                .endpoint_url("https://earlier.example.com")
                .merge(Builder::from(&sdk_config));
            let (client, sent) = build("smithy.example#CustomEndpoint", config).unwrap();
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://earlier.example.com/rules/"],
                *sent.lock().unwrap()
            );
        }

        #[tokio::test]
        async fn a_per_call_sdk_config_without_a_url_keeps_an_earlier_endpoint_url() {
            let (client, sent) = build("smithy.example#CustomEndpoint", Config::builder()).unwrap();
            let (sdk_config, _) = sdk_config(None, Origin::unknown(), None);
            let config_override = Config::builder()
                .endpoint_url("https://earlier.example.com")
                .merge(Builder::from(&sdk_config));
            client
                .call("GetGauge")
                .config_override(config_override)
                .send()
                .await
                .unwrap();
            assert_eq!(
                vec!["https://earlier.example.com/rules/"],
                *sent.lock().unwrap()
            );
        }

        #[tokio::test]
        async fn a_service_without_an_sdk_id_has_no_service_url() {
            let (sdk_config, lookups) = sdk_config(
                Some("https://shared.example.com"),
                Origin::shared_environment_variable(),
                Some("https://service.example.com"),
            );
            let config = Builder::from(&sdk_config);
            let (client, sent) = build("smithy.example#Gauges", config).unwrap();
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(vec!["https://shared.example.com/"], *sent.lock().unwrap());
            assert!(lookups.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn a_per_call_sdk_config_resolves_for_the_service() {
            let (client, sent) = build("smithy.example#CustomEndpoint", Config::builder()).unwrap();
            let (sdk_config, _) =
                sdk_config(None, Origin::unknown(), Some("https://service.example.com"));
            client
                .call("GetGauge")
                .config_override(Builder::from(&sdk_config))
                .send()
                .await
                .unwrap();
            assert_eq!(
                vec!["https://service.example.com/rules/"],
                *sent.lock().unwrap()
            );
        }
    }

    #[cfg(feature = "aws")]
    mod aws_built_ins {
        use super::{build, Recorder, Sent};
        use crate::config::{
            AccountIdEndpointMode, Config, EndpointParam, EndpointParams, Region, UseDualStack,
            UseFips,
        };
        use crate::DynamicClient;
        use aws_credential_types::Credentials;

        // A client of the service with the AWS built-ins, with `config` layered over a region and
        // test credentials.
        fn client(config: crate::config::Builder) -> (DynamicClient, Sent) {
            let signed = Config::builder()
                .region(Region::new("us-west-2"))
                .credentials_provider(Credentials::for_tests())
                .merge(config);
            build("smithy.example#AwsBuiltIns", signed).unwrap()
        }

        #[tokio::test]
        async fn the_use_fips_and_use_dual_stack_keys_set_their_built_ins() {
            for (config, expected) in [
                (Config::builder(), "https://plain.example.com/"),
                (
                    Config::builder().put(UseFips(true)),
                    "https://fips.example.com/",
                ),
                (
                    Config::builder().put(UseDualStack(true)),
                    "https://dualstack.example.com/",
                ),
                (
                    Config::builder().put(UseFips(true)).put(UseDualStack(true)),
                    "https://fips.dualstack.example.com/",
                ),
            ] {
                let (client, sent) = client(config);
                client.call("GetGauge").send().await.unwrap();
                assert_eq!(vec![expected], *sent.lock().unwrap());
            }
        }

        #[tokio::test]
        async fn a_per_call_key_wins_over_the_client_key() {
            let (client, sent) = client(Config::builder().put(UseFips(true)));
            client
                .call("GetGauge")
                .config_override(Config::builder().put(UseFips(false)))
                .send()
                .await
                .unwrap();
            assert_eq!(vec!["https://plain.example.com/"], *sent.lock().unwrap());
        }

        #[tokio::test]
        async fn the_account_id_endpoint_mode_key_sets_its_built_in_as_a_string() {
            let (client, sent) = client(Config::builder().put(AccountIdEndpointMode::Required));
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://required.mode.example.com/"],
                *sent.lock().unwrap()
            );
        }

        fn with_account_id() -> Credentials {
            Credentials::builder()
                .access_key_id("ANOTREAL")
                .secret_access_key("notreal")
                .account_id("123456789012")
                .provider_name("test")
                .build()
        }

        // The account ID rule needs the mode set and not `disabled`, as in DynamoDB's rules.
        // Without the key, the mode is `preferred`.
        #[tokio::test]
        async fn the_account_id_comes_from_the_identity() {
            let (client, sent) = client(Config::builder().credentials_provider(with_account_id()));
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://123456789012.account.example.com/"],
                *sent.lock().unwrap()
            );
        }

        #[tokio::test]
        async fn an_endpoint_resolver_gets_the_account_id_from_the_identity() {
            let recorder = Recorder::default();
            let recorded = recorder.0.clone();
            let config = Config::builder()
                .credentials_provider(with_account_id())
                .endpoint_resolver(recorder);
            let (client, _) = client(config);
            client.call("GetGauge").send().await.unwrap();
            let account_id = EndpointParam::<String>::new("AccountId");
            assert_eq!(
                Some("123456789012".to_owned()),
                recorded.lock().unwrap()[0].get(&account_id).unwrap()
            );
        }

        #[tokio::test]
        async fn a_disabled_account_id_endpoint_mode_skips_the_account_id() {
            let config = Config::builder()
                .credentials_provider(with_account_id())
                .put(AccountIdEndpointMode::Disabled);
            let (client, sent) = client(config);
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(vec!["https://plain.example.com/"], *sent.lock().unwrap());
        }

        #[tokio::test]
        async fn sdk_config_sets_the_keys() {
            let sdk_config = aws_types::SdkConfig::builder()
                .use_fips(true)
                .use_dual_stack(true)
                .build();
            let (client, sent) = client(crate::config::Builder::from(&sdk_config));
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://fips.dualstack.example.com/"],
                *sent.lock().unwrap()
            );
        }

        #[test]
        fn endpoint_params_cannot_set_a_built_in_with_its_own_setting() {
            use crate::endpoint::params::EndpointParamsErrorKind;
            use crate::error::BuildErrorKind;
            for (name, expected) in [
                ("UseFIPS", "AWS::UseFIPS"),
                ("UseDualStack", "AWS::UseDualStack"),
            ] {
                let param = EndpointParam::<bool>::new(name);
                let config = Config::builder()
                    .region(Region::new("us-west-2"))
                    .put(EndpointParams::new().set(&param, true));
                let error = build("smithy.example#AwsBuiltIns", config).err().unwrap();
                let BuildErrorKind::InvalidEndpointParam { source, .. } = error.kind() else {
                    panic!("{error:?}");
                };
                let EndpointParamsErrorKind::HasASetting { built_in } = source.kind() else {
                    panic!("{source:?}");
                };
                assert_eq!(expected, built_in);
            }
        }

        #[tokio::test]
        async fn sdk_config_sets_the_endpoint_url() {
            let sdk_config = aws_types::SdkConfig::builder()
                .endpoint_url("https://custom.example.com")
                .build();
            let (client, sent) = client(crate::config::Builder::from(&sdk_config));
            client.call("GetGauge").send().await.unwrap();
            assert_eq!(
                vec!["https://custom.example.com/rules/"],
                *sent.lock().unwrap()
            );
        }
    }
}
