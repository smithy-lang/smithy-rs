/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The builder for a dynamic client, and the steps of `build()`.

use super::child::ChildClient;
use super::{modeled_sdk_id, sdk_id, DynamicClient, ServiceState};
use crate::auth::DefaultAuthSchemeResolver;
use crate::config::{self, puts_plugin, Applies, ConfigParts, Put};
use crate::endpoint::{apply_endpoint_url, RuleParameter, ServiceEndpoints};
use crate::error::{BuildError, MissingHttpClient};
use crate::protocol;
use aws_smithy_dynamic_client_api::customization::SharedModelTransformer;
use aws_smithy_lang::runtime_schema::{Materialization, RuntimeSchemaSet};
use aws_smithy_lang::shape::ServiceView;
use aws_smithy_lang::traversal::Walker;
use aws_smithy_lang::{Model, ShapeId};
use aws_smithy_runtime::client::defaults::{default_plugins, DefaultPluginParams};
use aws_smithy_runtime::client::http::connection_poisoning::ConnectionPoisoningInterceptor;
#[cfg(not(feature = "aws"))]
use aws_smithy_runtime::client::identity::IdentityCache;
use aws_smithy_runtime::client::orchestrator::AuthSchemeAndEndpointOrchestrationV2;
use aws_smithy_runtime::client::retries::classifiers::HttpStatusCodeClassifier;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::behavior_version::BehaviorVersion;
use aws_smithy_runtime_api::client::identity::SharedIdentityCache;
use aws_smithy_runtime_api::client::interceptors::SharedInterceptor;
use aws_smithy_runtime_api::client::runtime_components::{
    RuntimeComponentsBuilder, SharedConfigValidator,
};
use aws_smithy_runtime_api::client::runtime_plugin::{
    Order, RuntimePlugin, RuntimePlugins, SharedRuntimePlugin, StaticRuntimePlugin,
};
use aws_smithy_runtime_api::shared::IntoShared;
use aws_smithy_schema::protocol::{
    ServiceShapeName, ServiceShapeNamespace, ServiceVersion, ServiceXmlNamespace,
};
use aws_smithy_types::config_bag::{ConfigBag, Layer};
use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// A builder for a [`DynamicClient`].
#[derive(Clone, Debug, Default)]
pub struct DynamicClientBuilder {
    model_file: Option<PathBuf>,
    model: Option<Model>,
    service: Option<ShapeId>,
    config: config::Builder,
}

impl DynamicClientBuilder {
    /// Sets the path of the Smithy JSON AST file to load the model from.
    ///
    /// [`build`](DynamicClientBuilder::build) reads the file.
    pub fn model_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.model_file = Some(path.into());
        self
    }

    /// Sets the shape ID of the service to call.
    ///
    /// A model with one service needs no service ID. A model with several services needs one.
    pub fn service(mut self, id: ShapeId) -> Self {
        self.service = Some(id);
        self
    }

    /// Layers a config over the config set so far. Each field the new config sets wins.
    ///
    /// Takes a [`Config`](config::Config) or a [`config::Builder`].
    pub fn config(mut self, config: impl Into<config::Builder>) -> Self {
        self.config = self.config.merge(config.into());
        self
    }

    /// Builds the client.
    ///
    /// # Errors
    ///
    /// Returns a [`BuildError`] when one of these is wrong:
    ///
    /// - **Model.** No model file is set, the file fails to load, or the service's shapes are
    ///   invalid.
    /// - **Service.** The model has no service, the [`service`](Self::service) ID matches none,
    ///   or the model has several services and no ID picks one.
    /// - **Protocol.** No protocol is set, and the client supports none of the service's
    ///   protocol traits. An awsQuery service also needs a `version`.
    /// - **Config.** The behavior version is missing, or the config is invalid, such as no HTTP
    ///   client, or retries with no sleep implementation.
    /// - **Endpoint.** The endpoint rules are invalid, or reject an `EndpointParams` value. Rules
    ///   that call a function the client lacks fail, unless a runtime plugin sets an endpoint
    ///   resolver.
    ///   An `endpoint_url` with no scheme or host also fails.
    /// - **Customizations.** The service requires a customization that no runtime plugin
    ///   claims. `build()` reads each claim from
    ///   [`ClaimedCustomization`](config::ClaimedCustomization).
    pub fn build(self) -> Result<DynamicClient, BuildError> {
        let DynamicClientBuilder {
            model_file,
            model,
            service,
            config,
        } = self;
        let model = match model {
            Some(model) => model,
            None => {
                let path = model_file.ok_or_else(BuildError::missing_model)?;
                // TODO(dynamic-client): Also load Smithy IDL. Pick the loader by file extension,
                // `.json` or `.smithy`, so `model_file(..)` stays the only setter. A fallback to
                // IDL after a JSON failure would report an IDL syntax error for a broken JSON
                // file.
                Model::from_json_file(&path)
                    .map_err(|source| BuildError::model_load_failed(path, source))?
            }
        };
        let behavior_version = config
            .behavior_version
            .ok_or_else(BuildError::missing_behavior_version)?;
        let service_id = select_service(&model, service)?.id().clone();
        Self::build_model(model, service_id, config, behavior_version)
    }

    // Builds a client from an in-memory model, and the client's child client.
    fn build_model(
        model: Model,
        service_id: ShapeId,
        mut config: config::Builder,
        behavior_version: BehaviorVersion,
    ) -> Result<DynamicClient, BuildError> {
        // Reads each plugin's config layer in plugin order, so the transforms apply in that
        // order.
        let mut transforms = Vec::new();
        for plugin in &config.runtime_plugins {
            if let Some(layer) = plugin.config() {
                transforms.extend(layer.load::<SharedModelTransformer>().cloned());
            }
        }
        let model = super::customization::transform(model, &service_id, &transforms)?;
        let service = select_service(&model, Some(service_id))?;
        // A lazy set validates the service's shapes now, and builds each schema on first use.
        let schemas = RuntimeSchemaSet::builder(&model)
            .for_service(service.id())
            .materialization(Materialization::Lazy)
            .build()
            .map_err(BuildError::schema_build_failed)?;
        let puts = std::mem::take(&mut config.puts);
        // `build()` looks up the endpoint URL once, for the client and its child. The client and
        // its child share one default identity cache, so the two resolve each identity once.
        config.endpoint_url = config
            .endpoint_url
            .take()
            .and_then(|url| url.resolve(modeled_sdk_id(&service)))
            .map(config::EndpointUrl::Set);
        #[cfg(feature = "aws")]
        let identity_cache = aws_runtime::static_stability::StaticStabilityCache::builder().build();
        #[cfg(not(feature = "aws"))]
        let identity_cache = IdentityCache::lazy().build();
        // The child's config keeps only the interceptors of customizations. It drops the
        // interceptors from `Config::interceptor` and from each runtime plugin that claims no
        // customization.
        let mut child_config = config.clone();
        child_config.interceptors.clear();
        super::child::keep_customization_interceptors(&mut child_config.runtime_plugins);
        let (mut runtime_plugins, endpoints) = client_plugins(
            config,
            behavior_version,
            &model,
            &service,
            &puts,
            identity_cache.clone(),
        )?;
        let endpoints = validate(&mut runtime_plugins, &service, endpoints)?;
        let (mut child_plugins, _) = client_plugins(
            child_config,
            behavior_version,
            &model,
            &service,
            &puts,
            identity_cache,
        )?;
        if let Some(resolver) = endpoints.resolver_plugin {
            child_plugins = child_plugins.with_client_plugin(resolver);
        }
        let state = Arc::new(ServiceState::new(schemas, &service, endpoints.parameters));
        let child = DynamicClient {
            state: state.clone(),
            runtime_plugins: child_plugins,
        };
        let mut child_layer = Layer::new("DynamicChildClient");
        child_layer.store_put(ChildClient(child));
        runtime_plugins = runtime_plugins
            .with_client_plugin(StaticRuntimePlugin::new().with_config(child_layer.freeze()));
        let client = DynamicClient {
            state,
            runtime_plugins,
        };
        // Runs after the last step that can fail, so a failed build logs no warning.
        warn_unused_keys(
            &service,
            client.state.endpoint_parameters.as_deref(),
            &puts,
            &client.state.unused_keys,
        );
        Ok(client)
    }
}

