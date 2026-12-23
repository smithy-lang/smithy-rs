/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Tests the metrics `ErrorPacingLayer` records with the `metrics` feature, published by a real
//! `MetricsLayer` over TCP.
//!
//! The stack is the recommended one: `MetricsLayer` outermost, then `ErrorPacingLayer` wrapping
//! the service, whose standard metrics are collected by `MetricsService`, as in a generated
//! service.

#![cfg(feature = "metrics")]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use aws_smithy_http_server::body::{self, BoxBody};
use aws_smithy_http_server::metrics::MetricsService;
use aws_smithy_http_server::routing::IntoMakeService;
use aws_smithy_http_server::serve::serve;
use aws_smithy_http_server::service::ServiceShape;
use aws_smithy_http_server::shape_id::ShapeId;
use aws_smithy_http_server_metrics::MetricsLayer;
use aws_smithy_http_server_util::layer::error_pacing::{ErrorPacingConfig, ErrorPacingLayer};
use http::{Request, Response, StatusCode};
use metrique::test_util::{test_entry_sink, TestEntry, TestEntrySink};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::Layer;

const MIN_ERROR_LATENCY: Duration = Duration::from_millis(250);
/// Responses that aren't held should take well under this.
const FAST: Duration = Duration::from_millis(100);

struct TestService;

impl ServiceShape for TestService {
    const ID: ShapeId = ShapeId::new("test#TestService", "test", "TestService");
    const VERSION: Option<&'static str> = None;
    type Protocol = ();
    type Operations = ();
}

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

/// Serves `MetricsLayer` around `pacing` around the service, and returns its address and the
/// sink the entries are published to.
async fn start(pacing: ErrorPacingLayer) -> (SocketAddr, TestEntrySink) {
    let sink = test_entry_sink();
    let service = MetricsService::new::<TestService>(tower::service_fn(handler), true);
    let app = MetricsLayer::new_with_sink(sink.sink.clone()).layer(pacing.layer(service));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        serve(listener, IntoMakeService::new(app)).await.unwrap();
    });
    (addr, sink)
}

fn pacing(allowed_per_second: u32) -> ErrorPacingLayer {
    ErrorPacingLayer::new(
        ErrorPacingConfig::new()
            .with_min_error_latency(MIN_ERROR_LATENCY)
            .with_allowed_per_second(allowed_per_second),
    )
}

/// Sends `GET /status/<code>` on a new connection, reads the whole response, and returns the
/// entry published for it.
async fn entry_for(addr: SocketAddr, sink: &TestEntrySink, code: u16) -> TestEntry {
    let published = sink.inspector.entries().len();

    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request =
        format!("GET /status/{code} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();

    // The entry is published once the response has been fully sent, which can be just after the
    // client has read it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let entries = sink.inspector.entries();
        if entries.len() > published {
            assert_eq!(entries.len(), published + 1, "one entry per request");
            return entries.into_iter().last().unwrap();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no entry was published"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn duration_ms(entry: &TestEntry, name: &str) -> f64 {
    entry.metrics[name].as_f64()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_error_records_its_delay_and_the_rate() {
    let (addr, sink) = start(pacing(0)).await;

    let entry = entry_for(addr, &sink, 500).await;
    assert_eq!(entry.values["smithy_server_http_status_code"], "500");
    // The planned hold: the minimum, less the few microseconds the request took to fail.
    let delay = duration_ms(&entry, "error_pacing_delay");
    let min = MIN_ERROR_LATENCY.as_secs_f64() * 1000.0;
    assert!(delay > min - 10.0 && delay <= min, "delay: {delay} ms");
    // The first error reads as exactly 1.
    assert_eq!(entry.metrics["error_pacing_error_rate"], 1.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrapped_around_the_service_a_hold_is_total_time_but_not_processing_time() {
    let (addr, sink) = start(pacing(0)).await;

    let entry = entry_for(addr, &sink, 503).await;
    let min = MIN_ERROR_LATENCY.as_secs_f64() * 1000.0;
    let fast = FAST.as_secs_f64() * 1000.0;
    let total = duration_ms(&entry, "smithy_server_total_time");
    let processing = duration_ms(&entry, "smithy_server_processing_time");
    assert!(total >= min, "total_time includes the hold: {total} ms");
    assert!(
        processing < fast,
        "processing_time excludes the hold: {processing} ms"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_within_the_allowance_records_a_zero_delay() {
    let (addr, sink) = start(pacing(5)).await;

    let entry = entry_for(addr, &sink, 500).await;
    assert_eq!(entry.metrics["error_pacing_delay"], 0.0);
    assert_eq!(entry.metrics["error_pacing_error_rate"], 1.0);

    // The second error's rate includes the first, decayed a little.
    let entry = entry_for(addr, &sink, 500).await;
    assert_eq!(entry.metrics["error_pacing_delay"], 0.0);
    let rate = entry.metrics["error_pacing_error_rate"].as_f64();
    assert!(rate > 1.5 && rate <= 2.0, "rate: {rate}");
}

#[tokio::test(flavor = "multi_thread")]
async fn successes_and_client_errors_record_nothing() {
    let (addr, sink) = start(pacing(0)).await;

    for code in [200, 404, 429] {
        let entry = entry_for(addr, &sink, code).await;
        assert_eq!(
            entry.values["smithy_server_http_status_code"],
            code.to_string()
        );
        assert!(
            !entry
                .metrics
                .keys()
                .any(|name| name.starts_with("error_pacing")),
            "{code}: {:?}",
            entry.metrics.keys()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unconfigured_layer_records_nothing() {
    let (addr, sink) = start(ErrorPacingLayer::new(ErrorPacingConfig::new())).await;

    let entry = entry_for(addr, &sink, 500).await;
    assert!(
        !entry
            .metrics
            .keys()
            .any(|name| name.starts_with("error_pacing")),
        "{:?}",
        entry.metrics.keys()
    );
}
