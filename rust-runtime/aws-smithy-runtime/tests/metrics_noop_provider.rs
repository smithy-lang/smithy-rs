/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! With the default no-op telemetry provider every value the metrics interceptors record is
//! discarded, so `MetricsRuntimePlugin` must leave them idle: in particular the request body is
//! not wrapped for byte counting. Installing a real provider turns them back on for the same
//! client, and going back to the no-op provider turns them off again.
//!
//! This is its own test binary because it replaces the process-wide telemetry provider.

#![cfg(all(feature = "client", feature = "test-util"))]

use aws_smithy_http_client::test_util::infallible_client_fn;
use aws_smithy_observability::global::set_telemetry_provider;
use aws_smithy_observability::instruments::{
    AsyncInstrumentBuilder, AsyncMeasure, Histogram, InstrumentBuilder, MonotonicCounter,
    ProvideInstrument, UpDownCounter,
};
use aws_smithy_observability::meter::{Meter, ProvideMeter};
use aws_smithy_observability::{Attributes, Context, TelemetryProvider};
use aws_smithy_runtime::client::metrics::MetricsRuntimePlugin;
use aws_smithy_runtime::client::orchestrator::operation::Operation;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::http::telemetry::CaptureHttpAttemptTelemetry;
use aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextRef;
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::config_bag::ConfigBag;
use aws_smithy_types::timeout::TimeoutConfig;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// What `read_before_transmit` saw on the request last time.
#[derive(Debug, Default)]
struct Seen {
    capture: AtomicBool,
    body_wrapped: AtomicBool,
}

#[derive(Debug)]
struct Observe(Arc<Seen>);

impl Intercept for Observe {
    fn name(&self) -> &'static str {
        "Observe"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _runtime_components: &RuntimeComponents,
        _cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let request = context.request();
        let capture = request.extension::<CaptureHttpAttemptTelemetry>().is_some();
        // The serializer builds an in-memory body; the byte-counting wrapper makes it streaming.
        let body_wrapped = !format!("{:?}", request.body()).starts_with("SdkBody { inner: Once");
        self.0.capture.store(capture, Ordering::SeqCst);
        self.0.body_wrapped.store(body_wrapped, Ordering::SeqCst);
        Ok(())
    }
}

/// `record` calls per histogram name.
type Records = Arc<Mutex<HashMap<String, usize>>>;

/// A meter provider whose histograms count `record` calls per instrument name.
#[derive(Debug)]
struct RecordCountingProvider(Records);

impl ProvideMeter for RecordCountingProvider {
    fn get_meter(&self, _scope: &'static str, _attributes: Option<&Attributes>) -> Meter {
        Meter::new(Arc::new(RecordCountingMeter(self.0.clone())))
    }
}

#[derive(Debug)]
struct RecordCountingMeter(Records);

#[derive(Debug)]
struct RecordCountingHistogram {
    name: String,
    records: Records,
}

impl Histogram for RecordCountingHistogram {
    fn record(
        &self,
        _value: f64,
        _attributes: Option<&Attributes>,
        _context: Option<&dyn Context>,
    ) {
        *self
            .records
            .lock()
            .unwrap()
            .entry(self.name.clone())
            .or_default() += 1;
    }
}

#[derive(Debug)]
struct Nothing;

impl MonotonicCounter for Nothing {
    fn add(&self, _value: u64, _attributes: Option<&Attributes>, _context: Option<&dyn Context>) {}
}

impl UpDownCounter for Nothing {
    fn add(&self, _value: i64, _attributes: Option<&Attributes>, _context: Option<&dyn Context>) {}
}

#[derive(Debug)]
struct NothingAsync<T>(std::marker::PhantomData<T>);

impl<T: Send + Sync + std::fmt::Debug> AsyncMeasure for NothingAsync<T> {
    type Value = T;
    fn record(&self, _value: T, _attributes: Option<&Attributes>, _context: Option<&dyn Context>) {}
    fn stop(&self) {}
}

impl ProvideInstrument for RecordCountingMeter {
    fn create_gauge(
        &self,
        _builder: AsyncInstrumentBuilder<'_, Arc<dyn AsyncMeasure<Value = f64>>, f64>,
    ) -> Arc<dyn AsyncMeasure<Value = f64>> {
        Arc::new(NothingAsync(std::marker::PhantomData))
    }

