/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Configuration for a dynamic client.

pub use aws_smithy_dynamic_client_api::config_key::{Applies, ConfigKey, EndpointBuiltIn};
pub use aws_smithy_dynamic_client_api::customization::ClaimedCustomization;
pub use aws_smithy_dynamic_client_api::endpoint::{
    EndpointParam, EndpointParamValue, EndpointParams, ParamValue,
};

pub use crate::auth::AuthSchemeParams;
pub use crate::compression::{DisableRequestCompression, RequestMinCompressionSizeBytes};
pub use crate::idempotency::IdempotencyTokenProvider;
pub use aws_smithy_runtime::client::identity::IdentityCache;
pub use aws_smithy_runtime::client::retries::RetryPartition;
pub use aws_smithy_runtime_api::client::auth::{AuthSchemeId, AuthSchemePreference};
pub use aws_smithy_runtime_api::client::behavior_version::BehaviorVersion;
pub use aws_smithy_runtime_api::client::stalled_stream_protection::StalledStreamProtectionConfig;
#[cfg(feature = "aws")]
pub use aws_smithy_types::checksum_config::{
    RequestChecksumCalculation, ResponseChecksumValidation,
};
pub use aws_smithy_types::retry::RetryConfig;
pub use aws_smithy_types::timeout::TimeoutConfig;
#[cfg(feature = "aws")]
pub use aws_types::endpoint_config::{AccountIdEndpointMode, UseDualStack, UseFips};
#[cfg(feature = "aws")]
pub use aws_types::region::Region;
#[cfg(feature = "aws")]
pub use aws_types::{app_name::AppName, sdk_ua_metadata::FrameworkMetadata};

use crate::endpoint::Outer;
use aws_smithy_async::rt::sleep::{AsyncSleep, SharedAsyncSleep};
use aws_smithy_async::time::{SharedTimeSource, TimeSource};
use aws_smithy_runtime::client::auth::no_auth::NoAuthRuntimePluginV2;
use aws_smithy_runtime_api::client::auth::{
    AuthScheme, ResolveAuthSchemeOptions, SharedAuthScheme, SharedAuthSchemeOptionResolver,
};
use aws_smithy_runtime_api::client::endpoint::{ResolveEndpoint, SharedEndpointResolver};
use aws_smithy_runtime_api::client::http::{HttpClient, SharedHttpClient};
use aws_smithy_runtime_api::client::identity::{
    ResolveCachedIdentity, ResolveIdentity, SharedIdentityCache, SharedIdentityResolver,
};
use aws_smithy_runtime_api::client::interceptors::{Intercept, SharedInterceptor};
use aws_smithy_runtime_api::client::retries::classifiers::{ClassifyRetry, SharedRetryClassifier};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::{
    RuntimePlugin, SharedRuntimePlugin, StaticRuntimePlugin,
};
use aws_smithy_runtime_api::shared::IntoShared;
use aws_smithy_schema::protocol::{ClientProtocol, SharedClientProtocol};
use aws_smithy_types::config_bag::Layer;
use std::any::{type_name, TypeId};
use std::fmt;
use std::sync::Arc;
#[cfg(feature = "aws")]
use {
    aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider},
    aws_runtime::invocation_id::{InvocationIdGenerator, SharedInvocationIdGenerator},
    aws_types::SdkConfig,
};

/// Configuration for a [`DynamicClient`](crate::DynamicClient).
///
/// Pass it to the client builder with [`config`](crate::client::DynamicClientBuilder::config).
///
/// ```
/// use aws_smithy_dynamic_client::config::{BehaviorVersion, Config};
///
/// let config = Config::builder()
///     .behavior_version(BehaviorVersion::latest())
///     .build();
/// ```
#[derive(Clone, Debug)]
pub struct Config {
    builder: Builder,
}

impl Config {
    /// Returns a builder for a config.
    pub fn builder() -> Builder {
        Builder::default()
    }
}