// Returns the client's runtime plugins, in the order generated clients apply them: the default
// plugins, a plugin for the service's model, a plugin for the client's config, the `put` values,
// then the config's own runtime plugins. Also returns the service's endpoint rules.
fn client_plugins(
    mut config: config::Builder,
    behavior_version: BehaviorVersion,
    model: &Model,
    service: &ServiceView<'_>,
    puts: &[Put],
    default_identity_cache: SharedIdentityCache,
) -> Result<(RuntimePlugins, Option<ServiceEndpoints>), BuildError> {
    let protocol = protocol::resolve(config.protocol.take(), model, service)?;
    // Without a resolver in the config, each call tries its operation's auth schemes from the
    // model.
    config
        .auth_scheme_resolver
        .get_or_insert_with(|| DefaultAuthSchemeResolver.into_shared());
    let endpoint_url = config.endpoint_url.take();
    // An AWS service gets the defaults of an AWS SDK client, such as standard retries.
    let is_aws_sdk = cfg!(feature = "aws") && modeled_sdk_id(service).is_some();
    // The retry partition is the `sdkId` in lower case with no spaces, as in generated clients.
    // An AWS service adds the client's region. Clients with the same partition share one token
    // bucket.
    let retry_partition = sdk_id(service).to_lowercase().replace(' ', "");
    #[cfg(feature = "aws")]
    let retry_partition = match &config.region {
        Some(region) if is_aws_sdk => format!("{retry_partition}-{region}"),
        _ => retry_partition,
    };
    let ConfigParts {
        layer: mut config_layer,
        components: mut config_components,
        runtime_plugins: config_plugins,
    } = config.into_parts("DynamicClientConfig");
    // The service plugin holds what a generated service runtime plugin holds. It has the
    // `Defaults` order, so the config plugin runs after it. So the config's interceptors run
    // after the service's interceptors, and a user's auth scheme replaces a modeled one with the
    // same ID.
    let mut layer = Layer::new("DynamicService");
    let mut components = RuntimeComponentsBuilder::new("DynamicService");
    components.push_config_validator(SharedConfigValidator::base_client_config_fn(
        validate_http_client,
    ));
    components.push_interceptor(SharedInterceptor::permanent(
        ConnectionPoisoningInterceptor::new(),
    ));
    components.push_retry_classifier(HttpStatusCodeClassifier::default());
    // The config plugin runs later, so a cache set with `identity_cache(..)` still wins over the
    // default cache.
    components.set_identity_cache(Some(default_identity_cache));
    layer.store_put(protocol);
    // Each attempt resolves the auth scheme, then the identity, then the endpoint, as in
    // generated clients. So the endpoint resolver gets the identity's account ID.
    layer.store_put(AuthSchemeAndEndpointOrchestrationV2);
    store_service_facts(&mut layer, service);
    crate::auth::http::store_service_auth(service, &mut components);
    #[cfg(feature = "aws")]
    crate::auth::aws::store_service_auth(service, &mut layer, &mut components);
    #[cfg(feature = "aws")]
    if let Some(sdk_id) = modeled_sdk_id(service) {
        aws_sdk_interceptors(sdk_id, &mut layer, &mut components);
    }
    let endpoints = ServiceEndpoints::configure(service)?;
    // `endpoint_url` is a config setting, so it goes in the config's parts. There,
    // `apply_endpoint_url` sees a resolver from `endpoint_resolver(..)`.
    if let Some(url) = endpoint_url.and_then(|url| url.resolve(modeled_sdk_id(service))) {
        let parameters = endpoints.as_ref().map(|endpoints| &*endpoints.parameters);
        apply_endpoint_url(url, parameters, &mut config_layer, &mut config_components)
            .map_err(BuildError::invalid_endpoint_url)?;
    }
    let mut plugins = RuntimePlugins::new()
        .with_client_plugins(default_plugins(
            DefaultPluginParams::new()
                .with_retry_partition_name(retry_partition)
                .with_behavior_version(behavior_version)
                .with_is_aws_sdk(is_aws_sdk),
        ))
        .with_client_plugin(
            StaticRuntimePlugin::new()
                .with_order(Order::Defaults)
                .with_config(layer.freeze())
                .with_runtime_components(components),
        )
        .with_client_plugin(
            StaticRuntimePlugin::new()
                .with_config(config_layer.freeze())
                .with_runtime_components(config_components),
        );
    if let Some(puts) = puts_plugin(puts) {
        plugins = plugins.with_client_plugin(puts);
    }
    Ok((plugins.with_client_plugins(config_plugins), endpoints))
}

