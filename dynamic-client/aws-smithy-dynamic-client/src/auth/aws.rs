/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The SigV4 and SigV4a auth schemes, set up from the service's `@aws.auth#sigv4` and
// `@aws.auth#sigv4a` traits as generated clients set them up.

use aws_runtime::auth::{PayloadSigningOverride, SigV4OperationSigningConfig, SigningOptions};
use aws_smithy_lang::shape::{OperationView, ServiceView, ShapeType};
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::auth::{AuthSchemeId, AuthSchemeOption};
use aws_smithy_runtime_api::client::endpoint::{EndpointResolverParams, ResolveEndpoint};
use aws_smithy_runtime_api::client::runtime_components::{
    RuntimeComponents, RuntimeComponentsBuilder,
};
use aws_smithy_types::config_bag::{ConfigBag, Layer, Storable, StoreReplace};
use aws_smithy_types::Document;
use aws_types::SigningName;
use std::borrow::Cow;

const SIGV4: ShapeId = ShapeId::from_static("aws.auth#sigv4");
const SIGV4A: ShapeId = ShapeId::from_static("aws.auth#sigv4a");
const UNSIGNED_PAYLOAD: ShapeId = ShapeId::from_static("aws.auth#unsignedPayload");
const STREAMING: ShapeId = ShapeId::from_static("smithy.api#streaming");

// The SHA-256 hash of an empty payload, in lowercase hex.
const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

// Registers the SigV4 and SigV4a auth schemes for a service with their traits. The signing name
// is stored from the `name` of the SigV4 trait, or else of the SigV4a trait.
pub(crate) fn store_service_auth(
    service: &ServiceView<'_>,
    layer: &mut Layer,
    components: &mut RuntimeComponentsBuilder,
) {
    let signing_name = [SIGV4, SIGV4A]
        .iter()
        .filter_map(|id| service.get_trait(id))
        .find_map(|value| value.as_object()?.get("name")?.as_str());
    if let Some(signing_name) = signing_name {
        layer.store_put(SigningName::from(signing_name.to_owned()));
    }
    if service.has_trait(&SIGV4) {
        components.push_auth_scheme(aws_runtime::auth::sigv4::SigV4AuthScheme::new());
    }
    let endpoint_based_auth = uses_endpoint_based_auth(service);
    // A service with endpoint-based auth gets SigV4a, because its endpoint rules can list it.
    if service.has_trait(&SIGV4A) || endpoint_based_auth {
        components.push_auth_scheme(aws_runtime::auth::sigv4a::SigV4aAuthScheme::new());
    }
    if endpoint_based_auth {
        layer.store_put(EndpointBasedAuth);
    }
}

// The `sdkId`s of the services whose auth options follow the `authSchemes` of their endpoint. The
// generated clients of these services get the same list from the `EndpointBasedAuthScheme` and
// `Sigv4aAuthTraitBackfill` decorators.
const ENDPOINT_BASED_AUTH_SERVICES: &[&str] =
    &["CloudFront KeyValueStore", "EventBridge", "S3", "SESv2"];

// Returns whether the service's auth options follow the `authSchemes` of its endpoint.
pub(crate) fn uses_endpoint_based_auth(service: &ServiceView<'_>) -> bool {
    crate::client::modeled_sdk_id(service)
        .is_some_and(|sdk_id| ENDPOINT_BASED_AUTH_SERVICES.contains(&sdk_id))
}

// Marks a client of a service with endpoint-based auth. With the marker set, the default auth
// scheme resolver orders the auth options by the endpoint's `authSchemes`.
#[derive(Clone, Debug)]
pub(crate) struct EndpointBasedAuth;

impl Storable for EndpointBasedAuth {
    type Storer = StoreReplace<Self>;
}

