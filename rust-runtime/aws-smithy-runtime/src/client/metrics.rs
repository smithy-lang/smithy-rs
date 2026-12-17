/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use aws_smithy_async::time::{SharedTimeSource, TimeSource};
use aws_smithy_observability::{
    global::{get_telemetry_provider, is_current_telemetry_provider},
    instruments::Histogram,
    AttributeValue, Attributes, TelemetryProvider,
};
use aws_smithy_runtime_api::client::http::telemetry::{
    CaptureHttpAttemptTelemetry, ConnectionAcquisitionTelemetry, HttpAttemptTelemetry,
};
use aws_smithy_runtime_api::client::{
    interceptors::{
        context::BeforeTransmitInterceptorContextMut, dyn_dispatch_hint, Intercept,
        SharedInterceptor,
    },
    orchestrator::Metadata,
    runtime_components::RuntimeComponentsBuilder,
    runtime_plugin::RuntimePlugin,
};
use aws_smithy_types::config_bag::{FrozenLayer, Layer, Storable, StoreReplace};
use aws_smithy_types::telemetry::{CapturedTelemetryAttributes, RequestedTelemetryAttributes};
use std::{
    borrow::Cow,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak},
    time::SystemTime,
};

/// Sets the outcome attributes (`error.type` and `http.status_code`) on `attrs` from a
/// finalizer-phase context.
fn add_outcome_attrs(
    attrs: &mut Attributes,
    context: &aws_smithy_runtime_api::client::interceptors::context::FinalizerInterceptorContextRef<
        '_,
    >,
) {
    // Coarse category only; the error is type-erased here, so the modeled name isn't reachable.
    // Absent on success, per OTel convention.
    if let Some(Err(err)) = context.output_or_error() {
        let category = if err.is_timeout_error() {
            "timeout"
        } else if err.is_connector_error() {
            "connector"
        } else if err.is_response_error() {
            "response"
        } else if err.is_operation_error() {
            "operation"
        } else {
            "other"
        };
        attrs.set("error.type", AttributeValue::String(category.into()));
    }

    // Raw HTTP status code, whenever a response reached us.
    if let Some(response) = context.response() {
        attrs.set(
            "http.status_code",
            AttributeValue::I64(i64::from(response.status().as_u16())),
        );
    }
}

/// Struct to hold metric data in the ConfigBag
#[derive(Debug, Clone)]
pub(crate) struct MeasurementsContainer {
    call_start: SystemTime,
    attempts: u32,
    attempt_start: SystemTime,
    attempt_capture: Option<CaptureHttpAttemptTelemetry>,
}

impl Storable for MeasurementsContainer {
    type Storer = StoreReplace<Self>;
}

/// Instruments for recording a single operation
#[derive(Debug, Clone)]
pub(crate) struct OperationTelemetry {
    pub(crate) operation_duration: Arc<dyn Histogram>,
    pub(crate) attempt_duration: Arc<dyn Histogram>,
    pub(crate) connection_acquisition_duration: Arc<dyn Histogram>,
    // Body sizes are their own instruments rather than attributes on the duration histogram: body
    // size is near-unique per call, so attaching it as a label would fragment the duration metric
    // into one time series per byte count.
    pub(crate) request_body_size: Arc<dyn Histogram>,
    pub(crate) response_body_size: Arc<dyn Histogram>,
}

impl OperationTelemetry {
    pub(crate) fn new(provider: &TelemetryProvider, scope: &'static str) -> Self {
        let meter = provider.meter_provider().get_meter(scope, None);

        Self {
            operation_duration: meter
                .create_histogram("smithy.client.call.duration")
                .set_units("s")
                .set_description("Overall call duration (including retries and time to send or receive request and response body)")
                .build(),
            attempt_duration: meter
                .create_histogram("smithy.client.call.attempt.duration")
                .set_units("s")
                .set_description("The time it takes to connect to the service, send the request, and get back HTTP status code and headers (including time queued waiting to be sent)")
                .build(),
            connection_acquisition_duration: meter
                .create_histogram("smithy.client.http.connections.acquire_duration")
                .set_units("s")
                .set_description("Time spent acquiring the connection that accepted the request")
                .build(),
            request_body_size: meter
                .create_histogram("smithy.client.call.request.size")
                .set_units("By")
                .set_description("Size of the transferred request body, in bytes")
                .build(),
            response_body_size: meter
                .create_histogram("smithy.client.call.response.size")
                .set_units("By")
                .set_description("Size of the transferred response body, in bytes")
                .build(),
        }
    }