// Adds the interceptors of an AWS SDK client, in the order generated clients add them. Also stores
// the API metadata of the user agent, made of the `sdkId` in lower case with no spaces and this
// crate's version.
#[cfg(feature = "aws")]
fn aws_sdk_interceptors(
    sdk_id: &str,
    layer: &mut Layer,
    components: &mut RuntimeComponentsBuilder,
) {
    use aws_runtime::{
        invocation_id::InvocationIdInterceptor, recursion_detection::RecursionDetectionInterceptor,
        request_info::RequestInfoInterceptor, service_clock_skew::ServiceClockSkewInterceptor,
        user_agent::ApiMetadata, user_agent::UserAgentInterceptor,
    };
    let service_id = static_service_id(sdk_id.to_lowercase().replace(' ', ""));
    layer.store_put(ApiMetadata::new(service_id, env!("CARGO_PKG_VERSION")));
    components.push_interceptor(ServiceClockSkewInterceptor::new());
    components.push_interceptor(RequestInfoInterceptor::new());
    components.push_interceptor(UserAgentInterceptor::new());
    components.push_interceptor(InvocationIdInterceptor::new());
    components.push_interceptor(SharedInterceptor::permanent(
        RecursionDetectionInterceptor::new(),
    ));
}

// Returns `service_id` as a `&'static str`, for `ApiMetadata::new`. The function leaks each
// distinct ID once, and every later client with the same ID reuses the leaked string.
//
// TODO(dynamic-client): Pass the owned ID once `aws-runtime` has a constructor that takes one:
//
//     layer.store_put(ApiMetadata::with_service_id(service_id, env!("CARGO_PKG_VERSION")));
#[cfg(feature = "aws")]
fn static_service_id(service_id: String) -> &'static str {
    static IDS: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    let mut ids = IDS.lock().unwrap_or_else(PoisonError::into_inner);
    let ids = ids.get_or_insert_with(HashSet::new);
    match ids.get(service_id.as_str()) {
        Some(id) => id,
        None => {
            let id: &'static str = service_id.leak();
            ids.insert(id);
            id
        }
    }
}

// Holds what `validate` returns about the service's endpoints.
struct ValidatedEndpoints {
    // Holds the parameters of the endpoint rules, or `None` when the service has no rules.
    parameters: Option<Arc<[RuleParameter]>>,
    // Holds the plugin with the default endpoint resolver, when the service's rules make one.
    resolver_plugin: Option<SharedRuntimePlugin>,
}

// Applies the runtime plugins, then runs the checks generated clients run when they are created.
// Then checks the customization claims, and runs the endpoint checks. Adds the default endpoint
// resolver to `runtime_plugins` when the service's rules make one, and returns the resolver's
// plugin with the rule parameters.
fn validate(
    runtime_plugins: &mut RuntimePlugins,
    service_view: &ServiceView<'_>,
    endpoints: Option<ServiceEndpoints>,
) -> Result<ValidatedEndpoints, BuildError> {
    let service = service_view.id();
    let mut cfg = ConfigBag::base();
    let mut components = runtime_plugins
        .apply_client_configuration(&mut cfg)
        .map_err(BuildError::invalid_config)?;
    components
        .validate_base_client_config(&cfg)
        .map_err(BuildError::invalid_config)?;
    super::customization::check_claims(
        service_view.id(),
        &cfg,
        super::customization::REQUIRED_CUSTOMIZATIONS,
    )?;
    let Some(mut endpoints) = endpoints else {
        return Ok(ValidatedEndpoints {
            parameters: None,
            resolver_plugin: None,
        });
    };
    let resolver = endpoints.install_resolver(service, &mut components)?;
    endpoints.validate(service, &components, &cfg)?;
    let resolver_plugin = resolver.map(|resolver| {
        let resolver = RuntimeComponentsBuilder::new("DynamicEndpointResolver")
            .with_endpoint_resolver(Some(resolver));
        SharedRuntimePlugin::new(StaticRuntimePlugin::new().with_runtime_components(resolver))
    });
    if let Some(plugin) = &resolver_plugin {
        *runtime_plugins = std::mem::take(runtime_plugins).with_client_plugin(plugin.clone());
    }
    Ok(ValidatedEndpoints {
        parameters: Some(endpoints.parameters),
        resolver_plugin,
    })
}

// Logs one warning for each key set by `put` that the service never uses. Whether the service
// uses a key is found once and kept in `unused`, so a later call with the same key does not walk
// the service again.
pub(crate) fn warn_unused_keys(
    service: &ServiceView<'_>,
    endpoint_parameters: Option<&[RuleParameter]>,
    keys: &[Put],
    unused: &Mutex<HashMap<TypeId, bool>>,
) {
    let mut unused = unused.lock().unwrap_or_else(PoisonError::into_inner);
    let new: Vec<Put> = keys
        .iter()
        .filter(|key| !unused.contains_key(&key.type_id))
        .cloned()
        .collect();
    if !new.is_empty() {
        let names = unused_keys(service, endpoint_parameters, &new);
        for key in new {
            unused.insert(key.type_id, names.contains(&key.name));
        }
    }
    let mut seen = HashSet::new();
    for key in keys
        .iter()
        .filter(|key| seen.insert(key.type_id) && unused[&key.type_id])
    {
        tracing::warn!(
            key = key.name,
            service = %service.id(),
            "the service does not use this config key, so its value has no effect"
        );
    }
}

// Returns the type names of the keys set by `put` that the service never uses, each once. A key
// is used when any of its `APPLIES` conditions holds, or when it has none.
fn unused_keys(
    service: &ServiceView<'_>,
    endpoint_parameters: Option<&[RuleParameter]>,
    keys: &[Put],
) -> Vec<&'static str> {
    if keys.is_empty() {
        return Vec::new();
    }
    let conditions = || keys.iter().flat_map(|key| key.applies);
    // The wanted traits not found yet on a shape the service reaches. The walk stops once every
    // wanted trait is found.
    let mut missing_traits: HashSet<&ShapeId> = conditions()
        .filter_map(|applies| match applies {
            Applies::Trait(id) => Some(id),
            _ => None,
        })
        .collect();
    if !missing_traits.is_empty() {
        // TODO(aws-smithy-lang): Use the shape set that `RuntimeSchemaSet` already walked for the
        // service, once it exposes one. Then this second walk goes away.
        for shape in Walker::new().walk(*service) {
            missing_traits.retain(|id| !shape.has_trait(id));
            if missing_traits.is_empty() {
                break;
            }
        }
    }
    let wanted_built_ins: HashSet<&str> = conditions()
        .filter_map(|applies| match applies {
            Applies::EndpointBuiltIn(built_in) => Some(built_in.as_str()),
            _ => None,
        })
        .collect();
    let missing_built_ins = missing_built_ins(endpoint_parameters, wanted_built_ins);
    let mut seen = HashSet::new();
    keys.iter()
        .filter(|key| seen.insert(key.type_id))
        .filter(|key| {
            !key.applies.is_empty()
                && !key.applies.iter().any(|applies| match applies {
                    Applies::Trait(id) => !missing_traits.contains(id),
                    Applies::EndpointBuiltIn(built_in) => {
                        !missing_built_ins.contains(built_in.as_str())
                    }
                    // A condition added later is treated as holding, so it never warns.
                    _ => true,
                })
        })
        .map(|key| key.name)
        .collect()
}