/// A builder for a [`Config`].
#[derive(Clone, Debug, Default)]
pub struct Builder {
    pub(crate) behavior_version: Option<BehaviorVersion>,
    pub(crate) protocol: Option<SharedClientProtocol>,
    pub(crate) http_client: Option<SharedHttpClient>,
    pub(crate) sleep_impl: Option<SharedAsyncSleep>,
    pub(crate) time_source: Option<SharedTimeSource>,
    pub(crate) retry_config: Option<RetryConfig>,
    pub(crate) timeout_config: Option<TimeoutConfig>,
    pub(crate) retry_partition: Option<RetryPartition>,
    pub(crate) identity_cache: Option<SharedIdentityCache>,
    pub(crate) identity_resolvers: Vec<(AuthSchemeId, SharedIdentityResolver)>,
    pub(crate) auth_schemes: Vec<SharedAuthScheme>,
    pub(crate) auth_scheme_resolver: Option<SharedAuthSchemeOptionResolver>,
    pub(crate) auth_scheme_preference: Option<AuthSchemePreference>,
    pub(crate) endpoint_url: Option<EndpointUrl>,
    pub(crate) endpoint_resolver: Option<SharedEndpointResolver>,
    pub(crate) stalled_stream_protection: Option<StalledStreamProtectionConfig>,
    pub(crate) retry_classifiers: Vec<SharedRetryClassifier>,
    pub(crate) interceptors: Vec<SharedInterceptor>,
    pub(crate) runtime_plugins: Vec<SharedRuntimePlugin>,
    // The values set by `put`, in the order they were set. A key set twice is listed twice.
    pub(crate) puts: Vec<Put>,
    #[cfg(feature = "aws")]
    pub(crate) region: Option<Region>,
    #[cfg(feature = "aws")]
    pub(crate) sigv4a_signing_region_set: Option<aws_types::region::SigningRegionSet>,
    #[cfg(feature = "aws")]
    pub(crate) invocation_id_generator: Option<SharedInvocationIdGenerator>,
    #[cfg(feature = "aws")]
    pub(crate) disable_clock_skew_correction: Option<bool>,
    #[cfg(feature = "aws")]
    pub(crate) app_name: Option<AppName>,
    #[cfg(feature = "aws")]
    pub(crate) framework_metadata: Vec<FrameworkMetadata>,
    // Runtime components that a child client copies from the operation that creates it.
    // `into_parts` uses this in place of the components built from the fields above.
    pub(crate) runtime_components: Option<RuntimeComponentsBuilder>,
}

impl Builder {
    /// Sets the behavior major version.
    ///
    /// A behavior version is required. It pins default behavior, so a client keeps its
    /// behavior when the crate is upgraded.
    pub fn behavior_version(mut self, behavior_version: BehaviorVersion) -> Self {
        self.behavior_version = Some(behavior_version);
        self
    }

    /// Sets the protocol to use, in place of the one detected from the service's protocol
    /// traits.
    pub fn protocol(mut self, protocol: impl ClientProtocol + 'static) -> Self {
        self.protocol = Some(SharedClientProtocol::new(protocol));
        self
    }

    /// Sets the HTTP client that sends requests.
    ///
    /// Without one, the default HTTP client is used. The default client needs the
    /// `default-https-client` feature. The feature is on by default.
    pub fn http_client(mut self, http_client: impl HttpClient + 'static) -> Self {
        self.http_client = Some(SharedHttpClient::new(http_client));
        self
    }

    /// Sets the async sleep implementation used for retries and timeouts.
    ///
    /// Without one, the Tokio sleep is used. The Tokio sleep needs the `rt-tokio` feature. The
    /// feature is on by default.
    pub fn sleep_impl(mut self, sleep_impl: impl AsyncSleep + 'static) -> Self {
        self.sleep_impl = Some(SharedAsyncSleep::new(sleep_impl));
        self
    }

    /// Sets the time source that the client reads the current time from.
    ///
    /// Without one, the system clock is used. A target with no system clock, such as
    /// `wasm32-unknown-unknown`, needs a time source.
    pub fn time_source(mut self, time_source: impl TimeSource + 'static) -> Self {
        self.time_source = Some(SharedTimeSource::new(time_source));
        self
    }

