/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::config::{
    BehaviorVersion, Config, RequestChecksumCalculation, ResponseChecksumValidation, RetryConfig,
};
use crate::DynamicClient;
use aws_smithy_async::test_util::instant_time_and_sleep;
use aws_smithy_http_client::test_util::{capture_request, infallible_client_fn};
use aws_smithy_runtime::client::orchestrator::endpoints::StaticUriEndpointResolver;
use aws_smithy_runtime_api::client::http::{
    http_client_fn, HttpConnector, HttpConnectorFuture, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::DocumentV2;
use http_body_util::BodyExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

// The CRC32 of `{"data":"abc"}`, the body of each call, in base64.
const BODY_CRC32: &str = "orTF/A==";

// The CRC32 of `hello`, in base64.
const HELLO_CRC32: &str = "NhCmhg==";

// The MD5 of `{"data":"abc"}`, in base64.
const REQUIRED_BODY_MD5: &str = "pWQVniW9bcLOIQH0/EzMhg==";

// Returns a client of the checksums test model, with `config` layered over the test config.
fn client(
    http_client: impl aws_smithy_runtime_api::client::http::HttpClient + 'static,
    config: crate::config::Builder,
) -> DynamicClient {
    let endpoint = StaticRuntimePlugin::new().with_runtime_components(
        RuntimeComponentsBuilder::new("TestEndpoint")
            .with_endpoint_resolver(Some(StaticUriEndpointResolver::uri("https://example.com"))),
    );
    DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/checksums.json"))
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .runtime_plugin(endpoint),
        )
        .config(config)
        .build()
        .unwrap()
}