// Returns the names in `wanted` that no parameter of the service's endpoint rules declares as its
// `builtIn`. A service with no rules declares none.
fn missing_built_ins<'k>(
    endpoint_parameters: Option<&[RuleParameter]>,
    mut wanted: HashSet<&'k str>,
) -> HashSet<&'k str> {
    for built_in in endpoint_parameters
        .into_iter()
        .flatten()
        .filter_map(|parameter| parameter.built_in.as_deref())
    {
        wanted.remove(built_in);
    }
    wanted
}

// Fails when no HTTP client is set after every plugin is applied. A generated client finds a
// missing HTTP client only when it sends a request.
fn validate_http_client(
    components: &RuntimeComponentsBuilder,
    _cfg: &ConfigBag,
) -> Result<(), BoxError> {
    match components.http_client() {
        Some(_) => Ok(()),
        None => Err(MissingHttpClient.into()),
    }
}

// Stores the service facts that protocols read from the config, as generated clients store them.
// A generated client stores an empty version when the model has none.
fn store_service_facts(layer: &mut Layer, service: &ServiceView<'_>) {
    let id = service.id();
    layer.store_put(ServiceShapeName::new(id.name().to_owned()));
    layer.store_put(ServiceShapeNamespace::new(id.namespace().to_owned()));
    layer.store_put(ServiceVersion::new(
        service.version().unwrap_or_default().to_owned(),
    ));
    let xml_namespace = service
        .get_trait(&XML_NAMESPACE)
        .and_then(|value| value.as_object());
    if let Some(xml_namespace) = xml_namespace {
        let uri = xml_namespace.get("uri").and_then(|value| value.as_str());
        let prefix = xml_namespace.get("prefix").and_then(|value| value.as_str());
        layer.store_put(ServiceXmlNamespace::new(
            uri.unwrap_or_default().to_owned(),
            prefix.map(|prefix| prefix.to_owned().into()),
        ));
    }
}

const XML_NAMESPACE: ShapeId = ShapeId::from_static("smithy.api#xmlNamespace");

// Picks the service specified by the builder, or the model's only service. A specified service
// is looked up by ID, so only the default case walks the model's shapes.
fn select_service(
    model: &Model,
    requested: Option<ShapeId>,
) -> Result<ServiceView<'_>, BuildError> {
    if let Some(id) = requested {
        return model
            .get_shape(&id)
            .and_then(|shape| shape.as_shape())
            .and_then(|shape| shape.as_service())
            .ok_or_else(|| BuildError::unknown_service(id, service_ids(model)));
    }
    let mut services = model.services();
    match (services.next(), services.next()) {
        (Some(only), None) => Ok(only),
        (None, _) => Err(BuildError::no_service()),
        (Some(_), Some(_)) => Err(BuildError::ambiguous_service(service_ids(model))),
    }
}

// The IDs of the model's services, sorted, for the service selection errors.
fn service_ids(model: &Model) -> Vec<ShapeId> {
    let mut services: Vec<ShapeId> = model.services().map(|s| s.id().clone()).collect();
    services.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    services
}

#[cfg(test)]
mod tests {
    use crate::config::{
        Applies, BehaviorVersion, Config, ConfigKey, EndpointBuiltIn, RetryConfig, RetryPartition,
        StalledStreamProtectionConfig, TimeoutConfig,
    };
    use crate::error::BuildErrorKind;
    #[cfg(not(feature = "default-https-client"))]
    use crate::error::MissingHttpClient;
    use crate::BuildError;
    use crate::DynamicClient;
    use aws_smithy_async::test_util::instant_time_and_sleep;
    use aws_smithy_http_client::test_util::NeverClient;
    use aws_smithy_lang::runtime_schema::Materialization;
    use aws_smithy_lang::{Model, ShapeId};
    use aws_smithy_runtime_api::box_error::BoxError;
    use aws_smithy_runtime_api::client::identity::{
        IdentityFuture, ResolveCachedIdentity, SharedIdentityResolver,
    };
    use aws_smithy_runtime_api::client::interceptors::context::InterceptorContext;
    use aws_smithy_runtime_api::client::interceptors::Intercept;
    use aws_smithy_runtime_api::client::retries::classifiers::{ClassifyRetry, RetryAction};
    use aws_smithy_runtime_api::client::runtime_components::{
        RuntimeComponents, RuntimeComponentsBuilder,
    };
    use aws_smithy_runtime_api::client::runtime_plugin::{RuntimePlugin, StaticRuntimePlugin};
    use aws_smithy_schema::protocol::{
        ServiceShapeName, ServiceShapeNamespace, ServiceVersion, ServiceXmlNamespace,
    };
    use aws_smithy_types::config_bag::{
        ConfigBag, FrozenLayer, Layer, Storable, StoreAppend, StoreReplace,
    };
    use std::collections::HashSet;
    use std::fmt;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn model(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/models")
            .join(name)
    }

    fn id(id: &str) -> ShapeId {
        ShapeId::new(id).unwrap()
    }