    /// Sets the retry config.
    ///
    /// Without one, the default for the behavior version is used.
    pub fn retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = Some(retry_config);
        self
    }

    /// Sets the timeout config.
    ///
    /// Without one, the default for the behavior version is used.
    pub fn timeout_config(mut self, timeout_config: TimeoutConfig) -> Self {
        self.timeout_config = Some(timeout_config);
        self
    }

    /// Sets the retry partition. Clients in the same partition share retry state, such as the
    /// retry token bucket.
    ///
    /// Without one, the partition is named after the service shape.
    pub fn retry_partition(mut self, retry_partition: RetryPartition) -> Self {
        self.retry_partition = Some(retry_partition);
        self
    }

    /// Sets the identity cache that holds resolved identities, such as credentials, until they
    /// expire.
    ///
    /// Without one, the default identity cache is used. The `aws` feature uses
    /// `StaticStabilityCache`; other builds use the lazy cache.
    pub fn identity_cache(mut self, identity_cache: impl ResolveCachedIdentity + 'static) -> Self {
        self.identity_cache = Some(SharedIdentityCache::new(identity_cache));
        self
    }

    /// Sets the identity resolver for the auth scheme `scheme_id`.
    ///
    /// The model specifies auth schemes by trait. The table below gives the scheme ID for each
    /// trait and the identity its resolver must produce.
    ///
    /// | Trait | Scheme ID | Identity |
    /// |---|---|---|
    /// | `@httpBearerAuth` | `HTTP_BEARER_AUTH_SCHEME_ID` | [`Token`] |
    /// | `@httpApiKeyAuth` | `HTTP_API_KEY_AUTH_SCHEME_ID` | [`Token`] |
    /// | `@httpBasicAuth` | `HTTP_BASIC_AUTH_SCHEME_ID` | [`Login`] |
    /// | `@aws.auth#sigv4`, `@aws.auth#sigv4a` | `sigv4`, `sigv4a` | AWS credentials |
    ///
    /// `Token` and `Login` implement [`ResolveIdentity`], so a fixed value works as its own
    /// resolver:
    ///
    /// ```
    /// use aws_smithy_dynamic_client::config::Config;
    /// use aws_smithy_runtime_api::client::auth::http::HTTP_BEARER_AUTH_SCHEME_ID;
    /// use aws_smithy_runtime_api::client::identity::http::Token;
    ///
    /// let config = Config::builder()
    ///     .identity_resolver(HTTP_BEARER_AUTH_SCHEME_ID, Token::new("my-token", None))
    ///     .build();
    /// ```
    ///
    /// A service with both `@httpBearerAuth` and `@httpApiKeyAuth` needs one call for each
    /// scheme. A later call for the same scheme wins. For AWS credentials,
    /// [`credentials_provider`](Self::credentials_provider) sets the resolver of both `sigv4`
    /// and `sigv4a`, and also counts as a call for each.
    ///
    /// [`Token`]: aws_smithy_runtime_api::client::identity::http::Token
    /// [`Login`]: aws_smithy_runtime_api::client::identity::http::Login
    pub fn identity_resolver(
        mut self,
        scheme_id: AuthSchemeId,
        identity_resolver: impl ResolveIdentity + 'static,
    ) -> Self {
        self.identity_resolvers
            .push((scheme_id, identity_resolver.into_shared()));
        self
    }

    /// Adds an auth scheme. Each call adds one more.
    ///
    /// The scheme is used for the calls whose operation has the scheme's ID in its auth schemes
    /// from the model. The ID of a modeled scheme is the shape name of its auth trait, such as
    /// `customAuth` for `@example#customAuth`. So a scheme for a custom auth trait of the model
    /// needs no auth scheme resolver. A scheme with the ID of a built-in scheme, such as
    /// `httpBearerAuth`, replaces the built-in one.
    ///
    /// Set the scheme's identity resolver with [`identity_resolver`](Self::identity_resolver),
    /// or return one from the scheme's own `identity_resolver`.
    pub fn push_auth_scheme(mut self, auth_scheme: impl AuthScheme + 'static) -> Self {
        self.auth_schemes.push(auth_scheme.into_shared());
        self
    }

    /// Sets the auth scheme resolver. For each call, the resolver returns the auth schemes to
    /// try, in order.
    ///
    /// Without one, each call tries the operation's auth schemes from the model, as listed by
    /// [`AuthSchemeParams::auth_schemes`]. A resolver gets the same [`AuthSchemeParams`]:
    ///
    /// ```
    /// use aws_smithy_dynamic_client::config::{AuthSchemeParams, Config};
    /// use aws_smithy_runtime_api::client::auth::{
    ///     AuthSchemeOption, AuthSchemeOptionResolverParams, AuthSchemeOptionsFuture,
    ///     ResolveAuthSchemeOptions,
    /// };
    /// use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
    /// use aws_smithy_types::config_bag::ConfigBag;
    ///
    /// // Tries the operation's auth schemes in reverse order.
    /// #[derive(Debug)]
    /// struct Reversed;
    ///
    /// impl ResolveAuthSchemeOptions for Reversed {
    ///     fn resolve_auth_scheme_options_v2<'a>(
    ///         &'a self,
    ///         params: &'a AuthSchemeOptionResolverParams,
    ///         _cfg: &'a ConfigBag,
    ///         _components: &'a RuntimeComponents,
    ///     ) -> AuthSchemeOptionsFuture<'a> {
    ///         let params = params.get::<AuthSchemeParams>().expect("a dynamic client call");
    ///         let options = params.auth_schemes().iter().rev().cloned();
    ///         AuthSchemeOptionsFuture::ready(Ok(options.map(AuthSchemeOption::from).collect()))
    ///     }
    /// }
    ///
    /// let config = Config::builder().auth_scheme_resolver(Reversed).build();
    /// ```
    pub fn auth_scheme_resolver(
        mut self,
        auth_scheme_resolver: impl ResolveAuthSchemeOptions + 'static,
    ) -> Self {
        self.auth_scheme_resolver = Some(auth_scheme_resolver.into_shared());
        self
    }

    /// Sets the auth scheme preference. Each call tries the preferred auth schemes first, in the
    /// preference's order, and then the rest of its auth schemes.
    ///
    /// The preference only reorders the auth schemes of a call. A preferred scheme that the call
    /// does not have is ignored.
    ///
    /// ```
    /// use aws_smithy_dynamic_client::config::Config;
    /// use aws_smithy_runtime_api::client::auth::http::HTTP_BEARER_AUTH_SCHEME_ID;
    ///
    /// let config = Config::builder()
    ///     .auth_scheme_preference([HTTP_BEARER_AUTH_SCHEME_ID])
    ///     .build();
    /// ```
    pub fn auth_scheme_preference(
        mut self,
        auth_scheme_preference: impl Into<AuthSchemePreference>,
    ) -> Self {
        self.auth_scheme_preference = Some(auth_scheme_preference.into());
        self
    }

    /// Allows calls with no auth.
    ///
    /// Each call tries `noAuth` after the auth schemes of its operation. So a call with no
    /// identity for any of those schemes is sent with no auth.
    pub fn allow_no_auth(mut self) -> Self {
        self.runtime_plugins
            .push(NoAuthRuntimePluginV2::new().into_shared());
        self
    }

    /// Sets the stalled stream protection config.
    ///
    /// Without one, the default for the behavior version is used.
    pub fn stalled_stream_protection(
        mut self,
        stalled_stream_protection: StalledStreamProtectionConfig,
    ) -> Self {
        self.stalled_stream_protection = Some(stalled_stream_protection);
        self
    }

    /// Adds a retry classifier. Each call adds one more.
    pub fn retry_classifier(mut self, retry_classifier: impl ClassifyRetry + 'static) -> Self {
        self.retry_classifiers
            .push(SharedRetryClassifier::new(retry_classifier));
        self
    }

    /// Adds an interceptor. Each call adds one more, and interceptors run in the order they are
    /// added.
    pub fn interceptor(mut self, interceptor: impl Intercept + 'static) -> Self {
        self.interceptors.push(SharedInterceptor::new(interceptor));
        self
    }

    /// Adds a runtime plugin. Each call adds one more.
    ///
    /// Runtime plugins are applied after the rest of the config, in the order they are added,
    /// so a plugin can override a value set here.
    pub fn runtime_plugin(mut self, runtime_plugin: impl RuntimePlugin + 'static) -> Self {
        self.runtime_plugins
            .push(SharedRuntimePlugin::new(runtime_plugin));
        self
    }

    /// Sets a typed value for a setting that only some models use.
    ///
    /// The Rust type is the key. A key stored with `StoreReplace` keeps one value, and a later
    /// `put` wins. A key stored with `StoreAppend` keeps every `put`.
    pub fn put<T: ConfigKey>(mut self, value: T) -> Self
    where
        T::Storer: sealed::Sealed<T>,
    {
        self.puts.push(Put {
            type_id: TypeId::of::<T>(),
            name: type_name::<T>(),
            applies: T::APPLIES,
            store: Arc::new(move |layer| {
                <T::Storer as sealed::Sealed<T>>::store(layer, value.clone(), sealed::Token)
            }),
        });
        self
    }

    /// Sets the endpoint URL to send requests to.
    ///
    /// A parameter of the endpoint rules with the `SDK::Endpoint` built-in gets the URL as its
    /// value, as the Smithy rules engine requires. The rules then run with that value, so they
    /// can add a host prefix or a path. Otherwise, the URL replaces the endpoint rules, and every
    /// request goes to it.
    ///
    /// [`build()`](crate::client::DynamicClientBuilder::build) fails when the URL replaces the
    /// rules and has no scheme or no host. A per-call URL with the same problem fails the call
    /// before it sends.
    pub fn endpoint_url(mut self, endpoint_url: impl Into<String>) -> Self {
        self.endpoint_url = Some(EndpointUrl::Set(endpoint_url.into()));
        self
    }

    /// Sets the endpoint resolver, in place of the resolver made from the service's endpoint
    /// rules.
    ///
    /// The resolver reads the endpoint rule-set parameter values of each call from
    /// [`BoundEndpointParams`](crate::BoundEndpointParams). The `BoundEndpointParams` docs have an
    /// example.
    ///
    /// An [`endpoint_url`](Self::endpoint_url) does not replace this resolver. When a parameter of
    /// the rules has the `SDK::Endpoint` endpoint rule-set built-in, the resolver reads the URL as
    /// that parameter's value.
    pub fn endpoint_resolver(mut self, endpoint_resolver: impl ResolveEndpoint + 'static) -> Self {
        self.endpoint_resolver = Some(Outer(endpoint_resolver).into_shared());
        self
    }

    /// Sets the AWS region.
    #[cfg(feature = "aws")]
    pub fn region(mut self, region: Region) -> Self {
        self.region = Some(region);
        self
    }

    /// Sets the provider of the AWS credentials that sign requests with SigV4 or SigV4a.
    ///
    /// The provider is the identity resolver of both `sigv4` and `sigv4a`, as if it were set
    /// with [`identity_resolver`](Self::identity_resolver) for each. The last call for a scheme
    /// wins.
    #[cfg(feature = "aws")]
    pub fn credentials_provider(
        self,
        credentials_provider: impl ProvideCredentials + 'static,
    ) -> Self {
        let credentials_provider = SharedCredentialsProvider::new(credentials_provider);
        self.identity_resolver(
            aws_runtime::auth::sigv4::SCHEME_ID,
            credentials_provider.clone(),
        )
        .identity_resolver(aws_runtime::auth::sigv4a::SCHEME_ID, credentials_provider)
    }

    /// Sets the generator of the invocation ID sent with each request.
    #[cfg(feature = "aws")]
    pub fn invocation_id_generator(
        mut self,
        invocation_id_generator: impl InvocationIdGenerator + 'static,
    ) -> Self {
        self.invocation_id_generator =
            Some(SharedInvocationIdGenerator::new(invocation_id_generator));
        self
    }

    /// Sets whether clock skew correction is disabled.
    ///
    /// Clock skew correction is on by default. It adjusts the request time by the difference
    /// between the client's clock and the server's clock.
    #[cfg(feature = "aws")]
    pub fn disable_clock_skew_correction(mut self, disable_clock_skew_correction: bool) -> Self {
        self.disable_clock_skew_correction = Some(disable_clock_skew_correction);
        self
    }

    /// Sets the app name. The client sends it in the user agent of each request to an AWS
    /// service.
    #[cfg(feature = "aws")]
    pub fn app_name(mut self, app_name: AppName) -> Self {
        self.app_name = Some(app_name);
        self
    }

    /// Adds framework metadata. The client sends it in the user agent of each request to an AWS
    /// service.
    ///
    /// A library built on the client sets it to identify itself. Each call adds one more entry.
    #[cfg(feature = "aws")]
    pub fn framework_metadata(mut self, framework_metadata: FrameworkMetadata) -> Self {
        self.framework_metadata.push(framework_metadata);
        self
    }

    /// Builds the config.
    pub fn build(self) -> Config {
        Config { builder: self }
    }

    // Layers `later` over `self`: each field `later` sets wins, and lists append.
    pub(crate) fn merge(mut self, mut later: Builder) -> Self {
        self.retry_classifiers.append(&mut later.retry_classifiers);
        self.interceptors.append(&mut later.interceptors);
        self.runtime_plugins.append(&mut later.runtime_plugins);
        self.puts.append(&mut later.puts);
        self.identity_resolvers
            .append(&mut later.identity_resolvers);
        self.auth_schemes.append(&mut later.auth_schemes);
        #[cfg(feature = "aws")]
        self.framework_metadata
            .append(&mut later.framework_metadata);
        Self {
            behavior_version: later.behavior_version.or(self.behavior_version),
            protocol: later.protocol.or(self.protocol),
            http_client: later.http_client.or(self.http_client),
            sleep_impl: later.sleep_impl.or(self.sleep_impl),
            time_source: later.time_source.or(self.time_source),
            retry_config: later.retry_config.or(self.retry_config),
            // A later timeout config keeps each timeout it leaves unset from the earlier one, as
            // generated clients merge timeout configs.
            timeout_config: match (later.timeout_config, self.timeout_config) {
                (Some(mut later), Some(earlier)) => {
                    later.take_defaults_from(&earlier);
                    Some(later)
                }
                (later, earlier) => later.or(earlier),
            },
            retry_partition: later.retry_partition.or(self.retry_partition),
            identity_cache: later.identity_cache.or(self.identity_cache),
            identity_resolvers: self.identity_resolvers,
            auth_schemes: self.auth_schemes,
            auth_scheme_resolver: later.auth_scheme_resolver.or(self.auth_scheme_resolver),
            auth_scheme_preference: later.auth_scheme_preference.or(self.auth_scheme_preference),
            endpoint_url: match later.endpoint_url {
                Some(later) => Some(later.over(self.endpoint_url)),
                None => self.endpoint_url,
            },
            endpoint_resolver: later.endpoint_resolver.or(self.endpoint_resolver),
            stalled_stream_protection: later
                .stalled_stream_protection
                .or(self.stalled_stream_protection),
            retry_classifiers: self.retry_classifiers,
            interceptors: self.interceptors,
            runtime_plugins: self.runtime_plugins,
            puts: self.puts,
            #[cfg(feature = "aws")]
            region: later.region.or(self.region),
            #[cfg(feature = "aws")]
            sigv4a_signing_region_set: later
                .sigv4a_signing_region_set
                .or(self.sigv4a_signing_region_set),
            #[cfg(feature = "aws")]
            invocation_id_generator: later
                .invocation_id_generator
                .or(self.invocation_id_generator),
            #[cfg(feature = "aws")]
            disable_clock_skew_correction: later
                .disable_clock_skew_correction
                .or(self.disable_clock_skew_correction),
            #[cfg(feature = "aws")]
            app_name: later.app_name.or(self.app_name),
            #[cfg(feature = "aws")]
            framework_metadata: self.framework_metadata,
            runtime_components: later.runtime_components.or(self.runtime_components),
        }
    }

    // Splits the config into the parts generated clients store the config in. The behavior
    // version and the `put` values are left out, because a client stores them apart. A
    // protocol, when one is set, is stored in the layer.
    pub(crate) fn into_parts(mut self, name: &'static str) -> ConfigParts {
        // A child client copies the runtime components of the operation that creates it. Other
        // clients build their components from the config fields.
        let components = match self.runtime_components.take() {
            Some(components) => components,
            None => {
                let mut components = RuntimeComponentsBuilder::new(name);
                components.set_http_client(self.http_client.clone());
                components.set_sleep_impl(self.sleep_impl.clone());
                components.set_time_source(self.time_source.clone());
                components.set_identity_cache(self.identity_cache.clone());
                components.set_auth_scheme_option_resolver(self.auth_scheme_resolver.clone());
                components.set_endpoint_resolver(self.endpoint_resolver.clone());
                for retry_classifier in &self.retry_classifiers {
                    components.push_retry_classifier(retry_classifier.clone());
                }
                for interceptor in &self.interceptors {
                    components.push_interceptor(interceptor.clone());
                }
                // Set in order, so the last resolver for a scheme wins.
                for (scheme_id, identity_resolver) in &self.identity_resolvers {
                    components.set_identity_resolver(scheme_id.clone(), identity_resolver.clone());
                }
                for auth_scheme in &self.auth_schemes {
                    components.push_auth_scheme(auth_scheme.clone());
                }
                components
            }
        };
        let mut layer = Layer::new(name);
        if let Some(protocol) = self.protocol {
            layer.store_put(protocol);
        }
        if let Some(retry_config) = self.retry_config {
            layer.store_put(retry_config);
        }
        if let Some(timeout_config) = self.timeout_config {
            layer.store_put(timeout_config);
        }
        if let Some(retry_partition) = self.retry_partition {
            layer.store_put(retry_partition);
        }
        if let Some(stalled_stream_protection) = self.stalled_stream_protection {
            layer.store_put(stalled_stream_protection);
        }
        if let Some(auth_scheme_preference) = self.auth_scheme_preference {
            layer.store_put(auth_scheme_preference);
        }
        // The region is also the SigV4 signing region.
        #[cfg(feature = "aws")]
        if let Some(region) = self.region {
            layer.store_put(aws_types::region::SigningRegion::from(region.clone()));
            layer.store_put(region);
        }
        #[cfg(feature = "aws")]
        if let Some(sigv4a_signing_region_set) = self.sigv4a_signing_region_set {
            layer.store_put(sigv4a_signing_region_set);
        }
        #[cfg(feature = "aws")]
        if let Some(invocation_id_generator) = self.invocation_id_generator {
            layer.store_put(invocation_id_generator);
        }
        #[cfg(feature = "aws")]
        if let Some(disable_clock_skew_correction) = self.disable_clock_skew_correction {
            layer.store_put(
                aws_runtime::service_clock_skew::DisableClockSkewCorrection::from(
                    disable_clock_skew_correction,
                ),
            );
        }
        #[cfg(feature = "aws")]
        if let Some(app_name) = self.app_name {
            layer.store_put(app_name);
        }
        #[cfg(feature = "aws")]
        for framework_metadata in self.framework_metadata {
            layer.store_append(framework_metadata);
        }
        ConfigParts {
            layer,
            components,
            runtime_plugins: self.runtime_plugins,
        }
    }
}