    fn record_connection_acquisition(&self, telemetry: &HttpAttemptTelemetry) {
        if let Some(duration) = telemetry
            .acquisition()
            .and_then(ConnectionAcquisitionTelemetry::duration)
        {
            self.connection_acquisition_duration
                .record(duration.as_secs_f64(), None, None);
        }
    }
}

impl Storable for OperationTelemetry {
    type Storer = StoreReplace<Self>;
}

#[derive(Debug)]
pub(crate) struct MetricsInterceptor {
    // Holding a TimeSource here isn't ideal, but RuntimeComponents aren't available in
    // the read_before_execution hook and that is when we need to start the timer for
    // the operation.
    time_source: SharedTimeSource,
}

impl MetricsInterceptor {
    pub(crate) fn new(time_source: SharedTimeSource) -> Self {
        MetricsInterceptor { time_source }
    }

    pub(crate) fn get_attrs_from_cfg(
        &self,
        cfg: &aws_smithy_types::config_bag::ConfigBag,
    ) -> Option<Attributes> {
        let operation_metadata = cfg.load::<Metadata>();

        if let Some(md) = operation_metadata {
            let mut attributes = Attributes::new();
            attributes.set("rpc.service", AttributeValue::String(md.service().into()));
            attributes.set("rpc.method", AttributeValue::String(md.name().into()));

            // Merge captured input members that the customer opted in to *emit*. Capture-only
            // members are present in the bag for in-process reads but are deliberately excluded
            // from the metric label set.
            if let (Some(captured), Some(requested)) = (
                cfg.load::<CapturedTelemetryAttributes>(),
                cfg.load::<RequestedTelemetryAttributes>(),
            ) {
                for (name, value) in captured.iter() {
                    if requested.should_emit(name) {
                        attributes.set(name, AttributeValue::String(value.into()));
                    }
                }
            }

            Some(attributes)
        } else {
            None
        }
    }

    pub(crate) fn get_measurements_and_instruments<'a>(
        &self,
        cfg: &'a aws_smithy_types::config_bag::ConfigBag,
    ) -> Option<(&'a MeasurementsContainer, &'a OperationTelemetry)> {
        // Both are absent when the plugin left the instruments out (the no-op telemetry
        // provider), in which case there is nothing to record.
        Some((
            cfg.load::<MeasurementsContainer>()?,
            cfg.load::<OperationTelemetry>()?,
        ))
    }
}