// Calls `operation` of the checksums test model with `members` and a `data` member, on a client
// with `config` layered over the test config. Returns the request the client sent.
async fn put(
    operation: &str,
    members: &[(&str, &str)],
    config: crate::config::Builder,
) -> HttpRequest {
    let (http_client, request) = capture_request(None);
    let endpoint = StaticRuntimePlugin::new().with_runtime_components(
        RuntimeComponentsBuilder::new("TestEndpoint")
            .with_endpoint_resolver(Some(StaticUriEndpointResolver::uri("https://example.com"))),
    );
    let client = DynamicClient::builder()
        .model_file(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/checksums.json"))
        .config(
            Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .http_client(http_client)
                .runtime_plugin(endpoint),
        )
        .config(config)
        .build()
        .unwrap();
    let mut input: Vec<(String, DocumentV2)> = members
        .iter()
        .map(|(name, value)| ((*name).to_owned(), DocumentV2::String((*value).to_owned())))
        .collect();
    input.push(("data".to_owned(), DocumentV2::String("abc".to_owned())));
    let _ = client
        .call(operation)
        .input(DocumentV2::Object(input.into_iter().collect()))
        .send()
        .await;
    request.expect_request()
}

#[tokio::test]
async fn a_call_with_no_algorithm_sends_a_crc32_checksum() {
    let request = put("PutWidget", &[], Config::builder()).await;
    let headers = request.headers();
    assert_eq!(Some("CRC32"), headers.get("x-amz-sdk-checksum-algorithm"));
    assert_eq!(Some(BODY_CRC32), headers.get("x-amz-checksum-crc32"));
    assert!(headers.get("content-md5").is_none());
}

#[tokio::test]
async fn a_required_checksum_sends_content_md5() {
    let request = put("PutRequiredWidget", &[], Config::builder()).await;
    assert_eq!(
        Some(REQUIRED_BODY_MD5),
        request.headers().get("content-md5")
    );
}

#[tokio::test]
async fn the_input_algorithm_member_picks_the_algorithm() {
    let request = put(
        "PutWidget",
        &[("ChecksumAlgorithm", "SHA256")],
        Config::builder(),
    )
    .await;
    let headers = request.headers();
    assert!(headers.get("x-amz-checksum-sha256").is_some());
    assert!(headers.get("x-amz-checksum-crc32").is_none());
}

#[tokio::test]
async fn when_required_skips_an_operation_that_does_not_require_a_checksum() {
    let config = Config::builder().put(RequestChecksumCalculation::WhenRequired);
    let request = put("PutOptionalWidget", &[], config).await;
    let headers = request.headers();
    assert!(headers.get("x-amz-sdk-checksum-algorithm").is_none());
    assert!(headers.get("x-amz-checksum-crc32").is_none());
}

#[tokio::test]
async fn when_required_still_sends_a_required_checksum() {
    let config = Config::builder().put(RequestChecksumCalculation::WhenRequired);
    let request = put("PutWidget", &[], config).await;
    assert_eq!(
        Some(BODY_CRC32),
        request.headers().get("x-amz-checksum-crc32")
    );
}

#[tokio::test]
async fn a_checksum_set_by_the_call_is_kept() {
    let request = put("PutWidget", &[("Checksum", "AAAAAA==")], Config::builder()).await;
    assert_eq!(
        Some("AAAAAA=="),
        request.headers().get("x-amz-checksum-crc32")
    );
}

#[tokio::test]
async fn sdk_config_sets_the_request_checksum_calculation() {
    let sdk_config = aws_types::SdkConfig::builder()
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .build();
    let request = put(
        "PutOptionalWidget",
        &[],
        crate::config::Builder::from(&sdk_config),
    )
    .await;
    assert!(request.headers().get("x-amz-checksum-crc32").is_none());
}

// Returns a streaming body of 5 bytes with a known length.
fn streaming_body() -> ByteStream {
    ByteStream::new(SdkBody::from_body_1_x(http_body_util::Full::new(
        bytes::Bytes::from_static(b"hello"),
    )))
}

#[tokio::test]
async fn a_streaming_body_sends_the_checksum_as_an_aws_chunked_trailer() {
    let (http_client, request) = capture_request(None);
    let _ = client(http_client, Config::builder())
        .call("PutStreamingWidget")
        .payload(streaming_body())
        .send()
        .await;
    let request = request.expect_request();
    let headers = request.headers();
    assert_eq!(Some("aws-chunked"), headers.get("content-encoding"));
    assert_eq!(Some("x-amz-checksum-crc32"), headers.get("x-amz-trailer"));
    assert_eq!(Some("5"), headers.get("x-amz-decoded-content-length"));
    let length: usize = headers.get("content-length").unwrap().parse().unwrap();
    let body = request.into_body().collect().await.unwrap().to_bytes();
    let body = std::str::from_utf8(&body).unwrap();
    assert_eq!(length, body.len());
    let trailer = format!("x-amz-checksum-crc32:{HELLO_CRC32}");
    assert!(body.contains(&trailer), "{body}");
}

#[tokio::test]
async fn a_streaming_body_of_unknown_length_fails_before_it_sends() {
    let (http_client, request) = capture_request(None);
    let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(
        http_body::Frame::data(bytes::Bytes::from_static(b"hello")),
    )]);
    let body = ByteStream::new(SdkBody::from_body_1_x(http_body_util::StreamBody::new(
        stream,
    )));
    let result = client(http_client, Config::builder())
        .call("PutStreamingWidget")
        .payload(body)
        .send()
        .await;
    assert!(result.is_err());
    request.expect_no_request();
}

#[tokio::test]
async fn a_streaming_body_without_a_checksum_is_sent_as_is() {
    let (http_client, request) = capture_request(None);
    let config = Config::builder().put(RequestChecksumCalculation::WhenRequired);
    let _ = client(http_client, config)
        .call("PutStreamingWidget")
        .payload(streaming_body())
        .send()
        .await;
    let request = request.expect_request();
    assert!(request.headers().get("content-encoding").is_none());
    let body = request.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&b"hello"[..], &body[..]);
}

// Records the CRC32 trailer of each request it gets. It answers the first request with a 503 and
// the others with a 200.
#[derive(Debug)]
struct TrailerRecorder(Arc<Mutex<Vec<String>>>);

impl HttpConnector for TrailerRecorder {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let trailers = self.0.clone();
        HttpConnectorFuture::new(async move {
            let body = request.into_body().collect().await.unwrap().to_bytes();
            let body = String::from_utf8(body.to_vec()).unwrap();
            let trailer = body
                .lines()
                .find(|line| line.starts_with("x-amz-checksum-crc32:"))
                .unwrap()
                .to_owned();
            let mut trailers = trailers.lock().unwrap();
            trailers.push(trailer);
            let status = if trailers.len() == 1 { 503 } else { 200 };
            Ok(HttpResponse::new(
                status.try_into().unwrap(),
                SdkBody::from("{}"),
            ))
        })
    }
}

