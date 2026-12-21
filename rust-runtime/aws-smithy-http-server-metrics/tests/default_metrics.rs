/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Tests that [`MetricsLayer`], wrapped around a service that collects standard server metrics,
//! publishes them as its default metrics.
//!
//! A real server is used because the layer serves hyper's request body type.

use std::convert::Infallible;

use futures::StreamExt;
use std::time::Duration;

use aws_smithy_http_server::body::BoxBody;
use aws_smithy_http_server::metrics::{Fault, MetricsService, ModeledOutcome, SuccessOutcome};
use aws_smithy_http_server::request::FromParts;
use aws_smithy_http_server::routing::IntoMakeService;
use aws_smithy_http_server::serve::serve;
use aws_smithy_http_server::service::ServiceShape;
use aws_smithy_http_server::shape_id::ShapeId;
use aws_smithy_http_server_metrics::{custom_metrics, MetricsLayer, OperationMetrics};
use metrique::test_util::{test_entry_sink, TestEntry};
use metrique::unit_of_work::metrics;
use tokio::sync::oneshot;
use tower::Layer;

struct TestService;

impl ServiceShape for TestService {
    const ID: ShapeId = ShapeId::new("test#TestService", "test", "TestService");
    const VERSION: Option<&'static str> = Some("2026-11-19");
    type Protocol = ();
    type Operations = ();
}

const DEFAULT_METRIC_VALUES: [&str; 3] = [
    "smithy_server_service",
    "smithy_server_service_version",
    "smithy_server_http_status_code",
];
const DEFAULT_METRIC_METRICS: [&str; 10] = [
    "smithy_server_outstanding_requests",
    "smithy_server_success",
    "smithy_server_client_error",
    "smithy_server_server_error",
    "smithy_server_internal_server_error",
    "smithy_server_total_time",
    "smithy_server_processing_time",
    "smithy_server_success_processing_time",
    "smithy_server_request_body_read_length",
    "smithy_server_response_body_sent_length",
];

/// The request body the client sends, in chunks.
const REQUEST_CHUNKS: [&str; 2] = ["request ", "body"];
/// The response body the handler sends, in chunks.
const RESPONSE_CHUNKS: [&str; 3] = ["the ", "response ", "body"];

/// A body that sends `chunks` without a known length, so it is sent with chunked transfer
/// encoding.
fn chunked(chunks: &'static [&'static str]) -> BoxBody {
    let frames = futures::stream::iter(chunks).map(|chunk| {
        Ok::<_, Infallible>(http_body::Frame::data(bytes::Bytes::from_static(
            chunk.as_bytes(),
        )))
    });
    aws_smithy_http_server::body::boxed(http_body_util::StreamBody::new(frames))
}

/// The handler: runs `record` on the request, reads its body, then responds with `status` and a
/// chunked body.
#[derive(Clone)]
struct Respond {
    status: http::StatusCode,
    record: fn(&mut http::request::Parts),
    /// If set, the response is marked as serialized from an operation's modeled result.
    modeled: Option<Result<SuccessOutcome, Fault>>,
}

impl Respond {
    fn with_status(status: http::StatusCode) -> Self {
        Self {
            status,
            record: |_| {},
            modeled: None,
        }
    }
}

impl tower::Service<http::Request<aws_smithy_http_server::body::RequestBody>> for Respond {
    type Response = http::Response<BoxBody>;
    type Error = Infallible;
    type Future = futures::future::BoxFuture<'static, Result<Self::Response, Infallible>>;

    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Infallible>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(
        &mut self,
        req: http::Request<aws_smithy_http_server::body::RequestBody>,
    ) -> Self::Future {
        let (mut parts, body) = req.into_parts();
        (self.record)(&mut parts);
        let status = self.status;
        let modeled = self.modeled.clone();
        Box::pin(async move {
            let body = http_body_util::BodyExt::collect(body)
                .await
                .expect("request body is received")
                .to_bytes();
            assert_eq!(body, REQUEST_CHUNKS.concat());
            let mut response = http::Response::new(chunked(&RESPONSE_CHUNKS));
            *response.status_mut() = status;
            if let Some(result) = modeled {
                response
                    .extensions_mut()
                    .insert(ModeledOutcome::new(result));
            }
            Ok(response)
        })
    }
}

/// Serves one request, which responds with `status`, through the layer built by `layer` wrapped
/// around a `MetricsService` collecting standard metrics if `collect`, and returns the emitted
/// entries.
async fn entries_for<L>(
    collect: bool,
    status: http::StatusCode,
    layer: impl FnOnce(metrique::writer::BoxEntrySink) -> L,
) -> Vec<TestEntry>
where
    L: Layer<MetricsService<Respond>>,
    L::Service: tower::Service<
            http::Request<hyper::body::Incoming>,
            Response = http::Response<BoxBody>,
            Error = Infallible,
        > + Clone
        + Send
        + 'static,
    <L::Service as tower::Service<http::Request<hyper::body::Incoming>>>::Future: Send,
{
    entries_for_handler(collect, Respond::with_status(status), layer).await
}

