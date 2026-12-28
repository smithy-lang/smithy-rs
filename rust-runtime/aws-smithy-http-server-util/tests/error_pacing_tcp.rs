/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Tests `ErrorPacingLayer` over real TCP connections with a real clock, served by
//! `aws_smithy_http_server::serve`.
//!
//! The unit tests show when the layer decides to hold a response. These show that a held response
//! is really held on the wire: the client receives no bytes, not even the status line, until the
//! hold ends, so the request stays in progress for whatever sends it traffic.
//!
//! Timings use a long `min_error_latency` and generous bounds so they pass on loaded machines.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use aws_smithy_http_server::body::{self, BoxBody};
use aws_smithy_http_server::routing::IntoMakeService;
use aws_smithy_http_server_util::layer::error_pacing::{ErrorPacingConfig, ErrorPacingLayer};
use http::{Request, Response, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tower::limit::ConcurrencyLimitLayer;
use tower::{Layer, Service};

const MIN_ERROR_LATENCY: Duration = Duration::from_millis(250);
/// Responses that aren't held should arrive well within this.
const FAST: Duration = Duration::from_millis(100);
/// Held responses should arrive within this after `MIN_ERROR_LATENCY`.
const SLACK: Duration = Duration::from_millis(200);

/// Answers `GET /status/<code>` with that status, immediately.
async fn handler<B>(req: Request<B>) -> Result<Response<BoxBody>, Infallible> {
    let status = req
        .uri()
        .path()
        .strip_prefix("/status/")
        .and_then(|code| code.parse().ok())
        .and_then(|code| StatusCode::from_u16(code).ok())
        .unwrap_or(StatusCode::NOT_FOUND);
    Ok(Response::builder()
        .status(status)
        .body(body::empty())
        .unwrap())
}

/// Serves `app` on a local port and returns its address.
async fn start<S>(app: S) -> SocketAddr
where
    S: Service<Request<hyper::body::Incoming>, Response = Response<BoxBody>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        aws_smithy_http_server::serve::serve(listener, IntoMakeService::new(app))
            .await
            .unwrap();
    });
    addr
}

fn pacing(allowed_per_second: u32) -> ErrorPacingLayer {
    ErrorPacingLayer::new(
        ErrorPacingConfig::new()
            .with_min_error_latency(MIN_ERROR_LATENCY)
            .with_allowed_per_second(allowed_per_second),
    )
}

/// How a request went, as seen by the client.
#[derive(Debug)]
struct Sent {
    status: u16,
    /// Time until the first byte of the response arrived.
    first_byte: Duration,
}

/// Sends `GET /status/<code>` on a new connection.
async fn get(addr: SocketAddr, code: u16) -> Sent {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request =
        format!("GET /status/{code} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n");
    let start = Instant::now();
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut first = [0u8; 1];
    stream.read_exact(&mut first).await.unwrap();
    let first_byte = start.elapsed();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).await.unwrap();

    let mut response = first.to_vec();
    response.extend(rest);
    let response = String::from_utf8_lossy(&response);
    let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
    Sent { status, first_byte }
}

fn assert_fast(sent: &Sent) {
    assert!(
        sent.first_byte < FAST,
        "expected an immediate response: {sent:?}"
    );
}

fn assert_held(sent: &Sent) {
    assert!(
        sent.first_byte >= MIN_ERROR_LATENCY,
        "no byte should arrive before the hold ends: {sent:?}"
    );
    assert!(
        sent.first_byte < MIN_ERROR_LATENCY + SLACK,
        "held far past the minimum: {sent:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn server_errors_over_the_allowance_are_held_on_the_wire() {
    let addr = start(pacing(3).layer(tower::service_fn(handler))).await;

    // Back-to-back errors read as about 1, 2, 3: within the allowed 3.
    for _ in 0..3 {
        let sent = get(addr, 500).await;
        assert_eq!(sent.status, 500);
        assert_fast(&sent);
    }
    // The next reads as about 4, over it, and so do the rest.
    for code in [500, 503, 500] {
        let sent = get(addr, code).await;
        assert_eq!(sent.status, code);
        assert_held(&sent);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn successes_and_client_errors_are_not_held_while_errors_are() {
    let addr = start(pacing(0).layer(tower::service_fn(handler))).await;

    assert_held(&get(addr, 500).await);
    for code in [200, 404, 429] {
        let sent = get(addr, code).await;
        assert_eq!(sent.status, code);
        assert_fast(&sent);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_held_errors_are_held_independently() {
    let addr = start(pacing(0).layer(tower::service_fn(handler))).await;

    // Held responses wait in parallel, not one after another.
    let start = Instant::now();
    let sends: Vec<_> = (0..20).map(|_| tokio::spawn(get(addr, 500))).collect();
    for send in sends {
        assert_held(&send.await.unwrap());
    }
    assert!(
        start.elapsed() < MIN_ERROR_LATENCY + SLACK,
        "holds were serialized"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_error_does_not_keep_its_concurrency_slot() {
    // Only one request at a time may be inside the limit.
    let app = pacing(0).layer(ConcurrencyLimitLayer::new(1).layer(tower::service_fn(handler)));
    let addr = start(app).await;

    let held = tokio::spawn(get(addr, 500));
    // Let the error reach its hold.
    tokio::time::sleep(FAST / 2).await;

    // The slot is free again, so this is served at once.
    assert_fast(&get(addr, 200).await);
    assert_held(&held.await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn inside_a_concurrency_limit_a_held_error_keeps_its_slot() {
    // The failure mode the placement docs warn about.
    let app = ConcurrencyLimitLayer::new(1).layer(pacing(0).layer(tower::service_fn(handler)));
    let addr = start(app).await;

    let held = tokio::spawn(get(addr, 500));
    tokio::time::sleep(FAST / 2).await;

    // The success waits for the held error to release the only slot.
    let sent = get(addr, 200).await;
    assert_eq!(sent.status, 200);
    assert!(
        sent.first_byte >= MIN_ERROR_LATENCY - FAST,
        "expected to wait for the slot: {sent:?}"
    );
    assert_held(&held.await.unwrap());
}