    fn create_up_down_counter(
        &self,
        _builder: InstrumentBuilder<'_, Arc<dyn UpDownCounter>>,
    ) -> Arc<dyn UpDownCounter> {
        Arc::new(Nothing)
    }

    fn create_async_up_down_counter(
        &self,
        _builder: AsyncInstrumentBuilder<'_, Arc<dyn AsyncMeasure<Value = i64>>, i64>,
    ) -> Arc<dyn AsyncMeasure<Value = i64>> {
        Arc::new(NothingAsync(std::marker::PhantomData))
    }

    fn create_monotonic_counter(
        &self,
        _builder: InstrumentBuilder<'_, Arc<dyn MonotonicCounter>>,
    ) -> Arc<dyn MonotonicCounter> {
        Arc::new(Nothing)
    }

    fn create_async_monotonic_counter(
        &self,
        _builder: AsyncInstrumentBuilder<'_, Arc<dyn AsyncMeasure<Value = u64>>, u64>,
    ) -> Arc<dyn AsyncMeasure<Value = u64>> {
        Arc::new(NothingAsync(std::marker::PhantomData))
    }

    fn create_histogram(
        &self,
        builder: InstrumentBuilder<'_, Arc<dyn Histogram>>,
    ) -> Arc<dyn Histogram> {
        Arc::new(RecordCountingHistogram {
            name: builder.get_name().to_string(),
            records: self.0.clone(),
        })
    }
}

fn counting_provider() -> (TelemetryProvider, Records) {
    let records = Records::default();
    let provider = TelemetryProvider::builder()
        .meter_provider(Arc::new(RecordCountingProvider(records.clone())))
        .build();
    (provider, records)
}

fn count(records: &Records, name: &str) -> usize {
    records.lock().unwrap().get(name).copied().unwrap_or(0)
}

#[tokio::test]
async fn metrics_interceptors_idle_under_the_noop_provider() {
    let seen = Arc::new(Seen::default());
    let operation = Operation::builder()
        .service_name("test")
        .operation_name("test")
        .http_client(infallible_client_fn(|_req| {
            http_1x::Response::builder()
                .status(200)
                .body(SdkBody::from(&b"ok"[..]))
                .unwrap()
        }))
        .endpoint_url("http://localhost:1234")
        .no_auth()
        .no_retry()
        .timeout_config(TimeoutConfig::disabled())
        .interceptor(Observe(seen.clone()))
        .runtime_plugin(
            MetricsRuntimePlugin::builder()
                .with_scope("test")
                .build()
                .unwrap(),
        )
        .serializer(|input: &'static [u8]| Ok(HttpRequest::new(SdkBody::from(input))))
        .deserializer::<_, Infallible>(|response| {
            Ok(response.body().bytes().unwrap_or_default().to_vec())
        })
        .build();

    // The process starts with the no-op provider: nothing is wrapped, but the provider-neutral
    // attempt capture is still installed.
    assert_eq!(b"ok".to_vec(), operation.invoke(b"hi").await.unwrap());
    assert!(!seen.body_wrapped.load(Ordering::SeqCst));
    assert!(seen.capture.load(Ordering::SeqCst));

    // A real provider turns metrics on for the same client.
    let (provider, records) = counting_provider();
    set_telemetry_provider(provider).expect("no other thread holds the provider lock");
    assert_eq!(b"ok".to_vec(), operation.invoke(b"hi").await.unwrap());
    assert!(seen.body_wrapped.load(Ordering::SeqCst));
    for name in [
        "smithy.client.call.duration",
        "smithy.client.call.attempt.duration",
        "smithy.client.call.request.size",
        "smithy.client.call.response.size",
    ] {
        assert_eq!(1, count(&records, name), "{name}: {records:?}");
    }

    // Back to the no-op provider: metrics are off again.
    set_telemetry_provider(TelemetryProvider::noop())
        .expect("no other thread holds the provider lock");
    assert_eq!(b"ok".to_vec(), operation.invoke(b"hi").await.unwrap());
    assert!(!seen.body_wrapped.load(Ordering::SeqCst));
    assert_eq!(1, count(&records, "smithy.client.call.duration"));

    // And a second real provider turns them on again.
    let (provider, second) = counting_provider();
    set_telemetry_provider(provider).expect("no other thread holds the provider lock");
    assert_eq!(b"ok".to_vec(), operation.invoke(b"hi").await.unwrap());
    assert_eq!(1, count(&second, "smithy.client.call.duration"));
    assert_eq!(1, count(&records, "smithy.client.call.duration"));
}