// Resolves the endpoint of the call, and returns the auth scheme options in the endpoint's
// order. The schemes that the endpoint's `authSchemes` lists come first, in that order. The
// modeled schemes that the endpoint doesn't list come after them, in the model's order. A listed
// scheme keeps the properties of its modeled option.
//
// This is a copy of `resolve_endpoint_based_auth_scheme_options` in `aws-inlineable`, which
// generated clients use. `aws-inlineable` is not published.
pub(crate) async fn endpoint_based_auth_options(
    modeled: Vec<AuthSchemeOption>,
    cfg: &ConfigBag,
    runtime_components: &RuntimeComponents,
) -> Result<Vec<AuthSchemeOption>, BoxError> {
    let params = cfg
        .load::<EndpointResolverParams>()
        .ok_or("the endpoint resolver params of the call are not set")?;
    let endpoint = runtime_components
        .endpoint_resolver()
        .resolve_endpoint(params)
        .await?;
    let typed = endpoint.auth_schemes();
    let listed: Vec<AuthSchemeId> = if !typed.is_empty() {
        typed
            .iter()
            .map(|scheme| AuthSchemeId::from(Cow::Owned(scheme.name().to_owned())))
            .collect()
    } else {
        match endpoint.properties().get("authSchemes") {
            Some(Document::Array(schemes)) => schemes
                .iter()
                .filter_map(|scheme| scheme.as_object()?.get("name")?.as_string())
                .map(|name| AuthSchemeId::from(Cow::Owned(name.to_owned())))
                .collect(),
            _ => Vec::new(),
        }
    };
    Ok(merge_auth_scheme_options(&modeled, listed))
}

fn merge_auth_scheme_options(
    modeled: &[AuthSchemeOption],
    listed: Vec<AuthSchemeId>,
) -> Vec<AuthSchemeOption> {
    let mut options: Vec<AuthSchemeOption> = listed
        .iter()
        .map(|id| {
            let mut builder = AuthSchemeOption::builder().scheme_id(id.clone());
            builder.set_properties(
                modeled
                    .iter()
                    .find(|option| option.scheme_id() == id)
                    .and_then(|option| option.properties()),
            );
            builder.build().expect("the scheme ID is set")
        })
        .collect();
    options.extend(
        modeled
            .iter()
            .filter(|option| !listed.contains(option.scheme_id()))
            .cloned(),
    );
    options
}

// Stores the signing config of an operation that SigV4 or SigV4a may sign. An operation with
// `@unsignedPayload` is signed with no payload hash. An operation with an input event stream is
// signed with the hash of an empty payload, because the request body is the event stream and each
// event signs itself.
pub(crate) fn store_operation_auth(
    operation: &OperationView<'_>,
    auth_schemes: &[AuthSchemeId],
    layer: &mut Layer,
) {
    let signs = auth_schemes
        .iter()
        .any(|id| *id == aws_runtime::auth::sigv4::SCHEME_ID || id.inner() == SIGV4A.name());
    if !signs {
        return;
    }
    let unsigned_payload = operation.has_trait(&UNSIGNED_PAYLOAD);
    let input_event_stream = operation.input_shape().members().iter().any(|member| {
        let target = member.target_shape();
        target.shape_type() == ShapeType::Union && target.has_trait(&STREAMING)
    });
    let mut signing_options = SigningOptions::default();
    signing_options.content_sha256_header = unsigned_payload;
    signing_options.payload_override = if unsigned_payload {
        Some(PayloadSigningOverride::unsigned_payload().to_signable_body())
    } else if input_event_stream {
        Some(
            PayloadSigningOverride::Precomputed(EMPTY_PAYLOAD_SHA256.to_owned()).to_signable_body(),
        )
    } else {
        None
    };
    layer.store_put(SigV4OperationSigningConfig {
        signing_options,
        ..Default::default()
    });
}

