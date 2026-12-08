/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::client_with;
use crate::config::{BehaviorVersion, Config};
use crate::DynamicClient;
use aws_smithy_async::test_util::instant_time_and_sleep;
use aws_smithy_http_client::test_util::infallible_client_fn;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::{
    context::BeforeSerializationInterceptorContextRef, Intercept,
};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::config_bag::ConfigBag;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

// Returns a client for `service` in the endpoints test model, with `config` layered over the
// test config, and the headers of each request it sends. `respond` returns the response to
// each request, given the number of earlier requests.
fn headers_client(
    service: &str,
    config: crate::config::Builder,
    respond: fn(usize) -> http_1x::Response<SdkBody>,
) -> (DynamicClient, Arc<Mutex<Vec<http_1x::HeaderMap>>>) {
    let headers = Arc::new(Mutex::new(Vec::new()));
    let seen = headers.clone();
    let http_client = infallible_client_fn(move |request| {
        let mut seen = seen.lock().unwrap();
        let response = respond(seen.len());
        seen.push(request.headers().clone());
        response
    });
    let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/endpoints.json"))
        .service(aws_smithy_lang::ShapeId::new(service).unwrap())
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .sleep_impl(sleep),
        )
        .config(config)
        .build()
        .unwrap();
    (client, headers)
}

fn ok(_: usize) -> http_1x::Response<SdkBody> {
    http_1x::Response::builder()
        .status(200)
        .body(SdkBody::from("{}"))
        .unwrap()
}

// Returns the `name` header of each request in `headers`.
fn header(headers: &Mutex<Vec<http_1x::HeaderMap>>, name: &str) -> Vec<Option<String>> {
    headers
        .lock()
        .unwrap()
        .iter()
        .map(|headers| Some(headers.get(name)?.to_str().ok()?.to_owned()))
        .collect()
}

// `InterceptorNames` is an interceptor that records the names of the interceptors of each
// call.
#[derive(Debug, Default)]
struct InterceptorNames {
    seen: Arc<Mutex<Vec<&'static str>>>,
}

impl Intercept for InterceptorNames {
    fn name(&self) -> &'static str {
        "InterceptorNames"
    }

    fn read_before_serialization(
        &self,
        _context: &BeforeSerializationInterceptorContextRef<'_>,
        runtime_components: &RuntimeComponents,
        _cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let mut seen = self.seen.lock().unwrap();
        seen.extend(runtime_components.interceptors().map(|i| i.name()));
        Ok(())
    }
}

#[tokio::test]
async fn a_config_interceptor_runs_after_the_service_interceptors() {
    let names = InterceptorNames::default();
    let seen = names.seen.clone();
    let client = client_with(Config::builder().interceptor(names));
    client.call("CreateSprocket").send().await.unwrap();
    let seen = seen.lock().unwrap();
    let position = |name| seen.iter().position(|seen| *seen == name).unwrap();
    assert!(
        position("ConnectionPoisoningInterceptor") < position("InterceptorNames"),
        "{seen:?}"
    );
}

const AWS_SDK_INTERCEPTORS: [&str; 5] = [
    "ServiceClockSkewInterceptor",
    "RequestInfoInterceptor",
    "UserAgentInterceptor",
    "InvocationIdInterceptor",
    "RecursionDetectionInterceptor",
];