/// Serves one request, handled by `handler`, through the layer built by `layer` wrapped around a
/// `MetricsService` collecting standard metrics if `collect`, and returns the emitted entries.
async fn entries_for_handler<L>(
    collect: bool,
    handler: Respond,
    layer: impl FnOnce(metrique::writer::BoxEntrySink) -> L,
) -> Vec<TestEntry>
where
    L: Layer<MetricsService<Respond>>,
    L::Service: tower::Service<
            http::Request<hyper::body::Incoming>,
            Response = http::Response<BoxBody>,
            Error = Infallible,
        > + Clone
        + Send
        + 'static,
    <L::Service as tower::Service<http::Request<hyper::body::Incoming>>>::Future: Send,
{
    let sink = test_entry_sink();
    let status = handler.status;
    let service = MetricsService::new::<TestService>(handler, collect);
    let app = layer(sink.sink.clone()).layer(service);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("failed to bind");
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve(listener, IntoMakeService::new(app))
            .with_graceful_shutdown(async {
                shutdown_rx.await.ok();
            })
            .await
    });

    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http::<BoxBody>();
    let response = client
        .request(
            http::Request::builder()
                .method(http::Method::POST)
                .uri(format!("http://{addr}/"))
                .body(chunked(&REQUEST_CHUNKS))
                .unwrap(),
        )
        .await
        .expect("request succeeds");
    assert_eq!(response.status(), status);
    assert!(
        !response
            .headers()
            .contains_key(http::header::CONTENT_LENGTH),
        "the response is chunked"
    );
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("body is received")
        .to_bytes();
    assert_eq!(body, RESPONSE_CHUNKS.concat());

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
    sink.inspector.entries()
}

fn only(entries: Vec<TestEntry>) -> TestEntry {
    assert_eq!(entries.len(), 1, "one entry per request: {entries:?}");
    entries.into_iter().next().unwrap()
}

#[tokio::test]
async fn publishes_standard_metrics() {
    let entry = only(entries_for(true, http::StatusCode::OK, MetricsLayer::new_with_sink).await);
    assert_eq!(entry.values["smithy_server_service"], "TestService");
    assert!(
        !entry.values.contains_key("service"),
        "default metrics are only published with their prefix"
    );
    assert_eq!(entry.values["smithy_server_service_version"], "2026-11-19");
    assert_eq!(entry.values["smithy_server_http_status_code"], "200");
    assert_eq!(
        entry.metrics["smithy_server_outstanding_requests"], 1,
        "this request is counted"
    );
    assert_eq!(entry.metrics["smithy_server_success"], true);
    assert_eq!(entry.metrics["smithy_server_client_error"], false);
    assert_eq!(entry.metrics["smithy_server_server_error"], false);
    assert_eq!(entry.metrics["smithy_server_internal_server_error"], false);
    assert!(entry.metrics.contains_key("smithy_server_total_time"));
    assert!(entry.metrics.contains_key("smithy_server_processing_time"));
    assert_eq!(
        entry.metrics["smithy_server_success_processing_time"],
        entry.metrics["smithy_server_processing_time"],
        "a successful request's processing time is also published as its success processing time"
    );
    assert_eq!(
        entry.metrics["smithy_server_request_body_read_length"],
        REQUEST_CHUNKS.concat().len() as u64,
        "the chunked request body is counted"
    );
    assert_eq!(
        entry.metrics["smithy_server_response_body_sent_length"],
        RESPONSE_CHUNKS.concat().len() as u64,
        "the chunked response body is counted"
    );
    // The request was not routed to an operation, and no request ID was assigned.
    assert!(!entry.values.contains_key("smithy_server_operation"));
    assert!(!entry.values.contains_key("smithy_server_request_id"));
}

#[tokio::test]
async fn classifies_failures() {
    let entry = only(
        entries_for(
            true,
            http::StatusCode::SERVICE_UNAVAILABLE,
            MetricsLayer::new_with_sink,
        )
        .await,
    );
    assert_eq!(entry.values["smithy_server_http_status_code"], "503");
    assert_eq!(entry.metrics["smithy_server_success"], false);
    assert_eq!(entry.metrics["smithy_server_client_error"], false);
    assert_eq!(entry.metrics["smithy_server_server_error"], true);
    assert_eq!(
        entry.metrics["smithy_server_internal_server_error"], true,
        "the response was not serialized from a modeled result"
    );
    assert!(entry.metrics.contains_key("smithy_server_processing_time"));
    assert!(
        !entry
            .metrics
            .contains_key("smithy_server_success_processing_time"),
        "success processing time is only published for successful requests"
    );
}

#[tokio::test]
async fn internal_client_errors_are_not_internal_server_errors() {
    let entry = only(
        entries_for(
            true,
            http::StatusCode::TOO_MANY_REQUESTS,
            MetricsLayer::new_with_sink,
        )
        .await,
    );
    assert_eq!(entry.metrics["smithy_server_client_error"], true);
    assert_eq!(entry.metrics["smithy_server_internal_server_error"], false);
}