// `ConfigParts` holds the parts of a config: a config layer, runtime components, and the user's
// runtime plugins.
pub(crate) struct ConfigParts {
    pub(crate) layer: Layer,
    pub(crate) components: RuntimeComponentsBuilder,
    pub(crate) runtime_plugins: Vec<SharedRuntimePlugin>,
}

// Returns a plugin with the values set by `put`, in the order they were set. Returns `None` when
// no value was set.
pub(crate) fn puts_plugin(puts: &[Put]) -> Option<StaticRuntimePlugin> {
    if puts.is_empty() {
        return None;
    }
    let mut layer = Layer::new("DynamicClientPuts");
    for put in puts {
        (put.store)(&mut layer);
    }
    Some(StaticRuntimePlugin::new().with_config(layer.freeze()))
}

// A value set by `put`. At `build()`, the value is written into a layer by `store`, and the key
// is checked against the service.
#[derive(Clone)]
pub(crate) struct Put {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) applies: &'static [Applies],
    pub(crate) store: Arc<dyn Fn(&mut Layer) + Send + Sync>,
}

impl fmt::Debug for Put {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Put")
            .field("name", &self.name)
            .field("applies", &self.applies)
            .finish_non_exhaustive()
    }
}

// Where the endpoint URL of a config comes from. An `SdkConfig` URL depends on the service, so the
// client resolves it once the client knows the service.
#[derive(Clone, Debug)]
pub(crate) enum EndpointUrl {
    // Set by `endpoint_url(..)`.
    Set(String),
    // From an `SdkConfig`. Its service config loader can hold a URL for each service, from the
    // environment or the profile. `earlier` is the URL of the config this one is layered over.
    // The client uses it when the `SdkConfig` has no URL for the service.
    #[cfg(feature = "aws")]
    FromSdkConfig {
        sdk_config: Box<SdkConfig>,
        earlier: Option<Box<EndpointUrl>>,
    },
}

