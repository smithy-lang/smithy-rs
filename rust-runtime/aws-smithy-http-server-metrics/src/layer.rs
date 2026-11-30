/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::fmt::Debug;
use std::marker::PhantomData;

use metrique::DefaultSink;
use tower::Layer;

use crate::default::DefaultMetricsConfig;
use crate::default::SmithyMetrics;
use crate::layer::builder::MetricsLayerBuilder;
use crate::service::MetricsLayerService;
use crate::traits::MetricsEntry;
use crate::traits::ThreadSafeEntrySink;

pub mod builder;

/// A Tower layer that publishes a metrics entry for each request.
///
/// When standard server metrics have been enabled by calling the generated service config builder's
/// `enable_standard_metrics()` method, they are included in the entry.
///
/// The layer stores a [`SmithyMetricsPool`](crate::SmithyMetricsPool) in the request extensions,
/// through which middleware and operation handlers contribute their own metrics to the entry.
///
/// # Usage
///
/// Typically, this should be layered as the outermost middleware layer, so that the rest of the
/// request path has access to the [`SmithyMetricsPool`](crate::SmithyMetricsPool) it stores in the
/// request extensions:
///
/// ```rust,ignore
/// use aws_smithy_http_server_metrics::MetricsLayer;
///
/// let app = MetricsLayer::new().layer(app);
/// ```
///
/// [`MetricsLayer::new`] publishes to metrique's global [`ServiceMetrics`](metrique::ServiceMetrics)
/// sink. To publish to another sink, use [`new_with_sink()`](MetricsLayer::new_with_sink). For
/// further configuration, use [`MetricsLayer::builder()`].
///
/// # Interoperability with other middleware layers
///
/// If another middleware layer between `MetricsLayer` and the Smithy service has the effect of
/// invoking the Smithy service multiple times per request, `MetricsLayer` will only publish metrics
/// relating to the *first* such invocation. To ensure that metrics are published for all
/// invocations, ensure that `MetricsLayer` is *inside* the layer that calls its inner service
/// multiple times.
pub struct MetricsLayer<Entry = SmithyMetrics, Sink = DefaultSink> {
    pub(crate) sink: Sink,
    pub(crate) default_metrics_config: DefaultMetricsConfig,
    pub(crate) _entry: PhantomData<fn() -> Entry>,
}

impl<Entry, Sink: Clone> Clone for MetricsLayer<Entry, Sink> {
    fn clone(&self) -> Self {
        Self {
            sink: self.sink.clone(),
            default_metrics_config: self.default_metrics_config.clone(),
            _entry: PhantomData,
        }
    }
}

impl<Entry, Sink: Debug> Debug for MetricsLayer<Entry, Sink> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetricsLayer")
            .field("sink", &self.sink)
            .field("default_metrics_config", &self.default_metrics_config)
            .finish()
    }
}

impl MetricsLayer {
    /// Creates a `MetricsLayer` that publishes [`SmithyMetrics`] entries to the global
    /// [`ServiceMetrics`](metrique::ServiceMetrics) sink.
    ///
    /// For standard server metrics to be included, the `enable_standard_metrics()` method must be
    /// called on the generated service config builder.
    ///
    /// A sink must be attached to [`ServiceMetrics`](metrique::ServiceMetrics) before the first
    /// entry is published.
    pub fn new() -> Self {
        Self::builder().build()
    }

    /// Creates a new [`MetricsLayerBuilder`] for configuring and building a [`MetricsLayer`].
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let layer = MetricsLayer::builder()
    ///     .entry::<MyMetrics>()
    ///     .sink(my_sink)
    ///     .disable_default_request_id_metric()
    ///     .build();
    /// ```
    pub fn builder() -> MetricsLayerBuilder {
        MetricsLayerBuilder::new()
    }
}

impl Default for MetricsLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl<Sink> MetricsLayer<SmithyMetrics, Sink>
where
    Sink: ThreadSafeEntrySink<SmithyMetrics> + Clone,
{
    /// Creates a `MetricsLayer` that publishes [`SmithyMetrics`] entries to `sink`.
    ///
    /// For standard server metrics to be included, the `enable_standard_metrics()` method must be
    /// called on the generated service config builder.
    pub fn new_with_sink(sink: Sink) -> Self {
        MetricsLayer::builder().sink(sink).build()
    }
}

impl<Ser, Entry, Sink> Layer<Ser> for MetricsLayer<Entry, Sink>
where
    Entry: MetricsEntry,
    Sink: ThreadSafeEntrySink<Entry> + Clone,
{
    type Service = MetricsLayerService<Ser, Entry, Sink>;

    fn layer(&self, inner: Ser) -> Self::Service {
        MetricsLayerService {
            inner,
            sink: self.sink.clone(),
            default_metrics_config: self.default_metrics_config.clone(),
            _entry: PhantomData,
        }
    }
}