#[cfg(test)]
mod tests {
    use crate::config::{BehaviorVersion, Config, Region};
    use crate::DynamicClient;
    use aws_credential_types::provider::SharedCredentialsProvider;
    use aws_credential_types::Credentials;
    use aws_smithy_async::time::StaticTimeSource;
    use aws_smithy_http_client::test_util::infallible_client_fn;
    use aws_smithy_lang::ShapeId;
    use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
    use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
    use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
    use aws_smithy_types::body::SdkBody;
    use http::HeaderMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, UNIX_EPOCH};

    // The headers of each request a test client sent, in order.
    type Sent = Arc<Mutex<Vec<HeaderMap>>>;

    // Returns a client for `service` of the SigV4 test model, with `config` layered over the test
    // config. The test config signs with test credentials in `us-west-2`, on 2024-01-01.
    fn test_client(service: &str, config: crate::config::Builder) -> (DynamicClient, Sent) {
        let sent = Sent::default();
        let seen = sent.clone();
        let http_client = infallible_client_fn(move |request| {
            seen.lock().unwrap().push(request.headers().clone());
            http::Response::builder()
                .status(200)
                .body(SdkBody::from("{}"))
                .unwrap()
        });
        // TODO(dynamic-client): Remove this plugin once the endpoint comes from the model.
        let endpoint = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://example.com"),
            )),
        );
        let client = DynamicClient::builder()
            .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/sigv4.json"))
            .service(ShapeId::new(service).unwrap())
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .time_source(StaticTimeSource::new(
                        UNIX_EPOCH + Duration::from_secs(1_704_067_200),
                    ))
                    .region(Region::new("us-west-2"))
                    .credentials_provider(Credentials::for_tests())
                    .runtime_plugin(endpoint),
            )
            .config(config)
            .build()
            .unwrap();
        (client, sent)
    }

    const SIGNED: &str = "smithy.example#Signed";

    fn header(sent: &Sent, index: usize, name: &str) -> Option<String> {
        sent.lock().unwrap()[index]
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn sigv4_signs_with_the_signing_name_and_the_region() {
        let (client, sent) = test_client(SIGNED, Config::builder());
        client.call("GetThing").send().await.unwrap();
        let authorization = header(&sent, 0, "authorization").unwrap();
        assert!(authorization.starts_with(
            "AWS4-HMAC-SHA256 Credential=ANOTREAL/20240101/us-west-2/gizmo/aws4_request"
        ));
        assert_eq!(None, header(&sent, 0, "x-amz-content-sha256"));
    }

    #[tokio::test]
    async fn sigv4_signs_an_unsigned_payload_operation_with_no_payload_hash() {
        let (client, sent) = test_client(SIGNED, Config::builder());
        client.call("PutThing").send().await.unwrap();
        assert_eq!(
            Some("UNSIGNED-PAYLOAD".to_owned()),
            header(&sent, 0, "x-amz-content-sha256")
        );
    }

    #[tokio::test]
    async fn a_per_call_region_is_the_signing_region_of_that_call() {
        let (client, sent) = test_client(SIGNED, Config::builder());
        client
            .call("GetThing")
            .config_override(Config::builder().region(Region::new("eu-west-1")))
            .send()
            .await
            .unwrap();
        client.call("GetThing").send().await.unwrap();
        let scope = |index| {
            let authorization = header(&sent, index, "authorization").unwrap();
            authorization.split('/').nth(2).unwrap().to_owned()
        };
        assert_eq!("eu-west-1", scope(0));
        assert_eq!("us-west-2", scope(1));
    }

    #[tokio::test]
    async fn the_last_identity_resolver_or_credentials_provider_for_sigv4_wins() {
        let other = || {
            SharedCredentialsProvider::new(Credentials::new("OTHER", "secret", None, None, "test"))
        };
        // The test config sets the credentials provider first, so the resolver set later wins.
        let (client, sent) = test_client(
            SIGNED,
            Config::builder().identity_resolver(aws_runtime::auth::sigv4::SCHEME_ID, other()),
        );
        // A credentials provider set after the resolver wins.
        let (later_client, later_sent) = test_client(
            SIGNED,
            Config::builder()
                .identity_resolver(aws_runtime::auth::sigv4::SCHEME_ID, other())
                .credentials_provider(Credentials::for_tests()),
        );
        client.call("GetThing").send().await.unwrap();
        later_client.call("GetThing").send().await.unwrap();
        let access_key = |sent: &Sent| {
            let authorization = header(sent, 0, "authorization").unwrap();
            authorization.split(['=', '/']).nth(1).unwrap().to_owned()
        };
        assert_eq!("OTHER", access_key(&sent));
        assert_eq!("ANOTREAL", access_key(&later_sent));
    }

    #[tokio::test]
    async fn sigv4a_signs_for_the_region_by_default() {
        let (client, sent) = test_client("smithy.example#SignedA", Config::builder());
        client.call("GetThing").send().await.unwrap();
        let authorization = header(&sent, 0, "authorization").unwrap();
        assert!(authorization
            .starts_with("AWS4-ECDSA-P256-SHA256 Credential=ANOTREAL/20240101/gizmo/aws4_request"));
        assert_eq!(
            Some("us-west-2".to_owned()),
            header(&sent, 0, "x-amz-region-set")
        );
    }

    #[tokio::test]
    async fn sigv4a_signs_for_the_signing_region_set_of_an_sdk_config() {
        let sdk_config = aws_types::SdkConfig::builder()
            .sigv4a_signing_region_set("*")
            .build();
        let (client, sent) = test_client(
            "smithy.example#SignedA",
            crate::config::Builder::from(&sdk_config),
        );
        client.call("GetThing").send().await.unwrap();
        assert_eq!(Some("*".to_owned()), header(&sent, 0, "x-amz-region-set"));
    }

    #[tokio::test]
    async fn sigv4_signs_a_call_to_an_aws_model_that_does_not_define_the_sigv4_trait() {
        let sent = Sent::default();
        let seen = sent.clone();
        let http_client = infallible_client_fn(move |request| {
            seen.lock().unwrap().push(request.headers().clone());
            http::Response::builder()
                .status(200)
                .body(SdkBody::from("{}"))
                .unwrap()
        });
        let endpoint = StaticRuntimePlugin::new().with_runtime_components(
            RuntimeComponentsBuilder::new("TestEndpoint").with_endpoint_resolver(Some(
                StaticUriEndpointResolver::uri("https://example.com"),
            )),
        );
        let client = DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/models/aws-auth-undefined.json"),
            )
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .region(Region::new("us-west-2"))
                    .credentials_provider(Credentials::for_tests())
                    .runtime_plugin(endpoint),
            )
            .build()
            .unwrap();
        client.call("GetThing").send().await.unwrap();
        let authorization = header(&sent, 0, "authorization");
        assert!(
            authorization
                .as_deref()
                .is_some_and(|value| value.starts_with("AWS4-HMAC-SHA256 Credential=ANOTREAL/")),
            "the request was sent with authorization {authorization:?}"
        );
    }

    // Returns a client for `service` of the endpoint-based auth test model. Its endpoint comes
    // from the model's rules, and the test config signs with test credentials in `us-west-2`.
    fn endpoint_auth_client(
        service: &str,
        config: crate::config::Builder,
    ) -> (DynamicClient, Sent) {
        let sent = Sent::default();
        let seen = sent.clone();
        let http_client = infallible_client_fn(move |request| {
            seen.lock().unwrap().push(request.headers().clone());
            http::Response::builder()
                .status(200)
                .body(SdkBody::from("{}"))
                .unwrap()
        });
        let client = DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/endpoint-auth.json"),
            )
            .service(ShapeId::new(service).unwrap())
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(http_client)
                    .region(Region::new("us-west-2"))
                    .credentials_provider(Credentials::for_tests()),
            )
            .config(config)
            .build()
            .unwrap();
        (client, sent)
    }

    fn signed_with(sent: &Sent) -> Option<String> {
        header(sent, 0, "authorization")
            .and_then(|value| value.split(' ').next().map(str::to_owned))
    }

    #[tokio::test]
    async fn an_endpoint_based_auth_service_signs_with_the_first_endpoint_scheme() {
        let (client, sent) =
            endpoint_auth_client("smithy.example#EndpointBased", Config::builder());
        client.call("GetThing").send().await.unwrap();
        assert_eq!(
            Some("AWS4-ECDSA-P256-SHA256".to_owned()),
            signed_with(&sent)
        );
        assert_eq!(Some("*".to_owned()), header(&sent, 0, "x-amz-region-set"));
    }

    #[tokio::test]
    async fn another_service_with_the_same_rules_signs_with_the_modeled_scheme() {
        let (client, sent) =
            endpoint_auth_client("smithy.example#NotEndpointBased", Config::builder());
        client.call("GetThing").send().await.unwrap();
        assert_eq!(Some("AWS4-HMAC-SHA256".to_owned()), signed_with(&sent));
    }

    #[tokio::test]
    async fn an_endpoint_that_lists_only_sigv4_keeps_sigv4() {
        let (client, sent) =
            endpoint_auth_client("smithy.example#EndpointBasedSigV4", Config::builder());
        client.call("GetThing").send().await.unwrap();
        assert_eq!(Some("AWS4-HMAC-SHA256".to_owned()), signed_with(&sent));
    }

    #[tokio::test]
    async fn a_custom_auth_scheme_resolver_skips_the_endpoint_order() {
        use aws_smithy_runtime_api::client::auth::static_resolver::StaticAuthSchemeOptionResolver;
        let resolver =
            StaticAuthSchemeOptionResolver::new(vec![aws_runtime::auth::sigv4::SCHEME_ID]);
        let (client, sent) = endpoint_auth_client(
            "smithy.example#EndpointBased",
            Config::builder().auth_scheme_resolver(resolver),
        );
        client.call("GetThing").send().await.unwrap();
        assert_eq!(Some("AWS4-HMAC-SHA256".to_owned()), signed_with(&sent));
    }

    #[test]
    fn an_endpoint_based_auth_service_gets_sigv4a_last() {
        let (client, _) = endpoint_auth_client("smithy.example#EndpointBased", Config::builder());
        let model = client.state.schemas.model();
        let operation = model
            .get_shape(&ShapeId::new("smithy.example#GetThing").unwrap())
            .and_then(|shape| shape.as_shape())
            .and_then(|shape| shape.as_operation())
            .unwrap();
        let params = crate::auth::params(model, &client.service_view(), &operation);
        assert_eq!(
            vec![
                aws_runtime::auth::sigv4::SCHEME_ID,
                aws_runtime::auth::sigv4a::SCHEME_ID
            ],
            params.auth_schemes()
        );
    }

    mod merge {
        use super::super::merge_auth_scheme_options;
        use aws_runtime::auth::PayloadSigningOverride;
        use aws_smithy_runtime_api::client::auth::{AuthSchemeId, AuthSchemeOption};
        use aws_smithy_types::config_bag::Layer;

        fn ids<const N: usize>(names: [&'static str; N]) -> Vec<AuthSchemeId> {
            names.into_iter().map(AuthSchemeId::from).collect()
        }

        fn options<const N: usize>(names: [&'static str; N]) -> Vec<AuthSchemeOption> {
            names
                .into_iter()
                .map(|name| AuthSchemeOption::from(AuthSchemeId::from(name)))
                .collect()
        }

        #[test]
        fn the_endpoint_schemes_come_first_in_the_endpoint_order() {
            let merged = merge_auth_scheme_options(
                &options(["schemeA", "schemeX", "schemeB", "schemeY"]),
                ids(["schemeY", "schemeX"]),
            );
            assert_eq!(
                vec!["schemeY", "schemeX", "schemeA", "schemeB"],
                merged
                    .iter()
                    .map(|option| option.scheme_id().inner())
                    .collect::<Vec<_>>()
            );
        }

        #[test]
        fn a_listed_scheme_keeps_its_modeled_properties() {
            let mut modeled = options(["schemeA"]);
            let mut layer = Layer::new("TestAuthSchemeProperties");
            layer.store_put(PayloadSigningOverride::unsigned_payload());
            modeled.push(
                AuthSchemeOption::builder()
                    .scheme_id(AuthSchemeId::new("schemeY"))
                    .properties(layer.freeze())
                    .build()
                    .unwrap(),
            );
            let merged = merge_auth_scheme_options(&modeled, ids(["schemeY"]));
            assert_eq!("schemeY", merged[0].scheme_id().inner());
            assert!(merged[0]
                .properties()
                .is_some_and(|properties| properties.load::<PayloadSigningOverride>().is_some()));
        }
    }
}
