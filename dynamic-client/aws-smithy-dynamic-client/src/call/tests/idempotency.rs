/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::client_with;
use crate::config::Config;
use aws_smithy_http_client::test_util::infallible_client_fn;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::DocumentV2;
use std::sync::{Arc, Mutex};

// Returns a client for the Sprockets test model with `config` layered over the test config,
// and the body of each request it sends.
fn body_client(config: crate::config::Builder) -> (crate::DynamicClient, Arc<Mutex<Vec<String>>>) {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    let http_client = infallible_client_fn(move |request| {
        let body = request.body().bytes().unwrap_or_default();
        seen.lock()
            .unwrap()
            .push(String::from_utf8_lossy(body).into_owned());
        http_1x::Response::builder()
            .status(200)
            .body(SdkBody::from("{}"))
            .unwrap()
    });
    let client = client_with(Config::builder().http_client(http_client).merge(config));
    (client, bodies)
}

// Returns the `clientToken` of each request body, or `None` for a body without one.
fn tokens(bodies: &Mutex<Vec<String>>) -> Vec<Option<String>> {
    bodies
        .lock()
        .unwrap()
        .iter()
        .map(|body| {
            let (_, rest) = body.split_once(r#""clientToken":""#)?;
            rest.split_once('"').map(|(token, _)| token.to_owned())
        })
        .collect()
}

fn client_token(token: DocumentV2) -> DocumentV2 {
    DocumentV2::Object([("clientToken".to_owned(), token)].into())
}

// Whether `token` has the form of a version 4 UUID.
fn is_uuid_v4(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() == 36
        && bytes[14] == b'4'
        && token.char_indices().all(|(index, c)| match index {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[tokio::test]
async fn an_unset_or_null_idempotency_token_gets_a_new_uuid() {
    let (client, bodies) = body_client(Config::builder());
    client.call("StartSprocket").send().await.unwrap();
    client
        .call("StartSprocket")
        .input(client_token(DocumentV2::Null))
        .send()
        .await
        .unwrap();
    let tokens: Vec<String> = tokens(&bodies).into_iter().flatten().collect();
    assert_eq!(2, tokens.len());
    assert!(tokens.iter().all(|token| is_uuid_v4(token)), "{tokens:?}");
    assert_ne!(tokens[0], tokens[1]);
}

#[tokio::test]
async fn a_set_idempotency_token_is_kept() {
    let (client, bodies) = body_client(Config::builder());
    for token in ["abcd", ""] {
        client
            .call("StartSprocket")
            .input(client_token(DocumentV2::String(token.to_owned())))
            .send()
            .await
            .unwrap();
    }
    assert_eq!(
        vec![Some("abcd".to_owned()), Some(String::new())],
        tokens(&bodies)
    );
}

#[tokio::test]
async fn an_operation_without_an_idempotency_token_member_gets_no_token() {
    let (client, bodies) = body_client(Config::builder());
    client.call("CreateSprocket").send().await.unwrap();
    assert_eq!(vec!["{}".to_owned()], *bodies.lock().unwrap());
}

#[tokio::test]
async fn a_fixed_idempotency_token_provider_gives_its_token() {
    use crate::config::IdempotencyTokenProvider;
    let config = Config::builder().put(IdempotencyTokenProvider::fixed("abcd"));
    let (client, bodies) = body_client(config);
    client.call("StartSprocket").send().await.unwrap();
    assert_eq!(vec![Some("abcd".to_owned())], tokens(&bodies));
}

#[tokio::test]
async fn a_seeded_idempotency_token_provider_repeats_its_tokens_across_calls() {
    use crate::config::IdempotencyTokenProvider;
    let run = || async {
        let config = Config::builder().put(IdempotencyTokenProvider::with_seed(42));
        let (client, bodies) = body_client(config);
        for _ in 0..2 {
            client.call("StartSprocket").send().await.unwrap();
        }
        tokens(&bodies)
    };
    let first = run().await;
    assert_eq!(first, run().await);
    assert_ne!(first[0], first[1]);
}

#[tokio::test]
async fn a_reused_per_call_config_with_a_seeded_provider_gives_each_call_a_new_token() {
    use crate::config::IdempotencyTokenProvider;
    let (client, bodies) = body_client(Config::builder());
    let config_override = Config::builder().put(IdempotencyTokenProvider::with_seed(42));
    for _ in 0..2 {
        client
            .call("StartSprocket")
            .config_override(config_override.clone())
            .send()
            .await
            .unwrap();
    }
    let tokens = tokens(&bodies);
    assert_ne!(tokens[0], tokens[1]);
}

#[tokio::test]
async fn a_per_call_idempotency_token_provider_wins_over_the_client_provider() {
    use crate::config::IdempotencyTokenProvider;
    let config = Config::builder().put(IdempotencyTokenProvider::fixed("abcd"));
    let (client, bodies) = body_client(config);
    client
        .call("StartSprocket")
        .config_override(Config::builder().put(IdempotencyTokenProvider::fixed("efgh")))
        .send()
        .await
        .unwrap();
    assert_eq!(vec![Some("efgh".to_owned())], tokens(&bodies));
}