#[dyn_dispatch_hint]
impl Intercept for MetricsInterceptor {
    fn name(&self) -> &'static str {
        "MetricsInterceptor"
    }

    fn read_before_execution(
        &self,
        _context: &aws_smithy_runtime_api::client::interceptors::context::BeforeSerializationInterceptorContextRef<'_>,
        cfg: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<(), aws_smithy_runtime_api::box_error::BoxError> {
        // No instruments means metrics are off for this request. The other hooks key off the
        // `MeasurementsContainer`, so not storing it turns them into no-ops as well.
        if cfg.load::<OperationTelemetry>().is_none() {
            return Ok(());
        }
        cfg.interceptor_state().store_put(MeasurementsContainer {
            call_start: self.time_source.now(),
            attempts: 0,
            attempt_start: SystemTime::UNIX_EPOCH,
            attempt_capture: None,
        });

        Ok(())
    }

    fn read_after_execution(
        &self,
        context: &aws_smithy_runtime_api::client::interceptors::context::FinalizerInterceptorContextRef<'_>,
        _runtime_components: &aws_smithy_runtime_api::client::runtime_components::RuntimeComponents,
        cfg: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<(), aws_smithy_runtime_api::box_error::BoxError> {
        let Some((measurements, instruments)) = self.get_measurements_and_instruments(cfg) else {
            return Ok(());
        };

        let attributes = self.get_attrs_from_cfg(cfg);

        if let Some(mut attrs) = attributes {
            // The outcome is only known at the finalizer, so it is set here rather than in
            // `get_attrs_from_cfg` (which also serves the per-attempt path).
            add_outcome_attrs(&mut attrs, context);

            // Transferred byte sizes are recorded on their own instruments by the byte
            // interceptor (see `telemetry_bytes`), not as attributes on the duration histogram.

            let call_end = self.time_source.now();
            let call_duration = call_end.duration_since(measurements.call_start);
            if let Ok(elapsed) = call_duration {
                instruments
                    .operation_duration
                    .record(elapsed.as_secs_f64(), Some(&attrs), None);
            }
        }

        Ok(())
    }

    fn read_before_attempt(
        &self,
        _context: &aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextRef<'_>,
        _runtime_components: &aws_smithy_runtime_api::client::runtime_components::RuntimeComponents,
        cfg: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<(), aws_smithy_runtime_api::box_error::BoxError> {
        let Some(measurements) = cfg.get_mut::<MeasurementsContainer>() else {
            return Ok(());
        };

        measurements.attempts += 1;
        measurements.attempt_start = self.time_source.now();
        measurements.attempt_capture = None;

        Ok(())
    }

    fn modify_before_transmit(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &aws_smithy_runtime_api::client::runtime_components::RuntimeComponents,
        _cfg: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<(), aws_smithy_runtime_api::box_error::BoxError> {
        // Installed even when metrics are off: the capture is provider-neutral, and other
        // interceptors may read what the HTTP client records in it.
        if context
            .request()
            .extension::<CaptureHttpAttemptTelemetry>()
            .is_none()
        {
            context
                .request_mut()
                .add_extension(CaptureHttpAttemptTelemetry::new());
        }
        Ok(())
    }

    fn read_before_transmit(
        &self,
        context: &aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextRef<'_>,
        _runtime_components: &aws_smithy_runtime_api::client::runtime_components::RuntimeComponents,
        cfg: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<(), aws_smithy_runtime_api::box_error::BoxError> {
        let Some(measurements) = cfg.get_mut::<MeasurementsContainer>() else {
            return Ok(());
        };
        measurements.attempt_capture = context
            .request()
            .extension::<CaptureHttpAttemptTelemetry>()
            .cloned();
        Ok(())
    }

    fn read_after_attempt(
        &self,
        _context: &aws_smithy_runtime_api::client::interceptors::context::FinalizerInterceptorContextRef<'_>,
        _runtime_components: &aws_smithy_runtime_api::client::runtime_components::RuntimeComponents,
        cfg: &mut aws_smithy_types::config_bag::ConfigBag,
    ) -> Result<(), aws_smithy_runtime_api::box_error::BoxError> {
        let (attempts, attempt_start, http_telemetry) = {
            let Some(measurements) = cfg.get_mut::<MeasurementsContainer>() else {
                return Ok(());
            };
            (
                measurements.attempts,
                measurements.attempt_start,
                measurements
                    .attempt_capture
                    .take()
                    .map(|capture| capture.get()),
            )
        };
        let Some(instruments) = cfg.load::<OperationTelemetry>() else {
            return Ok(());
        };

        let attempt_end = self.time_source.now();
        let attempt_duration = attempt_end.duration_since(attempt_start);
        let attributes = self.get_attrs_from_cfg(cfg);

        if let Some(http_telemetry) = http_telemetry {
            instruments.record_connection_acquisition(&http_telemetry);
        }

        if let (Ok(elapsed), Some(mut attrs)) = (attempt_duration, attributes) {
            attrs.set("attempt", AttributeValue::I64(attempts.into()));

            instruments
                .attempt_duration
                .record(elapsed.as_secs_f64(), Some(&attrs), None);
        }
        Ok(())
    }
}

/// `provider_name()` of the meter provider behind the default (no-op) [`TelemetryProvider`].
/// A provider reporting this name discards every measurement, so no metrics are collected for it
/// (see [`ProvideMeter::provider_name`](aws_smithy_observability::meter::ProvideMeter::provider_name)).
const NOOP_METER_PROVIDER_NAME: &str = "noop";

/// Runtime plugin that adds an interceptor for collecting metrics
#[derive(Debug)]
pub struct MetricsRuntimePlugin {
    scope: &'static str,
    metadata: Option<Metadata>,
    // The metrics interceptors only hold the time source, so the components are built once
    // instead of on every request.
    runtime_components: RuntimeComponentsBuilder,
    // The instruments layer for the current global telemetry provider. Runtime plugins are
    // applied on every request, and OTel instruments are meant to be created once, so the
    // layer is rebuilt only when the global provider is replaced.
    config_cache: ConfigCache,
    // What `config` returns when the global provider is the no-op one: the metadata alone.
    metadata_only_config: Option<FrozenLayer>,
}

impl Default for MetricsRuntimePlugin {
    fn default() -> Self {
        Self::new("", SharedTimeSource::default(), None)
    }
}

impl MetricsRuntimePlugin {
    /// Create a [MetricsRuntimePluginBuilder]
    pub fn builder() -> MetricsRuntimePluginBuilder {
        MetricsRuntimePluginBuilder::default()
    }

    fn new(scope: &'static str, time_source: SharedTimeSource, metadata: Option<Metadata>) -> Self {
        let runtime_components = RuntimeComponentsBuilder::new("Metrics")
            .with_interceptor(SharedInterceptor::permanent(MetricsInterceptor::new(
                time_source,
            )))
            // Counts transferred bytes into the bag for the metrics interceptor to read.
            .with_interceptor(SharedInterceptor::permanent(
                crate::client::telemetry_bytes::TelemetryBytesInterceptor,
            ));
        let metadata_only_config = metadata.as_ref().map(|metadata| {
            let mut cfg = Layer::new("Metrics");
            cfg.store_put(metadata.clone());
            cfg.freeze()
        });
        Self {
            scope,
            metadata,
            runtime_components,
            config_cache: ConfigCache::default(),
            metadata_only_config,
        }
    }

    fn build_config(&self, provider: &TelemetryProvider) -> FrozenLayer {
        let mut cfg = Layer::new("Metrics");
        cfg.store_put(OperationTelemetry::new(provider, self.scope));

        if let Some(metadata) = &self.metadata {
            cfg.store_put(metadata.clone());
        }

        cfg.freeze()
    }
}

/// What `config` returns for a provider, and a [`Weak`] to that provider.
///
/// The `Weak` does not keep the provider alive. It keeps the provider's allocation, so no later
/// provider can share its address and [`is_current_telemetry_provider`] cannot mistake one for
/// the other.
struct Entry {
    provider: Weak<TelemetryProvider>,
    /// `None` for the no-op provider: no instruments.
    layer: Option<FrozenLayer>,
}

impl Entry {
    fn new(provider: &Arc<TelemetryProvider>, layer: Option<FrozenLayer>) -> Self {
        Self {
            provider: Arc::downgrade(provider),
            layer,
        }
    }

    fn is_current(&self) -> bool {
        is_current_telemetry_provider(&self.provider)
    }
}

/// A cache hit.
enum Cached {
    /// The current provider is the no-op one.
    Noop,
    /// The instruments layer for the current provider.
    Instruments(FrozenLayer),
}

/// What `config` has learned about the providers it has seen.
///
/// Every request reads this, so a hit must not take a lock: under contention, even an
/// uncontended-looking mutex or read lock here costs more than the rest of the plugin.
/// - `first_noop` is the first no-op provider this plugin saw, normally the default provider.
/// - `first` holds the instruments layer for the first real provider this plugin built for.
/// - Both are set once, then read with a single atomic load. A hit on either is that load plus
///   [`is_current_telemetry_provider`]. This is the steady state for an application that installs
///   its provider once, whether before or after its first request.
/// - `latest` holds any later provider, behind a mutex. Only clients whose provider is replaced
///   again after that use it.
///
/// After a swap, `first` keeps the old provider's instrument handles until the plugin is dropped,
/// but never records into them, and it does not keep the provider alive.
#[derive(Default)]
struct ConfigCache {
    first_noop: OnceLock<Weak<TelemetryProvider>>,
    first: OnceLock<Entry>,
    latest: Mutex<Option<Entry>>,
}

impl std::fmt::Debug for ConfigCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigCache").finish_non_exhaustive()
    }
}

impl ConfigCache {
    fn lock(&self) -> MutexGuard<'_, Option<Entry>> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self) -> Option<Cached> {
        let first_noop = self.first_noop.get();
        if first_noop.is_some_and(is_current_telemetry_provider) {
            return Some(Cached::Noop);
        }
        let first = self.first.get();
        if let Some(Entry {
            layer: Some(layer), ..
        }) = first.filter(|first| first.is_current())
        {
            return Some(Cached::Instruments(layer.clone()));
        }
        // `latest` is only written once `first_noop` or `first` is set.
        if first_noop.is_none() && first.is_none() {
            return None;
        }
        match self.lock().as_ref().filter(|latest| latest.is_current())? {
            Entry { layer: None, .. } => Some(Cached::Noop),
            Entry {
                layer: Some(layer), ..
            } => Some(Cached::Instruments(layer.clone())),
        }
    }

    fn set_noop(&self, provider: &Arc<TelemetryProvider>) {
        let weak = Arc::downgrade(provider);
        if Weak::ptr_eq(self.first_noop.get_or_init(|| weak.clone()), &weak) {
            return;
        }
        self.set_latest(Entry::new(provider, None));
    }

    fn set(&self, provider: &Arc<TelemetryProvider>, layer: FrozenLayer) {
        let mut entry = Some(Entry::new(provider, Some(layer)));
        let first = self
            .first
            .get_or_init(|| entry.take().expect("not taken yet"));
        match entry {
            None => {}
            Some(entry) if Weak::ptr_eq(&first.provider, &entry.provider) => {}
            Some(entry) => self.set_latest(entry),
        }
    }

    fn set_latest(&self, entry: Entry) {
        let replaced = self.lock().replace(entry);
        // The previous provider's instruments are dropped here, after the lock is released.
        drop(replaced);
    }
}

impl RuntimePlugin for MetricsRuntimePlugin {
    fn runtime_components(
        &self,
        _current_components: &RuntimeComponentsBuilder,
    ) -> Cow<'_, RuntimeComponentsBuilder> {
        Cow::Borrowed(&self.runtime_components)
    }

    fn config(&self) -> Option<FrozenLayer> {
        match self.config_cache.get() {
            Some(Cached::Noop) => self.metadata_only_config.clone(),
            Some(Cached::Instruments(layer)) => Some(layer),
            None => self.refresh_config(),
        }
    }
}

