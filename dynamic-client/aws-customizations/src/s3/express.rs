/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// S3 Express One Zone: the `sigv4-s3express` auth scheme, session credentials from
// `CreateSession`, and the `x-amz-s3session-token` header.

use aws_credential_types::credential_feature::AwsCredentialFeature;
use aws_credential_types::Credentials;
use aws_runtime::auth::sigv4::{SigV4Signer, SCHEME_ID as SIGV4_SCHEME_ID};
use aws_runtime::auth::SigV4SessionTokenNameOverride;
use aws_sigv4::http_request::{SignatureLocation, SigningSettings};
use aws_smithy_dynamic_client::config::{EndpointParam, EndpointParams};
use aws_smithy_dynamic_client::BoundEndpointParams;
use aws_smithy_runtime::expiring_cache::ExpiringCache;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::auth::{AuthScheme, AuthSchemeId, Sign};
use aws_smithy_runtime_api::client::endpoint::EndpointResolverParams;
use aws_smithy_runtime_api::client::identity::{
    Identity, IdentityCacheLocation, IdentityFuture, ResolveCachedIdentity, ResolveIdentity,
    SharedIdentityResolver,
};
use aws_smithy_runtime_api::client::runtime_components::{
    GetIdentityResolver, RuntimeComponents, RuntimeComponentsBuilder,
};
use aws_smithy_types::config_bag::ConfigBag;
use aws_smithy_types::endpoint::Endpoint;
use aws_smithy_types::DocumentV2;
use fastrand::Rng;
use hmac::{digest::FixedOutput, Hmac, KeyInit, Mac};
use lru::LruCache;
use sha2::Sha256;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// The auth scheme ID for S3 Express.
pub(super) const SCHEME_ID: AuthSchemeId = AuthSchemeId::new("sigv4-s3express");

const BUCKET: EndpointParam<String> = EndpointParam::from_static("Bucket");
const DISABLE_S3_EXPRESS_SESSION_AUTH: EndpointParam<bool> =
    EndpointParam::from_static("DisableS3ExpressSessionAuth");
const ENV_DISABLE_S3_EXPRESS_SESSION_AUTH: &str = "AWS_S3_DISABLE_EXPRESS_SESSION_AUTH";

const DEFAULT_MAX_CACHE_CAPACITY: usize = 100;
const DEFAULT_BUFFER_TIME: Duration = Duration::from_secs(10);

// Returns the `DisableS3ExpressSessionAuth` value from the environment, or `None` when the
// variable is unset or has a value other than `true` or `false`.
pub(super) fn env_disabled() -> Option<bool> {
    // TODO(dynamic-client): Remove this read of the environment. The environment variable must be
    // read by the time the `SdkConfig` is created. The dynamic client must not look up values from
    // the environment or any other external source.
    let value = std::env::var(ENV_DISABLE_S3_EXPRESS_SESSION_AUTH).ok()?;
    let parsed = parse_env_value(&value);
    if parsed.is_none() {
        tracing::warn!(
            "environment variable `{ENV_DISABLE_S3_EXPRESS_SESSION_AUTH}` ignored since it only \
             accepts either `true` or `false` (case-insensitive), but got `{value}`"
        );
    }
    parsed
}