    // A builder with a behavior version, a test HTTP client, and a test sleep. Every client needs
    // a behavior version, and the other two keep the tests independent of the default features.
    fn builder() -> super::DynamicClientBuilder {
        let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
        DynamicClient::builder().config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(NeverClient::new())
                .sleep_impl(sleep),
        )
    }

    // A builder for DynamoDB, with an endpoint resolver of its own. Without the `aws` feature,
    // the client can't evaluate DynamoDB's endpoint rules, and `build()` fails without one.
    fn dynamodb() -> super::DynamicClientBuilder {
        use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
        let endpoint = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://example.com"),
            )),
        );
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../aws/sdk/aws-models/dynamodb.json");
        builder()
            .model_file(path)
            .config(Config::builder().runtime_plugin(endpoint))
    }

    fn build_error(file: &str, service: Option<&str>) -> BuildError {
        let mut builder = builder().model_file(model(file));
        if let Some(service) = service {
            builder = builder.service(id(service));
        }
        builder.build().unwrap_err()
    }

    #[test]
    fn fails_without_a_model() {
        let err = DynamicClient::builder().build().unwrap_err();
        assert!(matches!(err.kind(), BuildErrorKind::MissingModel));
    }

    #[test]
    fn fails_on_a_missing_file() {
        let path = model("missing.json");
        let err = build_error("missing.json", None);
        assert!(
            matches!(err.kind(), BuildErrorKind::ModelLoadFailed { path: p, .. } if *p == path)
        );
    }

    #[test]
    fn selects_the_only_service() {
        let client = builder().model_file(model("weather.json")).build().unwrap();
        assert_eq!("example.weather#Weather", client.service().as_str());
    }

    #[test]
    fn selects_the_specified_service() {
        let client = builder()
            .model_file(model("two-services.json"))
            .service(id("example.cafe#Cafe"))
            .build()
            .unwrap();
        assert_eq!("example.cafe#Cafe", client.service().as_str());
    }

    #[test]
    fn fails_on_a_model_with_no_service() {
        let err = build_error("no-service.json", None);
        assert!(matches!(err.kind(), BuildErrorKind::NoService));
    }

    #[test]
    fn fails_on_several_services_without_a_service_id() {
        let err = build_error("two-services.json", None);
        let expected = vec![id("example.cafe#Cafe"), id("example.weather#Weather")];
        assert!(
            matches!(err.kind(), BuildErrorKind::AmbiguousService { services } if *services == expected)
        );
    }

    #[test]
    fn fails_on_an_unknown_service_id() {
        let err = build_error("two-services.json", Some("example.cafe#Bakery"));
        let expected = vec![id("example.cafe#Cafe"), id("example.weather#Weather")];
        assert!(matches!(
            err.kind(),
            BuildErrorKind::UnknownService { id: unknown, services }
                if *unknown == id("example.cafe#Bakery") && *services == expected
        ));
    }

    #[test]
    fn builds_schemas_lazily_for_dynamodb() {
        let client = dynamodb().build().unwrap();
        assert_eq!(
            Materialization::Lazy,
            client.state.schemas.materialization()
        );
        assert_eq!(
            "com.amazonaws.dynamodb#DynamoDB_20120810",
            client.service().as_str()
        );
        assert!(client
            .state
            .schemas
            .operation_ids()
            .any(|op| op.as_str() == "com.amazonaws.dynamodb#ListTables"));
    }

    #[test]
    fn fails_on_invalid_service_shapes() {
        let err = build_error("bad-schema.json", None);
        assert!(matches!(
            err.kind(),
            BuildErrorKind::SchemaBuildFailed { .. }
        ));
    }

    #[test]
    fn fails_on_a_service_id_of_another_shape() {
        let err = build_error("no-service.json", Some("example.weather#Forecast"));
        assert!(matches!(
            err.kind(),
            BuildErrorKind::UnknownService { id: unknown, services }
                if *unknown == id("example.weather#Forecast") && services.is_empty()
        ));
    }

    fn protocols(service: &str) -> super::DynamicClientBuilder {
        builder()
            .model_file(model("protocols.json"))
            .service(id(service))
    }

    #[test]
    fn detects_the_protocol_from_the_service_trait() {
        let client = dynamodb().build().unwrap();
        assert_eq!("aws.protocols#awsJson1_0", client.protocol_id());
    }

    #[test]
    fn picks_the_first_protocol_in_priority_order() {
        // The model lists `restJson1` first, and `rpcv2Cbor` has the higher priority.
        let client = protocols("example.protocols#RestJsonAndCbor")
            .build()
            .unwrap();
        assert_eq!("smithy.protocols#rpcv2Cbor", client.protocol_id());
    }

    #[test]
    fn uses_the_explicit_protocol() {
        let client =
            protocols("example.protocols#RestJsonAndCbor")
                .config(Config::builder().protocol(
                    aws_smithy_json::protocol::aws_rest_json_1::AwsRestJsonProtocol::new(),
                ))
                .build()
                .unwrap();
        assert_eq!("aws.protocols#restJson1", client.protocol_id());
    }

    #[test]
    fn fails_when_no_built_in_protocol_matches_a_known_protocol_trait() {
        let err = protocols("example.protocols#Ec2Query").build().unwrap_err();
        assert!(matches!(
            err.kind(),
            BuildErrorKind::ProtocolNotFound { traits, .. }
                if *traits == vec![id("aws.protocols#ec2Query")]
        ));
    }

    #[test]
    fn fails_when_no_built_in_protocol_matches_a_defined_protocol_trait() {
        let err = protocols("example.protocols#WireOnly").build().unwrap_err();
        assert!(matches!(
            err.kind(),
            BuildErrorKind::ProtocolNotFound { traits, .. }
                if *traits == vec![id("example.protocols#wire")]
        ));
    }

    #[test]
    fn fails_on_a_service_with_no_protocol_trait() {
        let err = protocols("example.protocols#NoProtocol")
            .build()
            .unwrap_err();
        assert!(matches!(
            err.kind(),
            BuildErrorKind::ProtocolNotFound { service, traits }
                if *service == id("example.protocols#NoProtocol") && traits.is_empty()
        ));
    }

    #[test]
    fn fails_without_a_behavior_version() {
        let err = DynamicClient::builder()
            .model_file(model("weather.json"))
            .build()
            .unwrap_err();
        assert!(matches!(err.kind(), BuildErrorKind::MissingBehaviorVersion));
    }

    #[test]
    fn a_later_config_wins_for_the_fields_it_sets() {
        // The second config sets no behavior version, so the first one's stays.
        let client =
            builder()
                .model_file(model("weather.json"))
                .config(Config::builder().protocol(
                    aws_smithy_json::protocol::aws_rest_json_1::AwsRestJsonProtocol::new(),
                ))
                .build()
                .unwrap();
        assert_eq!("aws.protocols#restJson1", client.protocol_id());
    }

    #[test]
    fn fails_on_aws_query_without_a_service_version() {
        let err = protocols("example.protocols#QueryWithoutVersion")
            .build()
            .unwrap_err();
        assert!(matches!(
            err.kind(),
            BuildErrorKind::MissingServiceVersion { service }
                if *service == id("example.protocols#QueryWithoutVersion")
        ));
    }

    #[cfg(all(feature = "default-https-client", feature = "rt-tokio"))]
    #[test]
    fn uses_the_default_http_client_and_sleep_when_none_is_set() {
        let client = DynamicClient::builder()
            .model_file(model("weather.json"))
            .config(Config::builder().behavior_version(BehaviorVersion::latest()))
            .build()
            .unwrap();
        let (_, components) = client.client_config();
        assert!(components.http_client().is_some());
        assert!(components.sleep_impl().is_some());
    }

    #[cfg(not(feature = "default-https-client"))]
    #[test]
    fn fails_without_an_http_client_and_without_the_default() {
        let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
        let err = DynamicClient::builder()
            .model_file(model("weather.json"))
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .sleep_impl(sleep),
            )
            .build()
            .unwrap_err();
        assert!(matches!(err.kind(), BuildErrorKind::InvalidConfig { .. }));
        let source = std::error::Error::source(&err).expect("the validator error is the source");
        assert!(source.downcast_ref::<MissingHttpClient>().is_some());
    }

    #[test]
    fn stores_the_service_facts_in_the_config() {
        let client = protocols("example.protocols#Facts").build().unwrap();
        let (cfg, _) = client.client_config();
        assert_eq!("Facts", cfg.load::<ServiceShapeName>().unwrap().as_str());
        assert_eq!(
            "example.protocols",
            cfg.load::<ServiceShapeNamespace>().unwrap().as_str()
        );
        assert_eq!("2024-01-01", cfg.load::<ServiceVersion>().unwrap().as_str());
        let xml_namespace = cfg.load::<ServiceXmlNamespace>().unwrap();
        assert_eq!("https://example.com/facts", xml_namespace.uri());
        assert_eq!(Some("f"), xml_namespace.prefix());
    }

    #[test]
    fn stores_an_empty_version_and_no_xml_namespace_when_the_model_has_none() {
        let client = protocols("example.protocols#FactsWithoutVersion")
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        assert_eq!("", cfg.load::<ServiceVersion>().unwrap().as_str());
        assert!(cfg.load::<ServiceXmlNamespace>().is_none());
    }

    #[test]
    fn uses_the_time_source_from_the_config() {
        let (time_source, _) = instant_time_and_sleep(UNIX_EPOCH + Duration::from_secs(42));
        let client = builder()
            .model_file(model("weather.json"))
            .config(Config::builder().time_source(time_source))
            .build()
            .unwrap();
        let (_, components) = client.client_config();
        let now = components.time_source().unwrap().now();
        assert_eq!(UNIX_EPOCH + Duration::from_secs(42), now);
    }

    #[derive(Debug)]
    struct NamedInterceptor(&'static str);

    impl Intercept for NamedInterceptor {
        fn name(&self) -> &'static str {
            self.0
        }
    }

    #[derive(Debug)]
    struct TestClassifier;

    impl ClassifyRetry for TestClassifier {
        fn classify_retry(&self, _ctx: &InterceptorContext) -> RetryAction {
            RetryAction::NoActionIndicated
        }

        fn name(&self) -> &'static str {
            "TestClassifier"
        }
    }

    // A runtime plugin that sets a retry config with `max_attempts` attempts.
    #[derive(Debug)]
    struct RetryPlugin(u32);

    impl RuntimePlugin for RetryPlugin {
        fn config(&self) -> Option<FrozenLayer> {
            let mut layer = Layer::new("RetryPlugin");
            layer.store_put(RetryConfig::standard().with_max_attempts(self.0));
            Some(layer.freeze())
        }
    }

    #[test]
    fn stores_the_retry_timeout_and_partition_settings() {
        let timeout_config = TimeoutConfig::builder()
            .operation_timeout(Duration::from_secs(5))
            .build();
        let client = builder()
            .model_file(model("weather.json"))
            .config(
                Config::builder()
                    .retry_config(RetryConfig::standard().with_max_attempts(7))
                    .timeout_config(timeout_config.clone())
                    .retry_partition(RetryPartition::new("weather-partition")),
            )
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        assert_eq!(7, cfg.load::<RetryConfig>().unwrap().max_attempts());
        assert_eq!(&timeout_config, cfg.load::<TimeoutConfig>().unwrap());
        assert_eq!(
            &RetryPartition::new("weather-partition"),
            cfg.load::<RetryPartition>().unwrap()
        );
    }

    #[test]
    fn a_later_timeout_config_keeps_the_earlier_timeouts_it_leaves_unset() {
        let earlier = TimeoutConfig::builder()
            .connect_timeout(Duration::from_secs(10))
            .build();
        let later = TimeoutConfig::builder()
            .operation_timeout(Duration::from_secs(30))
            .build();
        let client = builder()
            .model_file(model("weather.json"))
            .config(Config::builder().timeout_config(earlier))
            .config(Config::builder().timeout_config(later))
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        let timeout_config = cfg.load::<TimeoutConfig>().unwrap();
        assert_eq!(
            Some(Duration::from_secs(10)),
            timeout_config.connect_timeout()
        );
        assert_eq!(
            Some(Duration::from_secs(30)),
            timeout_config.operation_timeout()
        );
    }

    #[test]
    fn names_the_retry_partition_after_the_service_by_default() {
        let client = builder().model_file(model("weather.json")).build().unwrap();
        let (cfg, _) = client.client_config();
        assert_eq!(
            &RetryPartition::new("weather"),
            cfg.load::<RetryPartition>().unwrap()
        );
    }

    #[cfg(feature = "aws")]
    #[test]
    fn names_the_retry_partition_after_the_sdk_id_and_the_region() {
        use crate::config::Region;
        let build = |config: crate::config::Builder| {
            builder()
                .model_file(model("endpoints.json"))
                .service(ShapeId::new("smithy.example#CustomEndpoint").unwrap())
                .config(config)
                .build()
                .unwrap()
        };
        let partition = |client: DynamicClient| {
            let (cfg, _) = client.client_config();
            cfg.load::<RetryPartition>().unwrap().clone()
        };
        assert_eq!(
            RetryPartition::new("customendpoint"),
            partition(build(Config::builder()))
        );
        assert_eq!(
            RetryPartition::new("customendpoint-us-west-2"),
            partition(build(Config::builder().region(Region::new("us-west-2"))))
        );
    }

    #[cfg(feature = "aws")]
    #[test]
    fn a_service_that_is_not_an_aws_service_has_no_region_in_its_retry_partition() {
        use crate::config::Region;
        let client = builder()
            .model_file(model("endpoints.json"))
            .service(ShapeId::new("smithy.example#Gauges").unwrap())
            .config(Config::builder().region(Region::new("us-west-2")))
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        assert_eq!(
            &RetryPartition::new("gauges"),
            cfg.load::<RetryPartition>().unwrap()
        );
    }

    #[test]
    fn adds_retry_classifiers_and_interceptors() {
        let client = builder()
            .model_file(model("weather.json"))
            .config(
                Config::builder()
                    .retry_classifier(TestClassifier)
                    .interceptor(NamedInterceptor("first")),
            )
            .build()
            .unwrap();
        let (_, components) = client.client_config();
        assert!(components
            .retry_classifiers()
            .any(|classifier| classifier.name() == "TestClassifier"));
        assert!(components
            .interceptors()
            .any(|interceptor| interceptor.name() == "first"));
    }

    #[test]
    fn a_later_config_appends_interceptors() {
        let client = builder()
            .model_file(model("weather.json"))
            .config(Config::builder().interceptor(NamedInterceptor("first")))
            .config(Config::builder().interceptor(NamedInterceptor("second")))
            .build()
            .unwrap();
        let (_, components) = client.client_config();
        let names: Vec<&str> = components
            .interceptors()
            .map(|interceptor| interceptor.name())
            .filter(|name| ["first", "second"].contains(name))
            .collect();
        assert_eq!(vec!["first", "second"], names);
    }

    #[test]
    fn a_runtime_plugin_overrides_the_config() {
        let client = builder()
            .model_file(model("weather.json"))
            .config(
                Config::builder()
                    .retry_config(RetryConfig::standard().with_max_attempts(7))
                    .runtime_plugin(RetryPlugin(2)),
            )
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        assert_eq!(2, cfg.load::<RetryConfig>().unwrap().max_attempts());
    }

    #[derive(Debug)]
    struct CacheRejected;

    impl fmt::Display for CacheRejected {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("the test cache rejected the config")
        }
    }

    impl std::error::Error for CacheRejected {}

    // An identity cache that fails config validation, so a failed build shows the cache is set.
    #[derive(Debug)]
    struct RejectingCache;

    impl ResolveCachedIdentity for RejectingCache {
        fn resolve_cached_identity<'a>(
            &'a self,
            _resolver: SharedIdentityResolver,
            _runtime_components: &'a RuntimeComponents,
            _config_bag: &'a ConfigBag,
        ) -> IdentityFuture<'a> {
            IdentityFuture::ready(Err("unused".into()))
        }

        fn validate_base_client_config(
            &self,
            _runtime_components: &RuntimeComponentsBuilder,
            _cfg: &ConfigBag,
        ) -> Result<(), BoxError> {
            Err(CacheRejected.into())
        }
    }

    #[test]
    fn uses_the_identity_cache_from_the_config() {
        let err = builder()
            .model_file(model("weather.json"))
            .config(Config::builder().identity_cache(RejectingCache))
            .build()
            .unwrap_err();
        assert!(matches!(err.kind(), BuildErrorKind::InvalidConfig { .. }));
        let source = std::error::Error::source(&err).expect("the cache error is the source");
        assert!(source.downcast_ref::<CacheRejected>().is_some());
    }

    #[test]
    fn stores_the_stalled_stream_protection_config() {
        let client = builder()
            .model_file(model("weather.json"))
            .config(
                Config::builder()
                    .stalled_stream_protection(StalledStreamProtectionConfig::disabled()),
            )
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        let config = cfg.load::<StalledStreamProtectionConfig>().unwrap();
        assert!(!config.is_enabled());
    }

    // Test keys, defined here as a plugin crate would define its own.
    #[derive(Clone, Debug, PartialEq)]
    struct ReplaceKey(u32);

    impl Storable for ReplaceKey {
        type Storer = StoreReplace<Self>;
    }

    impl ConfigKey for ReplaceKey {
        const APPLIES: &'static [Applies] = &[];
    }

    #[derive(Clone, Debug, PartialEq)]
    struct AppendKey(u32);

    impl Storable for AppendKey {
        type Storer = StoreAppend<Self>;
    }

    impl ConfigKey for AppendKey {
        const APPLIES: &'static [Applies] = &[Applies::EndpointBuiltIn(EndpointBuiltIn::USE_FIPS)];
    }

    #[test]
    fn a_later_put_of_a_replace_key_wins() {
        let client = builder()
            .model_file(model("weather.json"))
            .config(Config::builder().put(ReplaceKey(1)).put(ReplaceKey(2)))
            .config(Config::builder().put(ReplaceKey(3)))
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        assert_eq!(Some(&ReplaceKey(3)), cfg.load::<ReplaceKey>());
    }

    #[test]
    fn every_put_of_an_append_key_is_kept() {
        let client = builder()
            .model_file(model("weather.json"))
            .config(Config::builder().put(AppendKey(1)).put(AppendKey(2)))
            .config(Config::builder().put(AppendKey(3)))
            .build()
            .unwrap();
        let (cfg, _) = client.client_config();
        let values: Vec<&AppendKey> = cfg.load::<AppendKey>().collect();
        assert_eq!(vec![&AppendKey(3), &AppendKey(2), &AppendKey(1)], values);
    }

    #[derive(Clone, Debug)]
    struct CborKey;

    impl Storable for CborKey {
        type Storer = StoreReplace<Self>;
    }

    impl ConfigKey for CborKey {
        const APPLIES: &'static [Applies] = &[Applies::Trait(ShapeId::from_static(
            "smithy.protocols#rpcv2Cbor",
        ))];
    }

    #[derive(Clone, Debug)]
    struct WidgetKey;

    impl Storable for WidgetKey {
        type Storer = StoreReplace<Self>;
    }

    impl ConfigKey for WidgetKey {
        const APPLIES: &'static [Applies] = &[Applies::Trait(ShapeId::from_static(
            "example.widgets#widget",
        ))];
    }

    // Returns the keys of `config` that the only service in the model `name` never uses.
    fn unused(name: &str, config: Config) -> Vec<&'static str> {
        let model = Model::from_json_file(model(name)).unwrap();
        let service = model.services().next().unwrap();
        let keys = crate::config::Builder::from(config).puts;
        let rules = crate::endpoint::ServiceEndpoints::configure(&service).unwrap();
        let parameters = rules.map(|rules| rules.parameters);
        super::unused_keys(&service, parameters.as_deref(), &keys)
    }

    #[test]
    fn a_key_for_a_trait_the_service_has_is_used() {
        let config = Config::builder().put(CborKey).build();
        assert!(unused("weather.json", config).is_empty());
    }

    #[test]
    fn a_key_for_a_trait_the_service_lacks_is_unused() {
        let config = Config::builder().put(WidgetKey).build();
        assert_eq!(
            vec![std::any::type_name::<WidgetKey>()],
            unused("weather.json", config)
        );
    }

    #[test]
    fn an_idempotency_token_provider_is_used_only_with_an_idempotency_token_member() {
        use crate::config::IdempotencyTokenProvider;
        let config = || {
            Config::builder()
                .put(IdempotencyTokenProvider::fixed("abcd"))
                .build()
        };
        assert!(unused("sprockets.json", config()).is_empty());
        assert_eq!(
            vec![std::any::type_name::<IdempotencyTokenProvider>()],
            unused("weather.json", config())
        );
    }

    #[test]
    fn request_compression_keys_are_used_only_with_request_compression() {
        use crate::config::{DisableRequestCompression, RequestMinCompressionSizeBytes};
        let config = || {
            Config::builder()
                .put(DisableRequestCompression(true))
                .put(RequestMinCompressionSizeBytes::new(0).unwrap())
                .build()
        };
        assert!(unused("sprockets.json", config()).is_empty());
        assert_eq!(
            vec![
                std::any::type_name::<DisableRequestCompression>(),
                std::any::type_name::<RequestMinCompressionSizeBytes>(),
            ],
            unused("weather.json", config())
        );
    }

    #[test]
    fn a_key_set_twice_is_reported_once() {
        let config = Config::builder().put(WidgetKey).put(WidgetKey).build();
        assert_eq!(1, unused("weather.json", config).len());
    }

    #[test]
    fn only_the_key_for_the_missing_trait_is_reported() {
        let config = Config::builder().put(CborKey).put(WidgetKey).build();
        assert_eq!(
            vec![std::any::type_name::<WidgetKey>()],
            unused("weather.json", config)
        );
    }

    #[test]
    fn a_key_for_a_built_in_the_rules_declare_is_used() {
        let model = Model::from_json_file(model("endpoint-rules.json")).unwrap();
        let service = model.services().next().unwrap();
        let wanted = HashSet::from(["AWS::UseFIPS"]);
        let rules = crate::endpoint::ServiceEndpoints::configure(&service).unwrap();
        let parameters = rules.map(|rules| rules.parameters);
        let missing = super::missing_built_ins(parameters.as_deref(), wanted);
        assert!(missing.is_empty());
        let config = Config::builder().put(AppendKey(1)).build();
        assert!(unused("endpoint-rules.json", config).is_empty());
    }

    #[test]
    fn a_key_for_a_built_in_is_unused_without_endpoint_rules() {
        let config = Config::builder().put(AppendKey(1)).build();
        assert_eq!(
            vec![std::any::type_name::<AppendKey>()],
            unused("weather.json", config)
        );
    }

    #[test]
    fn a_key_with_no_conditions_is_always_used() {
        let config = Config::builder().put(ReplaceKey(1)).build();
        assert!(unused("weather.json", config).is_empty());
    }

    #[cfg(feature = "aws")]
    mod aws {
        use super::{builder, model};
        use crate::config::{Config, Region, RetryConfig, StalledStreamProtectionConfig};
        use aws_credential_types::Credentials;
        use aws_runtime::invocation_id::{
            InvocationId, InvocationIdGenerator, SharedInvocationIdGenerator,
        };
        use aws_runtime::service_clock_skew::DisableClockSkewCorrection;
        use aws_smithy_runtime_api::box_error::BoxError;
        use aws_types::SdkConfig;

        #[derive(Debug)]
        struct FixedInvocationId;

        impl InvocationIdGenerator for FixedInvocationId {
            fn generate(&self) -> Result<Option<InvocationId>, BoxError> {
                Ok(Some(InvocationId::new("fixed".into())))
            }
        }

        #[test]
        fn stores_the_aws_settings() {
            let client = builder()
                .model_file(model("weather.json"))
                .config(
                    Config::builder()
                        .region(Region::new("us-west-2"))
                        .credentials_provider(Credentials::for_tests())
                        .invocation_id_generator(FixedInvocationId),
                )
                .build()
                .unwrap();
            let (cfg, components) = client.client_config();
            assert_eq!(Some(&Region::new("us-west-2")), cfg.load::<Region>());
            assert!(cfg.load::<SharedInvocationIdGenerator>().is_some());
            assert!(components
                .identity_resolver(&aws_runtime::auth::sigv4::SCHEME_ID)
                .is_some());
        }

        #[test]
        fn stores_the_clock_skew_correction_setting() {
            let client = builder()
                .model_file(model("weather.json"))
                .config(Config::builder().disable_clock_skew_correction(true))
                .build()
                .unwrap();
            let (cfg, _) = client.client_config();
            assert!(cfg
                .load::<DisableClockSkewCorrection>()
                .unwrap()
                .is_disabled());
        }

        #[test]
        fn copies_the_settings_of_an_sdk_config() {
            let sdk_config = SdkConfig::builder()
                .region(Region::new("us-west-2"))
                .retry_config(RetryConfig::standard().with_max_attempts(7))
                .stalled_stream_protection(StalledStreamProtectionConfig::disabled())
                .disable_clock_skew_correction(true)
                .build();
            let client = builder()
                .model_file(model("weather.json"))
                .config(&sdk_config)
                .build()
                .unwrap();
            let (cfg, _) = client.client_config();
            assert_eq!(Some(&Region::new("us-west-2")), cfg.load::<Region>());
            assert_eq!(7, cfg.load::<RetryConfig>().unwrap().max_attempts());
            let stalled_stream_protection = cfg.load::<StalledStreamProtectionConfig>().unwrap();
            assert!(!stalled_stream_protection.is_enabled());
            assert!(cfg
                .load::<DisableClockSkewCorrection>()
                .unwrap()
                .is_disabled());
        }

        #[test]
        fn an_sdk_config_keeps_the_settings_it_leaves_unset() {
            let client = builder()
                .model_file(model("weather.json"))
                .config(Config::builder().region(Region::new("us-west-2")))
                .config(&SdkConfig::builder().build())
                .build()
                .unwrap();
            let (cfg, _) = client.client_config();
            assert_eq!(Some(&Region::new("us-west-2")), cfg.load::<Region>());
        }

        #[test]
        fn a_later_config_region_wins() {
            let client = builder()
                .model_file(model("weather.json"))
                .config(Config::builder().region(Region::new("us-west-2")))
                .config(Config::builder().region(Region::new("eu-west-1")))
                .build()
                .unwrap();
            let (cfg, _) = client.client_config();
            assert_eq!(Some(&Region::new("eu-west-1")), cfg.load::<Region>());
        }
    }
}
