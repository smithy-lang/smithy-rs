/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::client_with;
use crate::config::Config;
use aws_smithy_http_client::test_util::capture_request;
use aws_smithy_types::DocumentV2;

// Returns the 111-byte request body that `upload` sends.
fn upload_body() -> String {
    format!(r#"{{"data":"{}"}}"#, "a".repeat(100))
}

// `Sent` holds the `Content-Encoding` header and the body of a request.
#[derive(Debug, PartialEq)]
struct Sent {
    encoding: Option<String>,
    body: Vec<u8>,
}

impl Sent {
    fn plain() -> Self {
        Self {
            encoding: None,
            body: upload_body().into_bytes(),
        }
    }

    fn is_gzip(&self) -> bool {
        self.encoding.as_deref() == Some("gzip") && self.body.starts_with(&[0x1f, 0x8b])
    }
}

// Calls `operation` with the `upload_body` input, on a client with `config` layered over the
// test config, and `config_override` for the call. Returns the request the client sent.
async fn upload(
    operation: &str,
    config: crate::config::Builder,
    config_override: crate::config::Builder,
) -> Sent {
    let (http_client, request) = capture_request(None);
    let client = client_with(Config::builder().http_client(http_client).merge(config));
    let input =
        DocumentV2::Object([("data".to_owned(), DocumentV2::String("a".repeat(100)))].into());
    client
        .call(operation)
        .input(input)
        .config_override(config_override)
        .send()
        .await
        .unwrap();
    let request = request.expect_request();
    let body = request.body().bytes().unwrap().to_vec();
    let length = request.headers().get("content-length").map(str::to_owned);
    assert_eq!(Some(body.len().to_string()), length);
    Sent {
        encoding: request.headers().get("content-encoding").map(str::to_owned),
        body,
    }
}

fn min_size(bytes: u32) -> crate::config::Builder {
    use crate::config::RequestMinCompressionSizeBytes;
    Config::builder().put(RequestMinCompressionSizeBytes::new(bytes).unwrap())
}

#[tokio::test]
async fn a_body_of_at_least_the_minimum_size_is_gzipped() {
    let sent = upload("UploadSprocket", min_size(111), Config::builder()).await;
    assert!(sent.is_gzip(), "{sent:?}");
}

#[tokio::test]
async fn a_body_below_the_minimum_size_is_sent_as_is() {
    let sent = upload("UploadSprocket", min_size(112), Config::builder()).await;
    assert_eq!(Sent::plain(), sent);
}

#[tokio::test]
async fn the_default_minimum_size_is_10240_bytes() {
    let sent = upload("UploadSprocket", Config::builder(), Config::builder()).await;
    assert_eq!(Sent::plain(), sent);
}

#[tokio::test]
async fn disabled_request_compression_sends_the_body_as_is() {
    use crate::config::DisableRequestCompression;
    let config = min_size(0).put(DisableRequestCompression(true));
    let sent = upload("UploadSprocket", config, Config::builder()).await;
    assert_eq!(Sent::plain(), sent);
}

#[tokio::test]
async fn per_call_request_compression_keys_win_over_the_client_keys() {
    use crate::config::DisableRequestCompression;
    let config = min_size(112).put(DisableRequestCompression(true));
    let config_override = min_size(0).put(DisableRequestCompression(false));
    let sent = upload("UploadSprocket", config, config_override).await;
    assert!(sent.is_gzip(), "{sent:?}");
}

#[tokio::test]
async fn an_operation_without_gzip_in_its_encodings_sends_the_body_as_is() {
    let sent = upload("UploadZstdSprocket", min_size(0), Config::builder()).await;
    assert_eq!(Sent::plain(), sent);
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn sdk_config_sets_the_request_compression_keys() {
    let sdk_config = |disable| {
        let sdk_config = aws_types::SdkConfig::builder()
            .disable_request_compression(disable)
            .request_min_compression_size_bytes(0)
            .build();
        crate::config::Builder::from(&sdk_config)
    };
    let sent = upload("UploadSprocket", sdk_config(false), Config::builder()).await;
    assert!(sent.is_gzip(), "{sent:?}");
    let sent = upload("UploadSprocket", sdk_config(true), Config::builder()).await;
    assert_eq!(Sent::plain(), sent);
}

#[cfg(feature = "aws")]
#[tokio::test]
async fn an_invalid_sdk_config_minimum_fails_only_calls_with_request_compression() {
    use aws_smithy_runtime_api::client::result::SdkError;
    let sdk_config = aws_types::SdkConfig::builder()
        .disable_request_compression(true)
        .request_min_compression_size_bytes(10_485_761)
        .build();
    let client = client_with(crate::config::Builder::from(&sdk_config));
    let error = client.call("UploadSprocket").send().await.unwrap_err();
    assert!(
        matches!(error, SdkError::ConstructionFailure(_)),
        "{error:?}"
    );
    client.call("CreateSprocket").send().await.unwrap();
}