// Returns the boolean value of an environment variable, or `None` when it is not `true` or
// `false`, ignoring case.
fn parse_env_value(value: &str) -> Option<bool> {
    if value.eq_ignore_ascii_case("true") {
        Some(true)
    } else if value.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

// Adds the S3 Express settings to the plugin's config layer. `env_disabled` is the
// `DisableS3ExpressSessionAuth` value from the environment.
pub(super) fn config(env_disabled: Option<bool>, layer: &mut aws_smithy_types::config_bag::Layer) {
    if let Some(disabled) = env_disabled {
        layer.store_append(EndpointParams::new().set(&DISABLE_S3_EXPRESS_SESSION_AUTH, disabled));
    }
    layer.store_put(SigV4SessionTokenNameOverride::new(
        |settings: &SigningSettings, cfg: &ConfigBag| {
            if !for_s3_express(cfg) {
                return Ok(settings.session_token_name_override);
            }
            let name = match settings.signature_location {
                SignatureLocation::Headers => "x-amz-s3session-token",
                SignatureLocation::QueryParams => "X-Amz-S3session-Token",
                _ => {
                    return Err(
                        "a new `SignatureLocation` needs an S3 Express session token name".into(),
                    )
                }
            };
            Ok(Some(name))
        },
    ));
}

// Returns the S3 Express auth scheme and its default identity resolver. The resolver gets
// session credentials from `CreateSession`.
pub(super) fn runtime_components() -> RuntimeComponentsBuilder {
    let mut components = RuntimeComponentsBuilder::new("S3ExpressRuntimePlugin")
        .with_auth_scheme(S3ExpressAuthScheme::new());
    components.set_identity_resolver(SCHEME_ID, DefaultS3ExpressIdentityProvider::new());
    components
}

// Returns whether the endpoint of the call uses the S3 Express auth scheme.
fn for_s3_express(cfg: &ConfigBag) -> bool {
    let Some(endpoint) = cfg.load::<Endpoint>() else {
        return false;
    };
    endpoint
        .auth_schemes()
        .iter()
        .any(|scheme| scheme.name() == SCHEME_ID.inner())
}

// The S3 Express auth scheme. It signs with the endpoint's signing name and region, and it uses
// session credentials from the `sigv4-s3express` identity resolver.
#[derive(Debug, Default)]
pub(super) struct S3ExpressAuthScheme {
    signer: SigV4Signer,
}

impl S3ExpressAuthScheme {
    fn new() -> Self {
        Self::default()
    }
}

impl AuthScheme for S3ExpressAuthScheme {
    fn scheme_id(&self) -> AuthSchemeId {
        SCHEME_ID
    }

    fn identity_resolver(
        &self,
        identity_resolvers: &dyn GetIdentityResolver,
    ) -> Option<SharedIdentityResolver> {
        identity_resolvers.identity_resolver(SCHEME_ID)
    }

    fn signer(&self) -> &dyn Sign {
        &self.signer
    }
}

// The identity provider that gets session credentials from `CreateSession`, and caches them per
// base credentials and bucket.
#[derive(Debug)]
struct DefaultS3ExpressIdentityProvider {
    cache: S3ExpressIdentityCache,
}

impl DefaultS3ExpressIdentityProvider {
    fn new() -> Self {
        Self {
            cache: S3ExpressIdentityCache::new(DEFAULT_MAX_CACHE_CAPACITY, DEFAULT_BUFFER_TIME),
        }
    }

    async fn identity(
        &self,
        runtime_components: &RuntimeComponents,
        cfg: &ConfigBag,
    ) -> Result<Identity, BoxError> {
        let bucket = bucket_name(cfg)?;
        let sigv4 = runtime_components
            .identity_resolver(SIGV4_SCHEME_ID)
            .ok_or("identity resolver for sigv4 should be set for S3")?;
        let base = runtime_components
            .identity_cache()
            .resolve_cached_identity(sigv4, runtime_components, cfg)
            .await?;
        let credentials = base
            .data::<Credentials>()
            .ok_or("wrong identity type for SigV4: expected AWS credentials")?;
        let key = self.cache.key(&bucket, credentials);
        let now = runtime_components.time_source().unwrap_or_default().now();
        self.cache
            .get_or_load(
                key,
                now,
                || async move { create_session(&bucket, cfg).await },
            )
            .await
    }
}

impl ResolveIdentity for DefaultS3ExpressIdentityProvider {
    fn resolve_identity<'a>(
        &'a self,
        runtime_components: &'a RuntimeComponents,
        cfg: &'a ConfigBag,
    ) -> IdentityFuture<'a> {
        IdentityFuture::new(async move { self.identity(runtime_components, cfg).await })
    }

    fn cache_location(&self) -> IdentityCacheLocation {
        IdentityCacheLocation::IdentityResolver
    }
}

// Returns the `Bucket` endpoint parameter of the call.
fn bucket_name(cfg: &ConfigBag) -> Result<String, BoxError> {
    let params = cfg
        .load::<EndpointResolverParams>()
        .ok_or("endpoint resolver params must be set")?;
    let params = params
        .get::<BoundEndpointParams>()
        .ok_or("`BoundEndpointParams` should be wrapped in `EndpointResolverParams`")?;
    params
        .get(&BUCKET)?
        .ok_or_else(|| "A bucket was not set in endpoint params".into())
}

// Calls `CreateSession` for `bucket` on a child client, and returns the session identity and its
// expiry.
async fn create_session(bucket: &str, cfg: &ConfigBag) -> Result<(Identity, SystemTime), BoxError> {
    let (client, per_call) =
        aws_smithy_dynamic_client::DynamicClient::child_from_call_context(cfg)?;
    let mut call = client.call("CreateSession");
    if let Some(config) = per_call {
        call = call.config_override(config);
    }
    let input =
        DocumentV2::Object([("Bucket".to_owned(), DocumentV2::String(bucket.to_owned()))].into());
    let output = call.input(input).send().await?;
    let mut credentials = session_credentials(output.members())?;
    credentials
        .get_property_mut_or_default::<Vec<AwsCredentialFeature>>()
        .push(AwsCredentialFeature::S3ExpressBucket);
    let expiry = credentials
        .expiry()
        .ok_or("`SessionCredentials` always has expiration")?;
    Ok((Identity::from(credentials), expiry))
}