impl MetricsRuntimePlugin {
    #[cold]
    fn refresh_config(&self) -> Option<FrozenLayer> {
        let Ok(provider) = get_telemetry_provider() else {
            // The global provider is being replaced right now. Skip metrics for this request.
            return self.metadata_only_config.clone();
        };
        // Everything recorded through the default no-op provider is discarded. Leaving the
        // instruments out of the bag makes the metrics interceptors skip the request: no
        // timestamps, no attribute maps, no request and response body wrappers.
        if provider.meter_provider().provider_name() == NOOP_METER_PROVIDER_NAME {
            self.config_cache.set_noop(&provider);
            return self.metadata_only_config.clone();
        }
        let layer = self.build_config(&provider);
        self.config_cache.set(&provider, layer.clone());
        Some(layer)
    }
}

/// Builder for [MetricsRuntimePlugin]
#[derive(Debug, Default)]
pub struct MetricsRuntimePluginBuilder {
    scope: Option<&'static str>,
    time_source: Option<SharedTimeSource>,
    metadata: Option<Metadata>,
}

impl MetricsRuntimePluginBuilder {
    /// Set the scope for the metrics
    pub fn with_scope(mut self, scope: &'static str) -> Self {
        self.scope = Some(scope);
        self
    }

    /// Set the [TimeSource] for the metrics
    pub fn with_time_source(mut self, time_source: impl TimeSource + 'static) -> Self {
        self.time_source = Some(SharedTimeSource::new(time_source));
        self
    }