#[tokio::test]
async fn a_retry_sends_the_checksum_of_the_first_attempt() {
    // The body is `hello` until `TrailerRecorder` records the first request, and `jello` after
    // that.
    let trailers = Arc::new(Mutex::new(Vec::new()));
    let sent = trailers.clone();
    let body = SdkBody::retryable(move || {
        let text: &'static [u8] = match sent.lock().unwrap().len() {
            0 => b"hello",
            _ => b"jello",
        };
        SdkBody::from_body_1_x(http_body_util::Full::new(bytes::Bytes::from_static(text)))
    });
    let recorder = trailers.clone();
    let http_client =
        http_client_fn(move |_, _| SharedHttpConnector::new(TrailerRecorder(recorder.clone())));
    let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
    let config = Config::builder()
        .retry_config(RetryConfig::standard().with_max_attempts(2))
        .sleep_impl(sleep);
    client(http_client, config)
        .call("PutStreamingWidget")
        .payload(ByteStream::new(body))
        .send()
        .await
        .unwrap();
    let expected = format!("x-amz-checksum-crc32:{HELLO_CRC32}");
    assert_eq!(vec![expected.clone(), expected], *trailers.lock().unwrap());
}

// Calls `GetWidget` with `members`, on a client with `config` layered over the test config. The
// response body is `hello`, and its CRC32 header is `checksum`. Returns the checksum mode header of
// the request, and whether the response body reads without an error.
async fn get(
    members: &[(&str, &str)],
    config: crate::config::Builder,
    checksum: &'static str,
) -> (Option<String>, bool) {
    let mode = Arc::new(Mutex::new(None));
    let sent = mode.clone();
    let http_client = infallible_client_fn(move |request| {
        *sent.lock().unwrap() = request
            .headers()
            .get("x-amz-checksum-mode")
            .map(|mode| mode.to_str().unwrap().to_owned());
        http::Response::builder()
            .header("x-amz-checksum-crc32", checksum)
            .body(SdkBody::from("hello"))
            .unwrap()
    });
    let input = members
        .iter()
        .map(|(name, value)| ((*name).to_owned(), DocumentV2::String((*value).to_owned())))
        .collect();
    let mut output = client(http_client, config)
        .call("GetWidget")
        .input(DocumentV2::Object(input))
        .send()
        .await
        .unwrap();
    let read = output.take_payload().unwrap().collect().await.is_ok();
    let mode = mode.lock().unwrap().clone();
    (mode, read)
}

#[tokio::test]
async fn a_response_with_a_matching_checksum_reads() {
    let (mode, read) = get(&[], Config::builder(), HELLO_CRC32).await;
    assert_eq!(Some("ENABLED"), mode.as_deref());
    assert!(read);
}

#[tokio::test]
async fn a_response_with_a_wrong_checksum_fails_to_read() {
    let (_, read) = get(&[], Config::builder(), "AAAAAA==").await;
    assert!(!read);
}

#[tokio::test]
async fn when_required_skips_response_validation() {
    let config = Config::builder().put(ResponseChecksumValidation::WhenRequired);
    let (mode, read) = get(&[], config, "AAAAAA==").await;
    assert_eq!(None, mode);
    assert!(read);
}

#[tokio::test]
async fn when_required_still_validates_a_call_that_enables_validation() {
    let config = Config::builder().put(ResponseChecksumValidation::WhenRequired);
    let (mode, read) = get(&[("ChecksumMode", "ENABLED")], config, "AAAAAA==").await;
    assert_eq!(Some("ENABLED"), mode.as_deref());
    assert!(!read);
}

#[tokio::test]
async fn sdk_config_sets_the_response_checksum_validation() {
    let sdk_config = aws_types::SdkConfig::builder()
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    let (mode, _) = get(&[], crate::config::Builder::from(&sdk_config), HELLO_CRC32).await;
    assert_eq!(None, mode);
}
