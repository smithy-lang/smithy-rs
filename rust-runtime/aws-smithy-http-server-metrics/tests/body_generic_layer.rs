/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Drives `MetricsLayer` in-process with a request body that implements no body trait, under
//! every server feature configuration.

use std::convert::Infallible;
use std::future::{ready, Ready};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use aws_smithy_http_server_metrics::default::DefaultMetricsExtension;
use aws_smithy_http_server_metrics::operation::MetricsExtension;
use aws_smithy_http_server_metrics::{smithy_metrics, MetricsLayer, SmithyMetricsPool};
use metrique::test_util::test_entry_sink;
use metrique::unit_of_work::metrics;
use tower::{Layer, Service, ServiceExt};

#[cfg(not(any(
    feature = "aws-smithy-http-server-065",
    feature = "aws-smithy-legacy-http-server"
)))]
mod compat {
    pub use http;
    pub type BoxBody = aws_smithy_http_server::body::BoxBody;
    pub fn empty() -> BoxBody {
        aws_smithy_http_server::body::empty()
    }
}
#[cfg(feature = "aws-smithy-legacy-http-server")]
mod compat {
    pub use http_02 as http;
    pub type BoxBody = aws_smithy_legacy_http_server::body::BoxBody;
    pub fn empty() -> BoxBody {
        aws_smithy_legacy_http_server::body::boxed(http_body_04::Empty::new())
    }
}
#[cfg(all(
    feature = "aws-smithy-http-server-065",
    not(feature = "aws-smithy-legacy-http-server")
))]
mod compat {
    pub use http_02 as http;
    pub type BoxBody = aws_smithy_http_server_065::body::BoxBody;
    pub fn empty() -> BoxBody {
        aws_smithy_http_server_065::body::boxed(http_body_04::Empty::new())
    }
}
use compat::http;

/// Implements no body trait, so the layer cannot have polled or replaced it.
struct Opaque(&'static str);

#[derive(Clone, Debug, PartialEq)]
struct CallerExtension(&'static str);

#[metrics]
#[derive(Default, Clone)]
struct OperationMetrics {
    calls: u64,
}

#[smithy_metrics]
#[metrics]
#[derive(Default)]
struct TestMetrics {
    #[metrics(flatten)]
    #[smithy_metrics(operation)]
    operation: OperationMetrics,
}

#[derive(Default)]
struct Seen {
    body: Option<&'static str>,
    uri: String,
    header: Option<String>,
    caller: Option<CallerExtension>,
    pool: bool,
    default_metrics: bool,
    operation_metrics: bool,
}

#[derive(Clone)]
struct Inner(Arc<Mutex<Seen>>);

impl Service<http::Request<Opaque>> for Inner {
    type Response = http::Response<compat::BoxBody>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<Opaque>) -> Self::Future {
        let (parts, body) = request.into_parts();
        *self.0.lock().unwrap() = Seen {
            body: Some(body.0),
            uri: parts.uri.to_string(),
            header: parts
                .headers
                .get("x-test")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            caller: parts.extensions.get::<CallerExtension>().cloned(),
            pool: parts.extensions.get::<SmithyMetricsPool>().is_some(),
            default_metrics: parts.extensions.get::<DefaultMetricsExtension>().is_some(),
            operation_metrics: parts
                .extensions
                .get::<MetricsExtension<OperationMetrics>>()
                .is_some(),
        };
        ready(Ok(http::Response::builder()
            .status(204)
            .body(compat::empty())
            .unwrap()))
    }
}

fn request() -> http::Request<Opaque> {
    let mut request = http::Request::builder()
        .uri("/metrics?x=1")
        .header("x-test", "yes")
        .body(Opaque("opaque"))
        .unwrap();
    request.extensions_mut().insert(CallerExtension("caller"));
    request
}

fn assert_head_and_body_passed_through(seen: &Seen) {
    assert_eq!(seen.body, Some("opaque"));
    assert_eq!(seen.uri, "/metrics?x=1");
    assert_eq!(seen.header.as_deref(), Some("yes"));
    assert_eq!(seen.caller, Some(CallerExtension("caller")));
    assert!(seen.pool, "SmithyMetricsPool is in the extensions");
    assert!(
        seen.default_metrics,
        "DefaultMetricsExtension is in the extensions"
    );
}

#[tokio::test]
async fn default_metrics_layer_passes_an_opaque_body_through() {
    let sink = test_entry_sink();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let app = MetricsLayer::new_with_sink(sink.sink.clone()).layer(Inner(seen.clone()));

    let response = app.oneshot(request()).await.unwrap();

    assert_eq!(response.status(), 204);
    assert_head_and_body_passed_through(&seen.lock().unwrap());
    assert_eq!(sink.inspector.entries().len(), 1);
}

#[tokio::test]
async fn macro_built_layer_installs_operation_metrics_from_the_head() {
    let sink = test_entry_sink();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let entry_sink = sink.sink.clone();
    let layer = MetricsLayer::builder()
        .init_metrics(move |_parts| TestMetrics::default().append_on_drop(entry_sink.clone()))
        .build();
    let app = layer.layer(Inner(seen.clone()));

    let response = app.oneshot(request()).await.unwrap();

    assert_eq!(response.status(), 204);
    let seen = seen.lock().unwrap();
    assert_head_and_body_passed_through(&seen);
    assert!(
        seen.operation_metrics,
        "MetricsExtension<OperationMetrics> is in the extensions"
    );
    assert_eq!(sink.inspector.entries().len(), 1);
}