    /// Set the [Metadata] for the metrics.
    ///
    /// Note: the Metadata is optional, most operations set it themselves, but this is useful
    /// for operations that do not, like some of the credential providers.
    pub fn with_metadata(mut self, metadata: Metadata) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Build a [MetricsRuntimePlugin]
    pub fn build(
        self,
    ) -> Result<MetricsRuntimePlugin, aws_smithy_runtime_api::box_error::BoxError> {
        if let Some(scope) = self.scope {
            Ok(MetricsRuntimePlugin::new(
                scope,
                self.time_source.unwrap_or_default(),
                self.metadata,
            ))
        } else {
            Err("Scope is required for MetricsRuntimePlugin.".into())
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use aws_smithy_async::time::SystemTimeSource;
    use aws_smithy_runtime_api::client::connection::ConnectionMetadata;
    use aws_smithy_runtime_api::client::http::telemetry::{
        ConnectionAcquisitionTelemetry, ConnectionUsage,
    };
    use aws_smithy_runtime_api::client::interceptors::context::{Input, InterceptorContext};
    use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
    use aws_smithy_types::config_bag::ConfigBag;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct RecordingHistogram {
        records: Mutex<Vec<(f64, Option<Attributes>)>>,
    }

    impl RecordingHistogram {
        fn only_record(&self) -> (f64, Option<Attributes>) {
            let records = self.records.lock().unwrap();
            assert_eq!(records.len(), 1);
            records[0].clone()
        }

        fn record_count(&self) -> usize {
            self.records.lock().unwrap().len()
        }
    }

    impl Histogram for RecordingHistogram {
        fn record(
            &self,
            value: f64,
            attributes: Option<&Attributes>,
            _context: Option<&dyn aws_smithy_observability::Context>,
        ) {
            self.records
                .lock()
                .unwrap()
                .push((value, attributes.cloned()));
        }
    }

    fn interceptor() -> MetricsInterceptor {
        MetricsInterceptor::new(SharedTimeSource::new(SystemTimeSource::new()))
    }

    fn cfg_with(layer: Layer) -> ConfigBag {
        ConfigBag::of_layers(vec![layer])
    }

    fn string_attr<'a>(attrs: &'a Attributes, key: &str) -> Option<&'a str> {
        match attrs.get(key) {
            Some(AttributeValue::String(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    #[test]
    fn base_attrs_are_service_and_method() {
        let mut layer = Layer::new("test");
        layer.store_put(Metadata::new("GetObject", "S3"));

        let attrs = interceptor()
            .get_attrs_from_cfg(&cfg_with(layer))
            .expect("metadata present");

        assert_eq!(Some("S3"), string_attr(&attrs, "rpc.service"));
        assert_eq!(Some("GetObject"), string_attr(&attrs, "rpc.method"));
    }

    #[test]
    fn no_attrs_without_metadata() {
        // Nothing to key the metric on, so no attributes are produced.
        assert!(interceptor()
            .get_attrs_from_cfg(&cfg_with(Layer::new("test")))
            .is_none());
    }

    fn test_instruments(acquisition: Arc<RecordingHistogram>) -> OperationTelemetry {
        let ignored: Arc<dyn Histogram> = Arc::new(RecordingHistogram::default());
        OperationTelemetry {
            operation_duration: ignored.clone(),
            attempt_duration: ignored.clone(),
            connection_acquisition_duration: acquisition,
            request_body_size: ignored.clone(),
            response_body_size: ignored,
        }
    }

    fn install_measurements(cfg: &mut ConfigBag) {
        cfg.interceptor_state().store_put(MeasurementsContainer {
            call_start: SystemTime::UNIX_EPOCH,
            attempts: 0,
            attempt_start: SystemTime::UNIX_EPOCH,
            attempt_capture: None,
        });
    }

    #[test]
    fn before_transmit_adopts_an_existing_attempt_capture() {
        let runtime_components = RuntimeComponentsBuilder::for_tests().build().unwrap();
        let mut context = InterceptorContext::new(Input::doesnt_matter());
        context.set_request(HttpRequest::empty());
        let mut cfg = cfg_with(Layer::new("test"));
        install_measurements(&mut cfg);
        let caller_capture = CaptureHttpAttemptTelemetry::new();
        context
            .request_mut()
            .unwrap()
            .add_extension(caller_capture.clone());

        interceptor()
            .modify_before_transmit(&mut (&mut context).into(), &runtime_components, &mut cfg)
            .unwrap();
        interceptor()
            .read_before_transmit(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();

        let request_capture = context
            .request()
            .unwrap()
            .extension::<CaptureHttpAttemptTelemetry>()
            .expect("request capture");
        request_capture.record_connector_call_duration(std::time::Duration::from_millis(4));
        assert_eq!(
            cfg.load::<MeasurementsContainer>()
                .and_then(|measurements| measurements.attempt_capture.as_ref())
                .expect("attempt capture")
                .get()
                .connector_call_duration(),
            Some(std::time::Duration::from_millis(4))
        );
        assert_eq!(
            caller_capture.get().connector_call_duration(),
            Some(std::time::Duration::from_millis(4))
        );
    }

    #[test]
    fn before_transmit_adopts_the_final_replacement_capture() {
        let runtime_components = RuntimeComponentsBuilder::for_tests().build().unwrap();
        let mut context = InterceptorContext::new(Input::doesnt_matter());
        context.set_request(HttpRequest::empty());
        let mut cfg = cfg_with(Layer::new("test"));
        install_measurements(&mut cfg);

        interceptor()
            .modify_before_transmit(&mut (&mut context).into(), &runtime_components, &mut cfg)
            .unwrap();
        let replacement = CaptureHttpAttemptTelemetry::new();
        context
            .request_mut()
            .unwrap()
            .add_extension(replacement.clone());
        interceptor()
            .read_before_transmit(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();

        replacement.record_connector_call_duration(std::time::Duration::from_millis(6));
        assert_eq!(
            cfg.load::<MeasurementsContainer>()
                .and_then(|measurements| measurements.attempt_capture.as_ref())
                .expect("attempt capture")
                .get()
                .connector_call_duration(),
            Some(std::time::Duration::from_millis(6))
        );
    }

    #[test]
    fn attempt_capture_is_consumed_once_and_cleared_before_retry() {
        let runtime_components = RuntimeComponentsBuilder::for_tests().build().unwrap();
        let acquisition = Arc::new(RecordingHistogram::default());
        let mut layer = Layer::new("test");
        layer.store_put(Metadata::new("GetObject", "S3"));
        layer.store_put(test_instruments(acquisition.clone()));
        let mut cfg = cfg_with(layer);
        install_measurements(&mut cfg);
        let mut context = InterceptorContext::new(Input::doesnt_matter());
        context.set_request(HttpRequest::empty());
        let metrics = interceptor();

        metrics
            .read_before_attempt(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        metrics
            .modify_before_transmit(&mut (&mut context).into(), &runtime_components, &mut cfg)
            .unwrap();
        metrics
            .read_before_transmit(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        context
            .request()
            .unwrap()
            .extension::<CaptureHttpAttemptTelemetry>()
            .expect("request capture")
            .record_connection_selection(
                ConnectionAcquisitionTelemetry::new(
                    std::time::Duration::from_millis(3),
                    ConnectionUsage::Fresh,
                ),
                ConnectionMetadata::builder()
                    .proxied(false)
                    .poison_fn(|| {})
                    .build(),
            );
        metrics
            .read_after_attempt(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        assert_eq!(acquisition.record_count(), 1);

        metrics
            .read_before_attempt(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        metrics
            .read_after_attempt(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        assert_eq!(
            acquisition.record_count(),
            1,
            "a pre-transmit retry halt must not repeat the prior acquisition"
        );
    }

    #[test]
    fn records_connection_acquisition_without_attributes() {
        let acquisition = Arc::new(RecordingHistogram::default());
        let instruments = test_instruments(acquisition.clone());
        let capture = CaptureHttpAttemptTelemetry::new();
        capture.record_connector_call_duration(std::time::Duration::from_millis(7));
        capture.record_connection_selection(
            ConnectionAcquisitionTelemetry::new(
                std::time::Duration::from_millis(3),
                ConnectionUsage::Reused,
            ),
            ConnectionMetadata::builder()
                .proxied(false)
                .poison_fn(|| {})
                .build(),
        );
        instruments.record_connection_acquisition(&capture.get());

        let (acquisition_value, acquisition_attrs) = acquisition.only_record();
        assert_eq!(
            acquisition_value,
            std::time::Duration::from_millis(3).as_secs_f64()
        );
        assert!(acquisition_attrs.is_none());
    }

    #[test]
    fn emitted_members_are_merged_onto_attrs() {
        let mut captured = CapturedTelemetryAttributes::new();
        captured.insert("Bucket", "my-bucket");

        let mut layer = Layer::new("test");
        layer.store_put(Metadata::new("GetObject", "S3"));
        layer.store_put(captured);
        layer.store_put(RequestedTelemetryAttributes::new(["Bucket"]));

        let attrs = interceptor()
            .get_attrs_from_cfg(&cfg_with(layer))
            .expect("metadata present");

        // The emitted input member rides alongside the built-in rpc.* attributes.
        assert_eq!(Some("my-bucket"), string_attr(&attrs, "Bucket"));
        assert_eq!(Some("S3"), string_attr(&attrs, "rpc.service"));
    }

    #[test]
    fn capture_only_members_are_not_emitted() {
        // A value captured for in-process reads must not land on the metric.
        let mut captured = CapturedTelemetryAttributes::new();
        captured.insert("Prefix", "logs/");

        let mut requested = RequestedTelemetryAttributes::default();
        requested.capture_only(["Prefix"]);

        let mut layer = Layer::new("test");
        layer.store_put(Metadata::new("GetObject", "S3"));
        layer.store_put(captured);
        layer.store_put(requested);

        let attrs = interceptor()
            .get_attrs_from_cfg(&cfg_with(layer))
            .expect("metadata present");

        assert!(
            attrs.get("Prefix").is_none(),
            "capture-only member must not be emitted on the metric"
        );
    }

    #[test]
    fn nothing_captured_leaves_only_base_attrs() {
        // Opt-in is off by default: an empty capture set adds nothing.
        let mut layer = Layer::new("test");
        layer.store_put(Metadata::new("GetObject", "S3"));
        layer.store_put(CapturedTelemetryAttributes::new());

        let attrs = interceptor()
            .get_attrs_from_cfg(&cfg_with(layer))
            .expect("metadata present");

        assert_eq!(Some("GetObject"), string_attr(&attrs, "rpc.method"));
        assert!(attrs.get("Bucket").is_none());
    }

    // --- add_outcome_attrs (the `status` dimension) ---

    use aws_smithy_runtime_api::client::interceptors::context::{Error, Output};
    use aws_smithy_runtime_api::client::orchestrator::OrchestratorError;
    use aws_smithy_runtime_api::client::result::ConnectorError;
    use aws_smithy_runtime_api::http::{Response, StatusCode};
    use aws_smithy_types::body::SdkBody;

    fn i64_attr(attrs: &Attributes, key: &str) -> Option<i64> {
        match attrs.get(key) {
            Some(AttributeValue::I64(v)) => Some(*v),
            _ => None,
        }
    }

    #[test]
    fn outcome_on_success_has_status_code_and_no_error_type() {
        let mut ctx = InterceptorContext::new(Input::doesnt_matter());
        ctx.set_output_or_error(Ok(Output::doesnt_matter()));
        ctx.set_response(Response::new(
            StatusCode::try_from(200).unwrap(),
            SdkBody::empty(),
        ));

        let mut attrs = Attributes::new();
        add_outcome_attrs(&mut attrs, &(&ctx).into());

        // error.type is absent on success (OTel convention); status code is present.
        assert!(attrs.get("error.type").is_none());
        assert_eq!(Some(200), i64_attr(&attrs, "http.status_code"));
    }

    #[test]
    fn outcome_on_failure_sets_error_type_category() {
        let mut ctx = InterceptorContext::new(Input::doesnt_matter());
        ctx.set_output_or_error(Err(OrchestratorError::connector(ConnectorError::io(
            "boom".into(),
        ))));

        let mut attrs = Attributes::new();
        add_outcome_attrs(&mut attrs, &(&ctx).into());

        // A connector error maps to the `connector` category.
        assert_eq!(Some("connector"), string_attr(&attrs, "error.type"));
    }

    #[test]
    fn outcome_without_response_omits_status_code() {
        let mut ctx: InterceptorContext<Input, Output, Error> =
            InterceptorContext::new(Input::doesnt_matter());
        ctx.set_output_or_error(Err(OrchestratorError::connector(ConnectorError::io(
            "boom".into(),
        ))));

        let mut attrs = Attributes::new();
        add_outcome_attrs(&mut attrs, &(&ctx).into());

        // No response reached us, so there is no HTTP status code to record.
        assert!(attrs.get("http.status_code").is_none());
        assert_eq!(Some("connector"), string_attr(&attrs, "error.type"));
    }

    #[test]
    fn hooks_do_nothing_without_instruments() {
        // The layout the plugin produces under the no-op provider: metadata, no instruments.
        let runtime_components = RuntimeComponentsBuilder::for_tests().build().unwrap();
        let mut layer = Layer::new("test");
        layer.store_put(Metadata::new("GetObject", "S3"));
        let mut cfg = cfg_with(layer);
        let mut context = InterceptorContext::new(Input::doesnt_matter());
        context.set_request(HttpRequest::empty());
        let metrics = interceptor();

        metrics
            .read_before_execution(&(&context).into(), &mut cfg)
            .unwrap();
        metrics
            .read_before_attempt(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        metrics
            .modify_before_transmit(&mut (&mut context).into(), &runtime_components, &mut cfg)
            .unwrap();
        metrics
            .read_before_transmit(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        metrics
            .read_after_attempt(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();
        metrics
            .read_after_execution(&(&context).into(), &runtime_components, &mut cfg)
            .unwrap();

        assert!(cfg.load::<MeasurementsContainer>().is_none());
        // The provider-neutral attempt capture is still installed for other readers.
        assert!(context
            .request()
            .unwrap()
            .extension::<CaptureHttpAttemptTelemetry>()
            .is_some());
    }

    #[test]
    fn noop_provider_config_keeps_metadata_and_leaves_out_instruments() {
        // Nothing in this crate's unit tests replaces the global provider, so it is the no-op one.
        let plugin = MetricsRuntimePlugin::builder()
            .with_scope("test")
            .with_metadata(Metadata::new("GetObject", "S3"))
            .build()
            .unwrap();
        let mut cfg = ConfigBag::base();
        cfg.push_shared_layer(plugin.config().expect("metadata layer"));
        assert!(cfg.load::<OperationTelemetry>().is_none());
        assert_eq!(
            Some("GetObject"),
            cfg.load::<Metadata>().map(|md| md.name())
        );

        let plugin = MetricsRuntimePlugin::builder()
            .with_scope("test")
            .build()
            .unwrap();
        assert!(plugin.config().is_none());
    }

    #[test]
    fn config_cache_answers_for_the_current_provider_only() {
        // Nothing in this crate's unit tests replaces the global provider, so it is the no-op one.
        let current = get_telemetry_provider().unwrap();
        let other = Arc::new(TelemetryProvider::default());
        let cache = ConfigCache::default();
        assert!(cache.get().is_none());

        // A layer built for a provider that is not the global one is never returned.
        cache.set(&other, Layer::new("other").freeze());
        assert!(cache.get().is_none());

        cache.set_noop(&current);
        assert!(matches!(cache.get(), Some(Cached::Noop)));

        // Dropping the other provider does not let its cache entry match anything.
        drop(other);
        assert!(matches!(cache.get(), Some(Cached::Noop)));
    }
}