// Reads the session credentials from the `CreateSession` output.
fn session_credentials(output: &DocumentV2) -> Result<Credentials, BoxError> {
    let credentials = output
        .as_object()
        .and_then(|output| output.get("Credentials"))
        .and_then(DocumentV2::as_object)
        .ok_or("no session credentials in response")?;
    let text = |name: &str| -> Result<String, BoxError> {
        credentials
            .get(name)
            .and_then(DocumentV2::as_string)
            .map(str::to_owned)
            .ok_or_else(|| format!("no `{name}` in the session credentials").into())
    };
    let expiration = credentials
        .get("Expiration")
        .and_then(DocumentV2::as_timestamp)
        .ok_or("no `Expiration` in the session credentials")?;
    let expiry = SystemTime::try_from(expiration)
        .map_err(|_| "credential expiration time cannot be represented by a SystemTime")?;
    Ok(Credentials::new(
        text("AccessKeyId")?,
        text("SecretAccessKey")?,
        Some(text("SessionToken")?),
        Some(expiry),
        "s3express",
    ))
}

// The key of one session: the bucket and a hash of the base credentials.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct CacheKey(Vec<u8>, String);

// The cache of S3 Express session identities, with one entry per base credentials and bucket.
pub(super) struct S3ExpressIdentityCache {
    inner: Mutex<LruCache<CacheKey, ExpiringCache<Identity, BoxError>>>,
    buffer_time: Duration,
    random_bytes: [u8; 64],
}

impl fmt::Debug for S3ExpressIdentityCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (size, capacity) = {
            let cache = self
                .inner
                .lock()
                .expect("the identity cache lock is not poisoned");
            (cache.len(), cache.cap())
        };
        f.debug_struct("S3ExpressIdentityCache")
            .field("buffer_time", &self.buffer_time)
            .field("size", &size)
            .field("capacity", &capacity)
            .finish()
    }
}

impl S3ExpressIdentityCache {
    fn new(capacity: usize, buffer_time: Duration) -> Self {
        let mut random_bytes = [0u8; 64];
        Rng::default().fill(&mut random_bytes);
        Self {
            inner: Mutex::new(LruCache::new(
                NonZeroUsize::new(capacity).expect("the cache capacity is not zero"),
            )),
            buffer_time,
            random_bytes,
        }
    }

    // Returns a cache key that does not expose the secret access key. Each cache uses a random
    // HMAC key.
    fn key(&self, bucket_name: &str, credentials: &Credentials) -> CacheKey {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.random_bytes).expect("HMAC accepts a 64-byte key");
        mac.update(credentials.access_key_id().as_bytes());
        mac.update(credentials.secret_access_key().as_bytes());
        CacheKey(mac.finalize_fixed().to_vec(), bucket_name.to_owned())
    }

    async fn get_or_load<F, Fut>(
        &self,
        key: CacheKey,
        now: SystemTime,
        loader: F,
    ) -> Result<Identity, BoxError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(Identity, SystemTime), BoxError>>,
    {
        let expiring_cache = {
            let mut inner = self
                .inner
                .lock()
                .expect("the identity cache lock is not poisoned");
            inner
                .get_or_insert_mut(key, || ExpiringCache::new(self.buffer_time))
                .clone()
        };
        if let Some(identity) = expiring_cache.yield_or_clear_if_expired(now).await {
            tracing::debug!(
                buffer_time = ?self.buffer_time,
                cached_expiration = ?identity.expiration(),
                "loaded identity from cache"
            );
            return Ok(identity);
        }
        let identity = expiring_cache.get_or_load(loader).await?;
        tracing::info!(
            valid_for = ?identity.expiration().and_then(|expiry| expiry.duration_since(now).ok()),
            "identity cache miss occurred; added new identity"
        );
        Ok(identity)
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_env_value, S3ExpressIdentityCache};
    use std::time::Duration;

    #[test]
    fn cache_keys_hide_the_secret_access_key() {
        let cache = S3ExpressIdentityCache::new(10, Duration::from_secs(10));
        let credentials =
            aws_credential_types::Credentials::new("access", "secret", None, None, "test");
        let key = cache.key("bucket--usw2-az1--x-s3", &credentials);
        let text = format!("{:?}", key.0);
        assert!(!text.contains("secret"));
        assert_eq!(key, cache.key("bucket--usw2-az1--x-s3", &credentials));
        assert_ne!(key, cache.key("other--usw2-az1--x-s3", &credentials));
    }

    #[test]
    fn environment_value_is_parsed() {
        assert_eq!(Some(true), parse_env_value("TRUE"));
        assert_eq!(Some(false), parse_env_value("false"));
        assert_eq!(None, parse_env_value("yes"));
    }
}
