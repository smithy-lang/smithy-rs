/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::fmt::Debug;
use std::marker::PhantomData;

use metrique::DefaultSink;
use metrique::ServiceMetrics;
use metrique_writer::GlobalEntrySink;

use crate::default::DefaultMetricsConfig;
use crate::default::SmithyMetrics;
use crate::layer::MetricsLayer;
use crate::traits::MetricsEntry;
use crate::traits::ThreadSafeEntrySink;

/// Builder for a [`MetricsLayer`].
///
/// Created by [`MetricsLayer::builder()`].
pub struct MetricsLayerBuilder<Entry = SmithyMetrics, Sink = DefaultSink> {
    sink: Sink,
    default_metrics_config: DefaultMetricsConfig,
    _entry: PhantomData<fn() -> Entry>,
}

impl<Entry, Sink: Debug> Debug for MetricsLayerBuilder<Entry, Sink> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetricsLayerBuilder")
            .field("sink", &self.sink)
            .field("default_metrics_config", &self.default_metrics_config)
            .finish()
    }
}

impl MetricsLayerBuilder {
    pub(crate) fn new() -> Self {
        Self {
            // Resolved on each append, so that a sink only needs to be attached to
            // `ServiceMetrics` before the first entry is published.
            sink: DefaultSink::lazy(|| Some(ServiceMetrics::sink())),
            default_metrics_config: DefaultMetricsConfig::default(),
            _entry: PhantomData,
        }
    }
}

impl<Entry, Sink> MetricsLayerBuilder<Entry, Sink> {
    /// Sets the type of the metrics entry published for each request.
    ///
    /// Defaults to [`SmithyMetrics`]. Use [`custom_metrics!`](crate::custom_metrics) to define an
    /// entry type with its own container-level `#[metrics(...)]` attributes.
    pub fn entry<NewEntry>(self) -> MetricsLayerBuilder<NewEntry, Sink> {
        MetricsLayerBuilder {
            sink: self.sink,
            default_metrics_config: self.default_metrics_config,
            _entry: PhantomData,
        }
    }

    /// Sets the sink entries are published to.
    ///
    /// Defaults to the global [`ServiceMetrics`] sink.
    pub fn sink<NewSink>(self, sink: NewSink) -> MetricsLayerBuilder<Entry, NewSink> {
        MetricsLayerBuilder {
            sink,
            default_metrics_config: self.default_metrics_config,
            _entry: PhantomData,
        }
    }

    /// Disable all default metrics.
    ///
    /// This only stops this layer from publishing them: it does not affect their collection,
    /// which is enabled by the generated service config builder's `enable_standard_metrics()`
    /// method, or their availability to other middleware.
    pub fn disable_default_metrics(mut self) -> Self {
        self.default_metrics_config.disable_all = true;
        self
    }

    /// Disable the default `smithy_server_outstanding_requests` metric
    pub fn disable_default_outstanding_requests_metric(mut self) -> Self {
        self.default_metrics_config.disable_outstanding_requests = true;
        self
    }

    /// Disable the default `smithy_server_request_id` metric
    pub fn disable_default_request_id_metric(mut self) -> Self {
        self.default_metrics_config.disable_request_id = true;
        self
    }

    /// Disable the default `smithy_server_operation` metric
    pub fn disable_default_operation_metric(mut self) -> Self {
        self.default_metrics_config.disable_operation = true;
        self
    }

    /// Disable the default `smithy_server_service` metric
    pub fn disable_default_service_metric(mut self) -> Self {
        self.default_metrics_config.disable_service = true;
        self
    }

    /// Disable the default `smithy_server_service_version` metric
    pub fn disable_default_service_version_metric(mut self) -> Self {
        self.default_metrics_config.disable_service_version = true;
        self
    }

    /// Disable the default `smithy_server_http_status_code` metric
    pub fn disable_default_http_status_code_metric(mut self) -> Self {
        self.default_metrics_config.disable_http_status_code = true;
        self
    }

    /// Disable the default `smithy_server_success` metric
    pub fn disable_default_success_metric(mut self) -> Self {
        self.default_metrics_config.disable_success = true;
        self
    }

    /// Disable the default `smithy_server_client_error` metric
    pub fn disable_default_client_error_metric(mut self) -> Self {
        self.default_metrics_config.disable_client_error = true;
        self
    }

    /// Disable the default `smithy_server_server_error` metric
    pub fn disable_default_server_error_metric(mut self) -> Self {
        self.default_metrics_config.disable_server_error = true;
        self
    }

    /// Disable the default `smithy_server_internal_server_error` metric
    pub fn disable_default_internal_server_error_metric(mut self) -> Self {
        self.default_metrics_config.disable_internal_server_error = true;
        self
    }

    /// Disable the default `smithy_server_total_time` metric
    pub fn disable_default_total_time_metric(mut self) -> Self {
        self.default_metrics_config.disable_total_time = true;
        self
    }

    /// Disable the default `smithy_server_processing_time` metric
    pub fn disable_default_processing_time_metric(mut self) -> Self {
        self.default_metrics_config.disable_processing_time = true;
        self
    }

    /// Disable the default `smithy_server_success_processing_time` metric
    pub fn disable_default_success_processing_time_metric(mut self) -> Self {
        self.default_metrics_config.disable_success_processing_time = true;
        self
    }

    /// Disable the default `smithy_server_request_body_read_length` metric
    pub fn disable_default_request_body_read_length_metric(mut self) -> Self {
        self.default_metrics_config.disable_request_body_read_length = true;
        self
    }

    /// Disable the default `smithy_server_response_body_sent_length` metric
    pub fn disable_default_response_body_sent_length_metric(mut self) -> Self {
        self.default_metrics_config
            .disable_response_body_sent_length = true;
        self
    }

    /// Build the [`MetricsLayer`].
    pub fn build(self) -> MetricsLayer<Entry, Sink>
    where
        Entry: MetricsEntry,
        Sink: ThreadSafeEntrySink<Entry> + Clone,
    {
        MetricsLayer {
            sink: self.sink,
            default_metrics_config: self.default_metrics_config,
            _entry: PhantomData,
        }
    }
}