// Returns the names of the AWS SDK interceptors that a call to `service` runs, in order.
async fn aws_sdk_interceptors(service: &str) -> Vec<&'static str> {
    let names = InterceptorNames::default();
    let seen = names.seen.clone();
    let (client, _) = headers_client(service, Config::builder().interceptor(names), ok);
    client.call("GetGauge").send().await.unwrap();
    let seen = seen.lock().unwrap();
    seen.iter()
        .copied()
        .filter(|name| AWS_SDK_INTERCEPTORS.contains(name))
        .collect()
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn an_aws_service_runs_the_aws_sdk_interceptors_in_generated_order() {
    assert_eq!(
        AWS_SDK_INTERCEPTORS.to_vec(),
        aws_sdk_interceptors("smithy.example#CustomEndpoint").await
    );
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn a_config_interceptor_runs_after_the_aws_sdk_interceptors() {
    let names = InterceptorNames::default();
    let seen = names.seen.clone();
    let config = Config::builder().interceptor(names);
    let (client, _) = headers_client("smithy.example#CustomEndpoint", config, ok);
    client.call("GetGauge").send().await.unwrap();
    let seen = seen.lock().unwrap();
    let position = |name| seen.iter().position(|seen| *seen == name).unwrap();
    assert!(
        position("RecursionDetectionInterceptor") < position("InterceptorNames"),
        "{seen:?}"
    );
}

#[tokio::test]
async fn a_service_that_is_not_an_aws_service_runs_no_aws_sdk_interceptor() {
    assert!(aws_sdk_interceptors("smithy.example#Gauges")
        .await
        .is_empty());
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn the_user_agent_has_the_service_the_app_name_and_the_framework_metadata() {
    use crate::config::{AppName, FrameworkMetadata};
    let config = Config::builder()
        .app_name(AppName::new("my-app").unwrap())
        .framework_metadata(FrameworkMetadata::new("my-lib", Some("1.0")).unwrap());
    let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
    client.call("GetGauge").send().await.unwrap();
    let user_agent = header(&headers, "x-amz-user-agent").remove(0).unwrap();
    let api = format!("api/customendpoint/{}", env!("CARGO_PKG_VERSION"));
    for part in [api.as_str(), "app/my-app", "lib/my-lib/1.0"] {
        assert!(user_agent.contains(part), "{part} in {user_agent}");
    }
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn sdk_config_sets_the_app_name_and_the_framework_metadata() {
    let sdk_config = aws_types::SdkConfig::builder()
        .app_name(aws_types::app_name::AppName::new("my-app").unwrap())
        .framework_metadata(
            aws_types::sdk_ua_metadata::FrameworkMetadata::new("my-lib", Some("1.0")).unwrap(),
        )
        .build();
    let config = crate::config::Builder::from(&sdk_config);
    let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
    client.call("GetGauge").send().await.unwrap();
    let user_agent = header(&headers, "x-amz-user-agent").remove(0).unwrap();
    for part in ["app/my-app", "lib/my-lib/1.0"] {
        assert!(user_agent.contains(part), "{part} in {user_agent}");
    }
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn the_user_agent_has_the_gzip_metric_of_a_compressed_call() {
    use crate::config::RequestMinCompressionSizeBytes;
    use aws_smithy_types::DocumentV2;
    let config = Config::builder().put(RequestMinCompressionSizeBytes::new(0).unwrap());
    let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
    let input = DocumentV2::Object([("data".to_owned(), DocumentV2::String("a".into()))].into());
    client
        .call("UploadGauge")
        .input(input)
        .send()
        .await
        .unwrap();
    let user_agent = header(&headers, "x-amz-user-agent").remove(0).unwrap();
    let metrics = user_agent
        .split(' ')
        .find_map(|part| part.strip_prefix("m/"))
        .unwrap_or_default();
    assert!(metrics.split(',').any(|code| code == "L"), "{user_agent}");
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn the_invocation_id_comes_from_the_invocation_id_generator() {
    use aws_runtime::invocation_id::{InvocationId, InvocationIdGenerator};

    #[derive(Debug)]
    struct FixedInvocationId;

    impl InvocationIdGenerator for FixedInvocationId {
        fn generate(&self) -> Result<Option<InvocationId>, BoxError> {
            Ok(Some(InvocationId::new("fixed".into())))
        }
    }

    let config = Config::builder().invocation_id_generator(FixedInvocationId);
    let (client, headers) = headers_client("smithy.example#CustomEndpoint", config, ok);
    client.call("GetGauge").send().await.unwrap();
    assert_eq!(
        vec![Some("fixed".to_owned())],
        header(&headers, "amz-sdk-invocation-id")
    );
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn the_request_info_header_counts_the_attempts() {
    fn unavailable_once(attempt: usize) -> http_1x::Response<SdkBody> {
        match attempt {
            0 => http_1x::Response::builder()
                .status(503)
                .body(SdkBody::from("{}"))
                .unwrap(),
            _ => ok(attempt),
        }
    }
    let (client, headers) = headers_client(
        "smithy.example#CustomEndpoint",
        Config::builder(),
        unavailable_once,
    );
    client.call("GetGauge").send().await.unwrap();
    let request_info: Vec<String> = header(&headers, "amz-sdk-request")
        .into_iter()
        .map(Option::unwrap)
        .collect();
    assert_eq!(2, request_info.len());
    assert!(
        request_info[0].starts_with("attempt=1; max=3"),
        "{request_info:?}"
    );
    assert!(
        request_info[1].starts_with("attempt=2; max=3"),
        "{request_info:?}"
    );
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn a_clock_skew_error_is_retried() {
    fn skewed_once(attempt: usize) -> http_1x::Response<SdkBody> {
        match attempt {
            0 => http_1x::Response::builder()
                .status(400)
                .header("date", "Thu, 01 Jan 2015 00:00:00 GMT")
                .body(SdkBody::from(r#"{"__type":"RequestTimeTooSkewed"}"#))
                .unwrap(),
            _ => ok(attempt),
        }
    }
    let (client, headers) = headers_client(
        "smithy.example#CustomEndpoint",
        Config::builder(),
        skewed_once,
    );
    client.call("GetGauge").send().await.unwrap();
    assert_eq!(2, headers.lock().unwrap().len());
}

#[tokio::test]
async fn a_service_that_is_not_an_aws_service_sends_no_aws_sdk_headers() {
    let (client, headers) = headers_client("smithy.example#Gauges", Config::builder(), ok);
    client.call("GetGauge").send().await.unwrap();
    for name in [
        "x-amz-user-agent",
        "amz-sdk-invocation-id",
        "amz-sdk-request",
    ] {
        assert_eq!(vec![None], header(&headers, name), "{name}");
    }
}