#[tokio::test]
async fn modeled_errors_are_not_internal_errors() {
    for (fault, status) in [
        (Fault::Client, http::StatusCode::BAD_REQUEST),
        (Fault::Server, http::StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let handler = Respond {
            modeled: Some(Err(fault.clone())),
            ..Respond::with_status(status)
        };
        let entry = only(entries_for_handler(true, handler, MetricsLayer::new_with_sink).await);
        assert_eq!(
            entry.metrics["smithy_server_client_error"],
            fault == Fault::Client
        );
        assert_eq!(
            entry.metrics["smithy_server_server_error"],
            fault == Fault::Server
        );
        assert_eq!(entry.metrics["smithy_server_internal_server_error"], false);
    }
}

fn assert_no_default_metrics(entry: &TestEntry) {
    for name in DEFAULT_METRIC_VALUES {
        assert!(!entry.values.contains_key(name), "{name}");
    }
    for name in DEFAULT_METRIC_METRICS {
        assert!(!entry.metrics.contains_key(name), "{name}");
    }
}

#[tokio::test]
async fn publishes_no_default_metrics_unless_collected() {
    let entry = only(entries_for(false, http::StatusCode::OK, MetricsLayer::new_with_sink).await);
    assert_no_default_metrics(&entry);
}

#[tokio::test]
async fn publishes_no_default_metrics_when_disabled() {
    let entry = only(
        entries_for(true, http::StatusCode::OK, |sink| {
            MetricsLayer::builder()
                .sink(sink)
                .disable_default_metrics()
                .build()
        })
        .await,
    );
    assert_no_default_metrics(&entry);
}

#[tokio::test]
async fn individual_default_metrics_can_be_disabled() {
    let entry = only(
        entries_for(true, http::StatusCode::OK, |sink| {
            MetricsLayer::builder()
                .sink(sink)
                .disable_default_service_version_metric()
                .disable_default_outstanding_requests_metric()
                .disable_default_internal_server_error_metric()
                .disable_default_total_time_metric()
                .disable_default_processing_time_metric()
                .disable_default_success_processing_time_metric()
                .disable_default_request_body_read_length_metric()
                .disable_default_response_body_sent_length_metric()
                .build()
        })
        .await,
    );
    assert!(!entry.values.contains_key("smithy_server_service_version"));
    assert!(!entry
        .metrics
        .contains_key("smithy_server_outstanding_requests"));
    assert!(!entry
        .metrics
        .contains_key("smithy_server_internal_server_error"));
    assert!(!entry.metrics.contains_key("smithy_server_total_time"));
    assert!(!entry.metrics.contains_key("smithy_server_processing_time"));
    assert!(!entry
        .metrics
        .contains_key("smithy_server_success_processing_time"));
    assert!(!entry
        .metrics
        .contains_key("smithy_server_request_body_read_length"));
    assert!(!entry
        .metrics
        .contains_key("smithy_server_response_body_sent_length"));
    assert_eq!(
        entry.values["smithy_server_service"], "TestService",
        "other metrics are still published"
    );
}

#[metrics]
#[derive(Default)]
struct HandlerMetrics {
    pokemon_name: Option<String>,
}

/// Records `HandlerMetrics` from the handler, as an operation handler extracting
/// `OperationMetrics<HandlerMetrics>` would.
fn record_handler_metrics(parts: &mut http::request::Parts) {
    let mut metrics =
        <OperationMetrics<HandlerMetrics> as FromParts<()>>::from_parts(parts).expect("extracts");
    metrics.pokemon_name = Some("pikachu".to_owned());
}

#[tokio::test]
async fn publishes_operation_metrics() {
    let handler = Respond {
        status: http::StatusCode::OK,
        record: record_handler_metrics,
        modeled: None,
    };
    let entry = only(entries_for_handler(true, handler, MetricsLayer::new_with_sink).await);
    assert_eq!(entry.values["pokemon_name"], "pikachu");
    assert_eq!(
        entry.values["smithy_server_service"], "TestService",
        "default metrics are still published"
    );
}

custom_metrics! {
    #[metrics(rename_all = "PascalCase")]
    struct PascalMetrics;
}

#[tokio::test]
async fn custom_metrics_entry_applies_its_attributes() {
    let handler = Respond {
        status: http::StatusCode::OK,
        record: record_handler_metrics,
        modeled: None,
    };
    let entry = only(
        entries_for_handler(true, handler, |sink| {
            MetricsLayer::builder()
                .entry::<PascalMetrics>()
                .sink(sink)
                .build()
        })
        .await,
    );
    assert_eq!(entry.values["SmithyServerService"], "TestService");
    assert_eq!(entry.values["SmithyServerHttpStatusCode"], "200");
    assert_eq!(entry.metrics["SmithyServerOutstandingRequests"], 1);
    assert_eq!(entry.values["PokemonName"], "pikachu");
}