impl EndpointUrl {
    // Layers `self` over `_earlier`, the URL of an earlier config.
    fn over(self, _earlier: Option<EndpointUrl>) -> Self {
        match self {
            EndpointUrl::Set(url) => EndpointUrl::Set(url),
            #[cfg(feature = "aws")]
            EndpointUrl::FromSdkConfig {
                sdk_config,
                earlier,
            } => EndpointUrl::FromSdkConfig {
                sdk_config,
                earlier: match earlier {
                    Some(earlier) => Some(Box::new(earlier.over(_earlier))),
                    None => _earlier.map(Box::new),
                },
            },
        }
    }

    // Returns the URL for the service with `_sdk_id`, the `sdkId` of the service's
    // `@aws.api#service` trait. An `SdkConfig` URL set in code wins. A URL for the service comes
    // next, then the `SdkConfig`'s shared URL. Generated clients pick the URL in the same order.
    // Without any of them, the URL of the earlier config wins.
    pub(crate) fn resolve(self, _sdk_id: Option<&str>) -> Option<String> {
        match self {
            EndpointUrl::Set(url) => Some(url),
            #[cfg(feature = "aws")]
            EndpointUrl::FromSdkConfig {
                sdk_config,
                earlier,
            } => {
                let shared = sdk_config.endpoint_url().map(str::to_owned);
                let earlier = || earlier.and_then(|earlier| earlier.resolve(_sdk_id));
                if sdk_config.get_origin("endpoint_url").is_client_config() {
                    return shared.or_else(earlier);
                }
                let key = |sdk_id| {
                    aws_types::service_config::ServiceConfigKey::builder()
                        .service_id(sdk_id)
                        .env("AWS_ENDPOINT_URL")
                        .profile("endpoint_url")
                        .build()
                        .expect("every field is set")
                };
                _sdk_id
                    .zip(sdk_config.service_config())
                    .and_then(|(sdk_id, service_config)| service_config.load_config(key(sdk_id)))
                    .or(shared)
                    .or_else(earlier)
            }
        }
    }
}

