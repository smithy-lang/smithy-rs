/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::task::Context;
use std::task::Poll;

use metrique::AppendAndCloseOnDrop;
use pin_project_lite::pin_project;
use tower::Service;

use crate::default::DefaultMetrics;
use crate::default::DefaultMetricsConfig;
use crate::default::SmithyMetrics;
use crate::pool::SmithyMetricsPool;
use crate::traits::MetricsEntry;
use crate::traits::ThreadSafeEntrySink;
use crate::types::HttpRequest;
use crate::types::HttpResponse;
use aws_smithy_http_server::metrics::RequestExt;

/// A request's metrics entry, shared by the response future and the request's finish callback,
/// which records the default metrics and emits it.
///
/// The entry is emitted when it is taken out and dropped by the finish callback, or otherwise when
/// the last reference is dropped.
type SharedEntry<Entry, Sink> = Arc<Mutex<Option<AppendAndCloseOnDrop<Entry, Sink>>>>;

pin_project! {
    /// Future returned by [`MetricsLayerService`].
    #[doc(hidden)]
    pub struct MetricsLayerServiceFuture<F, Entry, Sink>
    where
        Entry: MetricsEntry,
        Sink: ThreadSafeEntrySink<Entry>,
    {
        #[pin]
        inner: F,
        // Keeps the entry alive until the response is ready, in case the request's finish
        // callback is dropped sooner.
        _metrics: SharedEntry<Entry, Sink>,
    }
}

impl<F, Entry, Sink> Future for MetricsLayerServiceFuture<F, Entry, Sink>
where
    F: Future,
    Entry: MetricsEntry,
    Sink: ThreadSafeEntrySink<Entry>,
{
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.project().inner.poll(cx)
    }
}

/// Tower service that publishes a metrics entry for each request.
///
/// Created by [`MetricsLayer`](crate::layer::MetricsLayer).
pub struct MetricsLayerService<Ser, Entry, Sink> {
    pub(crate) inner: Ser,
    pub(crate) sink: Sink,
    pub(crate) default_metrics_config: DefaultMetricsConfig,
    pub(crate) _entry: PhantomData<fn() -> Entry>,
}

impl<Ser, Entry, Sink> Clone for MetricsLayerService<Ser, Entry, Sink>
where
    Ser: Clone,
    Sink: Clone,
{
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            sink: self.sink.clone(),
            default_metrics_config: self.default_metrics_config.clone(),
            _entry: PhantomData,
        }
    }
}

impl<Ser, Entry, Sink> Service<HttpRequest> for MetricsLayerService<Ser, Entry, Sink>
where
    Ser: Service<HttpRequest, Response = HttpResponse> + Clone,
    Ser::Future: Send + 'static,
    Entry: MetricsEntry,
    Sink: ThreadSafeEntrySink<Entry> + Clone,
{
    type Response = Ser::Response;
    type Error = Ser::Error;
    type Future = MetricsLayerServiceFuture<Ser::Future, Entry, Sink>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: HttpRequest) -> Self::Future {
        let mut entry = Entry::from(SmithyMetrics::new());

        // Middleware, operation handlers and libraries that hold the request contribute their
        // metrics to this request's entry through the pool.
        let pool_handle = entry.as_mut().metrics_pool.handle();
        req.extensions_mut()
            .insert(SmithyMetricsPool::new(pool_handle));

        let metrics: SharedEntry<Entry, Sink> = Arc::new(Mutex::new(Some(
            metrique::append_and_close(entry, self.sink.clone()),
        )));
        let config = self.default_metrics_config.clone();
        req.on_finish({
            let metrics = metrics.clone();
            move |request_metrics| {
                // Without standard metrics (disabled, or the request never reached the service),
                // the entry is left in place. It's emitted once both this callback and the
                // layer's future have been dropped.
                let Some(request_metrics) = request_metrics else {
                    return;
                };
                let entry = metrics
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                if let Some(mut entry) = entry {
                    (*entry).as_mut().default_metrics =
                        DefaultMetrics::new(&request_metrics, &config);
                    // Emits the entry.
                    drop(entry);
                }
            }
        });

        MetricsLayerServiceFuture {
            inner: self.inner.call(req),
            _metrics: metrics,
        }
    }
}