// How `put` stores a key: `StoreReplace` keys with `store_put`, and `StoreAppend` keys with
// `store_append`. The trait is sealed, so new store kinds can be added without a breaking change.
mod sealed {
    use aws_smithy_types::config_bag::{Layer, Storable, StoreAppend, StoreReplace};

    pub trait Sealed<T> {
        fn store(layer: &mut Layer, value: T, _token: Token);
    }

    impl<T: Storable<Storer = StoreReplace<T>>> Sealed<T> for StoreReplace<T> {
        fn store(layer: &mut Layer, value: T, _token: Token) {
            layer.store_put(value);
        }
    }

    impl<T: Storable<Storer = StoreAppend<T>>> Sealed<T> for StoreAppend<T> {
        fn store(layer: &mut Layer, value: T, _token: Token) {
            layer.store_append(value);
        }
    }

    // A public type in a private module: no other crate can name it, so no other crate can
    // create one or call `store`.
    #[derive(Debug)]
    pub struct Token;
}

impl From<Config> for Builder {
    fn from(config: Config) -> Self {
        config.builder
    }
}

/// Copies the settings of an [`SdkConfig`] into a builder.
///
/// A setting the `SdkConfig` leaves unset stays unset in the builder. So a builder made from an
/// `SdkConfig` can be layered over another config with
/// [`config`](crate::client::DynamicClientBuilder::config), and only the settings the `SdkConfig`
/// sets win.
#[cfg(feature = "aws")]
impl From<&SdkConfig> for Builder {
    // TODO(dynamic-client): Copy the other `SdkConfig` settings, such as the checksum settings,
    // when the config gets setters or keys for them.
    fn from(sdk_config: &SdkConfig) -> Self {
        let builder = Builder {
            behavior_version: sdk_config.behavior_version(),
            protocol: sdk_config.protocol(),
            http_client: sdk_config.http_client(),
            sleep_impl: sdk_config.sleep_impl(),
            time_source: sdk_config.time_source(),
            retry_config: sdk_config.retry_config().cloned(),
            timeout_config: sdk_config.timeout_config().cloned(),
            identity_cache: sdk_config.identity_cache(),
            stalled_stream_protection: sdk_config.stalled_stream_protection(),
            auth_scheme_preference: sdk_config.auth_scheme_preference().cloned(),
            endpoint_url: (sdk_config.endpoint_url().is_some()
                || sdk_config.service_config().is_some())
            .then(|| EndpointUrl::FromSdkConfig {
                sdk_config: Box::new(sdk_config.clone()),
                earlier: None,
            }),
            region: sdk_config.region().cloned(),
            sigv4a_signing_region_set: sdk_config.sigv4a_signing_region_set().cloned(),
            disable_clock_skew_correction: sdk_config.disable_clock_skew_correction(),
            app_name: sdk_config.app_name().cloned(),
            framework_metadata: sdk_config.framework_metadata().to_vec(),
            ..Default::default()
        };
        let mut builder = match sdk_config.credentials_provider() {
            Some(credentials_provider) => builder.credentials_provider(credentials_provider),
            None => builder,
        };
        if let Some(use_fips) = sdk_config.use_fips() {
            builder = builder.put(UseFips(use_fips));
        }
        if let Some(use_dual_stack) = sdk_config.use_dual_stack() {
            builder = builder.put(UseDualStack(use_dual_stack));
        }
        if let Some(mode) = sdk_config.account_id_endpoint_mode() {
            builder = builder.put(mode.clone());
        }
        if let Some(disable) = sdk_config.disable_request_compression() {
            builder = builder.put(DisableRequestCompression(disable));
        }
        if let Some(calculation) = sdk_config.request_checksum_calculation() {
            builder = builder.put(calculation);
        }
        if let Some(validation) = sdk_config.response_checksum_validation() {
            builder = builder.put(validation);
        }
        // As in generated clients, the request compression interceptor checks this minimum, and an
        // invalid minimum fails each call with `@requestCompression`.
        if let Some(bytes) = sdk_config.request_min_compression_size_bytes() {
            builder = builder.put(RequestMinCompressionSizeBytes(bytes));
        }
        builder
    }
}
