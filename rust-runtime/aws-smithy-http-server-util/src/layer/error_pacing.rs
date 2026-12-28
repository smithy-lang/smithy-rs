/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! A layer that holds back fast server error responses to mitigate the load balancer "black
//! hole" effect.
//!
//! # The problem
//!
//! A faulty host often fails requests much faster than a healthy host serves them. Load
//! balancers that send each request to the host with the fewest requests in progress (for example
//! least-outstanding-requests routing) then see the faulty host as the least busy and send it
//! more and more traffic. Like a black hole, it pulls in a large share of all requests and fails
//! them.
//!
//! [`ErrorPacingLayer`] *paces* server errors: once they become frequent, it holds each fast one
//! back so that it takes about as long as a normal response. The faulty host then looks as busy
//! as the others and gets its normal share of traffic.
//!
//! # When to use it
//!
//! Only when something in front of the service picks hosts by the number of requests in progress,
//! such as a load balancer with least-outstanding-requests routing or a client-side balancer
//! doing the same. With round-robin, random or hash-based routing, holding errors only makes them
//! slower. Least-connections routing gains little when connections are reused (HTTP keep-alive or
//! HTTP/2), because holding a response doesn't change the number of open connections.
//!
//! # Behavior
//!
//! The settings below are set with [`ErrorPacingConfig`]. Neither has a default: the right
//! values depend on the service's latency and traffic, and a wrong guess can slow a busy
//! service's errors enough to back up its callers. Until both are set, the layer holds nothing.
//!
//! - Only responses with a `5xx` status are counted and held. Successes and `4xx` responses pass
//!   through untouched, and so does an `Err` returned by the inner service, which is not counted.
//!   (smithy-rs services return `Err` only in exceptional cases; their errors are responses.)
//! - While the server error rate (see below) is at most `allowed_per_second`, errors pass through
//!   untouched. The threshold is an absolute count, not a fraction of traffic, so a busy, healthy
//!   host with a low error ratio can still pass it. Because the rate reads 0.5 to 1 above the
//!   true rate, set `allowed_per_second` to at least the host's normal peak errors per second
//!   plus 2.
//! - Above the threshold, each server error is held until `min_error_latency` has passed since
//!   this layer's service was called. An error that already took that long is sent at once, but
//!   still counts toward the rate. A `min_error_latency` of zero never holds anything.
//! - A held response carries an [`ErrorPacingDelay`] extension with the time it was held.
//!
//! ## Choosing `min_error_latency`
//!
//! The goal is for an error to keep a request in progress about as long as a success does, as
//! seen by whatever picks hosts. Start a little under the median latency of *successful*
//! responses: held to the median or longer, a faulty host looks busier than its peers and gets
//! less than its share, but every caller waits longer for its error. The setting is one value for
//! the whole service, so if operations have very different latencies, choose for the operations
//! that dominate traffic. Keep it well under client and load balancer timeouts: an error held
//! past a timeout becomes a timeout, and delays the caller's retry.
//!
//! Held responses don't count toward a concurrency limit placed inside this layer (see
//! [Placement](#placement)), so at most about (server errors per second × `min_error_latency`)
//! responses are held at once. Size the setting with the host's worst error rate in mind.
//!
//! # The error rate
//!
//! The rate is roughly the number of server errors in the last second, recent ones weighted
//! more. It is updated on each server error: `rate = 1 + e^(−Δt / 1 s) × rate`, where `Δt` is
//! the time since the previous server error and the one-second time constant is fixed. It
//! includes the error being judged, so it reads a little above the true rate: about the rate +
//! 0.5 for evenly spaced errors, and the rate + 1 for random ones. N errors at the same instant
//! read as N, so a short burst can pass the threshold even when the long-run rate is low.
//!
//! Each error adds 1 to a rate that hasn't decayed all the way to 0, so a server error within
//! about 37 seconds of the previous one reads as more than 1. An `allowed_per_second` of 1
//! therefore holds nearly every server error, and 0 holds every one.
//!
//! Every service a layer creates, and every service created by its clones, shares one estimate.
//! The rate covers the whole service whether the layer wraps the router once or is applied to
//! each operation (for example by a service config's `.layer()` or a plugin).
//!
//! # Placement
//!
//! Service owners choose where this layer goes, and the choice changes what it does:
//!
//! - **Outside any concurrency limit**, or anything else with a fixed number of slots, such as a
//!   connection pool or rate limiter. When an error is held, the inner service's future is
//!   dropped first, so a limit inside this layer gets its permit back before the hold starts.
//!   Placed inside the limit instead, each held error keeps its permit for the whole hold: during
//!   an outage permits fill up with held errors, healthy requests queue or are rejected, and the
//!   rejections are more server errors to hold.
//! - **Outside whatever produces the server errors you want held.** Only responses produced
//!   inside this layer are seen. A load shedder, timeout or panic handler outside it turns
//!   failures into `5xx` responses that are neither counted nor held. Fast `503`s from load
//!   shedding cause the black hole effect too, so usually place this layer outside them.
//! - **Time before this layer isn't counted.** The clock starts when this layer's service is
//!   called, so time spent waiting for a concurrency permit (in this layer's `poll_ready`, or
//!   before the request reaches it), in outer layers, and in routing (if applied per operation)
//!   is not part of `min_error_latency`. A request that queued and then failed fast can take
//!   noticeably longer than `min_error_latency` in total.
//!
//! With tower's `ServiceBuilder` and a smithy-rs service config's `.layer()`, a layer added
//! earlier wraps the ones added after it, so add this one first.
//!
//! Where a service config's `.layer()` puts a layer depends on how the service was generated:
//! some generated services wrap the router with it, and others apply it to each operation after
//! routing. In the second case a concurrency limit added there is also per operation. To hold
//! errors for the whole service regardless, wrap the built service instead:
//! `ErrorPacingLayer::new(config).layer(app)`. Wrapped around the service, a hold also falls
//! outside the server's standard processing-time metric, which measures until the service
//! produces its response.
//!
//! # Metrics
//!
//! With the `metrics` crate feature, the layer adds metrics to the request's entry from
//! `aws-smithy-http-server-metrics`. For each server error it counts, which is every `5xx` once
//! both settings are set, it records:
//!
//! - `error_pacing_delay`: how long the error was held, or zero if it wasn't. The number of
//!   samples is the number of server errors, and the share of non-zero samples is the share held.
//! - `error_pacing_error_rate`: the error rate (see above) the decision was made on, for tuning
//!   `allowed_per_second`.
//!
//! Successes, `4xx` responses and `Err`s record nothing, and neither does a layer that isn't
//! configured. The delay is the planned hold, recorded when the hold starts, so a request
//! cancelled during its hold still records it.
//!
//! The metrics are added through the `SmithyMetricsPool` that `MetricsLayer` puts in the
//! request's extensions, so this layer must be inside `MetricsLayer`.
//! Without one, nothing is recorded. Wrapped around the generated service, a hold is part of the
//! standard `smithy_server_total_time` metric but not `smithy_server_processing_time`.
//!
//! # Requirements
//!
//! Holding uses tokio's timer, so the service must run on a tokio runtime with the time driver
//! enabled (`#[tokio::main]` enables it). Without it, the first held response panics. The timer
//! has millisecond resolution: holds are rounded up to the next millisecond.
//!
//! # Example
//!
//! ```
//! use std::time::Duration;
//!
//! use aws_smithy_http_server_util::layer::error_pacing::{
//!     ErrorPacingConfig, ErrorPacingLayer,
//! };
//! use tower::Layer;
//!
//! # async fn handle(_req: ()) -> Result<http::Response<()>, std::convert::Infallible> {
//! #     Ok(http::Response::new(()))
//! # }
//! let app = tower::service_fn(handle);
//! // Once the error rate reads over 4 a second, hold each fast server error until 20 ms after
//! // the request reached this layer.
//! let config = ErrorPacingConfig::new()
//!     .with_min_error_latency(Duration::from_millis(20))
//!     .with_allowed_per_second(4);
//! let app = ErrorPacingLayer::new(config).layer(app);
//! ```

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{ready, Context, Poll};
use std::time::Duration;

use http::{Request, Response};
use pin_project_lite::pin_project;
use tokio::time::{Instant, Sleep};
use tower::{Layer, Service};

/// How long [`ErrorPacingLayer`] held a response: `min_error_latency` minus the time the inner
/// service took. This is the planned hold; the actual hold is rounded up to the timer's
/// millisecond resolution.
///
/// Inserted into the response's extensions only when the response was held. A server error that
/// was counted but not held (because the rate was under the threshold, or the error was already
/// slow) has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorPacingDelay(pub Duration);

/// Settings for [`ErrorPacingLayer`]. See the [module docs](self) for how they are used.
///
/// The default config paces nothing. Pacing starts only once both
/// [`with_min_error_latency`](Self::with_min_error_latency) and
/// [`with_allowed_per_second`](Self::with_allowed_per_second) are set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ErrorPacingConfig {
    min_error_latency: Option<Duration>,
    allowed_per_second: Option<u32>,
}

impl ErrorPacingConfig {
    /// Creates a config that paces nothing.
    pub const fn new() -> Self {
        Self {
            min_error_latency: None,
            allowed_per_second: None,
        }
    }

    /// Sets how long after this layer's service is called a held server error is sent. One value
    /// for every operation. Zero turns holding off. See "Choosing `min_error_latency`" in the
    /// [module docs](self).
    #[must_use = "returns a new config; doesn't modify the original"]
    pub const fn with_min_error_latency(mut self, min_error_latency: Duration) -> Self {
        self.min_error_latency = Some(min_error_latency);
        self
    }

    /// Sets the server error rate, per second, above which server errors are held. The rate reads
    /// 0.5 to 1 above the true rate, so use at least the normal peak plus 2. See "The error rate"
    /// in the [module docs](self).
    #[must_use = "returns a new config; doesn't modify the original"]
    pub const fn with_allowed_per_second(mut self, allowed_per_second: u32) -> Self {
        self.allowed_per_second = Some(allowed_per_second);
        self
    }
}

/// A [`Layer`] that wraps a service in an [`ErrorPacingService`]. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct ErrorPacingLayer {
    pacer: Arc<ErrorPacer>,
}

impl ErrorPacingLayer {
    /// Creates a layer with the given settings.
    pub fn new(config: ErrorPacingConfig) -> Self {
        Self {
            pacer: Arc::new(ErrorPacer::new(config)),
        }
    }
}

impl<S> Layer<S> for ErrorPacingLayer {
    type Service = ErrorPacingService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ErrorPacingService {
            inner,
            pacer: Arc::clone(&self.pacer),
        }
    }
}

/// The [`Service`] produced by [`ErrorPacingLayer`].
#[derive(Clone, Debug)]
pub struct ErrorPacingService<S> {
    inner: S,
    pacer: Arc<ErrorPacer>,
}

impl<S, ReqBody, B> Service<Request<ReqBody>> for ErrorPacingService<S>
where
    S: Service<Request<ReqBody>, Response = Response<B>>,
{
    type Response = Response<B>;
    type Error = S::Error;
    type Future = ErrorPacingFuture<S::Future, B>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        // Before calling the inner service, so any work it does in `call` counts as latency.
        let start = Instant::now();
        let recorder = MetricsRecorder::from_request(&req);
        ErrorPacingFuture {
            state: PacingState::Inner {
                future: self.inner.call(req),
            },
            start,
            pacer: Arc::clone(&self.pacer),
            recorder,
        }
    }
}

pin_project! {
    /// The future returned by [`ErrorPacingService`].
    pub struct ErrorPacingFuture<F, B> {
        #[pin]
        state: PacingState<F, B>,
        start: Instant,
        pacer: Arc<ErrorPacer>,
        recorder: MetricsRecorder,
    }
}

impl<F, B> std::fmt::Debug for ErrorPacingFuture<F, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match &self.state {
            PacingState::Inner { .. } => "Inner",
            PacingState::Holding { .. } => "Holding",
        };
        f.debug_struct("ErrorPacingFuture")
            .field("state", &state)
            .field("start", &self.start)
            .finish_non_exhaustive()
    }
}

pin_project! {
    #[project = PacingStateProj]
    enum PacingState<F, B> {
        /// Waiting for the inner service's response.
        Inner { #[pin] future: F },
        /// Holding a server error response until `sleep` finishes.
        ///
        /// tokio's `Sleep` is a few hundred bytes. Boxing it keeps that out of every
        /// `ErrorPacingFuture`, so only held errors pay for it. `response` is an `Option` so the
        /// response can be moved out with `take()` through the pinned projection.
        Holding { sleep: Pin<Box<Sleep>>, response: Option<Response<B>>, hold: Duration },
    }
}

impl<F, B, E> Future for ErrorPacingFuture<F, B>
where
    F: Future<Output = Result<Response<B>, E>>,
{
    type Output = Result<Response<B>, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut this = self.project();
        // The loop lets a response that must be held go from `Inner` to `Holding` and poll the
        // new sleep within the same call, which registers the timer's waker.
        loop {
            match this.state.as_mut().project() {
                PacingStateProj::Inner { future } => {
                    let response = ready!(future.poll(cx))?;
                    if !response.status().is_server_error() {
                        return Poll::Ready(Ok(response));
                    }
                    let Some(decision) = this.pacer.on_server_error(*this.start) else {
                        return Poll::Ready(Ok(response));
                    };
                    this.recorder.record(&decision);
                    let Some(hold) = decision.hold else {
                        return Poll::Ready(Ok(response));
                    };
                    // Replacing the state drops the inner future, releasing anything it held, such
                    // as a concurrency permit.
                    this.state.set(PacingState::Holding {
                        sleep: Box::pin(tokio::time::sleep(hold)),
                        response: Some(response),
                        hold,
                    });
                }
                PacingStateProj::Holding {
                    sleep,
                    response,
                    hold,
                } => {
                    ready!(sleep.as_mut().poll(cx));
                    let mut response = response
                        .take()
                        .expect("ErrorPacingFuture polled after completion");
                    response.extensions_mut().insert(ErrorPacingDelay(*hold));
                    return Poll::Ready(Ok(response));
                }
            }
        }
    }
}

/// Decides how long to hold each server error. Knows nothing about HTTP or tower: the caller
/// reports each server error and holds it for the returned time.
#[derive(Debug)]
struct ErrorPacer {
    config: ErrorPacingConfig,
    rate: Mutex<EventRate>,
}

impl ErrorPacer {
    fn new(config: ErrorPacingConfig) -> Self {
        Self {
            config,
            rate: Mutex::new(EventRate::new(Instant::now())),
        }
    }

    /// Records a server error, now, for a request that arrived at `start`, and decides whether to
    /// hold it. Returns `None`, recording nothing, if the layer isn't configured.
    fn on_server_error(&self, start: Instant) -> Option<PacingDecision> {
        let ErrorPacingConfig {
            min_error_latency: Some(min_error_latency),
            allowed_per_second: Some(allowed_per_second),
        } = self.config
        else {
            return None;
        };
        // Nothing under this lock can panic, so a poisoned lock is safe to keep using.
        let mut event_rate = self
            .rate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Read the clock under the lock so that events are recorded in time order.
        let now = Instant::now();
        let rate = event_rate.record(now);
        drop(event_rate);
        let hold = if rate <= f64::from(allowed_per_second) {
            None
        } else {
            // Errors that already took `min_error_latency` or longer are not held, though they
            // were counted above.
            let elapsed = now.saturating_duration_since(start);
            Some(min_error_latency.saturating_sub(elapsed)).filter(|hold| !hold.is_zero())
        };
        Some(PacingDecision { hold, rate })
    }
}

/// What [`ErrorPacer`] decided for one server error.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PacingDecision {
    /// How long to hold the error, or `None` to send it now.
    hold: Option<Duration>,
    /// The error rate the decision was made on, including this error.
    rate: f64,
}

/// Records each [`PacingDecision`] in the request's metrics entry. Does nothing without the
/// `metrics` feature, or when the request has no metrics pool.
#[derive(Debug, Clone, Default)]
struct MetricsRecorder {
    #[cfg(feature = "metrics")]
    pool: Option<aws_smithy_http_server_metrics::SmithyMetricsPool>,
}

impl MetricsRecorder {
    #[cfg_attr(not(feature = "metrics"), allow(unused_variables))]
    fn from_request<B>(req: &Request<B>) -> Self {
        Self {
            #[cfg(feature = "metrics")]
            pool: req.extensions().get().cloned(),
        }
    }

    #[cfg_attr(not(feature = "metrics"), allow(unused_variables))]
    fn record(&self, decision: &PacingDecision) {
        #[cfg(feature = "metrics")]
        if let Some(pool) = &self.pool {
            pool.with_prefix(["error_pacing"])
                .append(metrics::ErrorPacingMetrics {
                    delay: decision.hold.unwrap_or_default(),
                    error_rate: decision.rate,
                });
        }
    }
}

#[cfg(feature = "metrics")]
mod metrics {
    use std::time::Duration;

    use metrique::unit_of_work::metrics;

    /// Recorded for each server error the layer counts. See "Metrics" in the module docs.
    #[metrics]
    pub(super) struct ErrorPacingMetrics {
        pub(super) delay: Duration,
        pub(super) error_rate: f64,
    }
}

/// An estimate of events per second: a count that decays exponentially with a one-second time
/// constant. See "The error rate" in the module docs.
#[derive(Debug)]
struct EventRate {
    rate: f64,
    last: Instant,
}

impl EventRate {
    fn new(now: Instant) -> Self {
        Self {
            rate: 0.0,
            last: now,
        }
    }

    /// Records one event at `now` and returns the updated rate.
    fn record(&mut self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.rate = 1.0 + (-elapsed).exp() * self.rate;
        self.last = now;
        self.rate
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::ErrorPacingConfig;

    const MIN_LATENCY: Duration = Duration::from_millis(20);

    fn config(allowed_per_second: u32) -> ErrorPacingConfig {
        ErrorPacingConfig::new()
            .with_min_error_latency(MIN_LATENCY)
            .with_allowed_per_second(allowed_per_second)
    }

    /// `ErrorPacer` tests, like the layer tests, run on tokio's paused clock
    /// (`start_paused = true`): time only moves when every task is waiting on a timer or the test
    /// advances it, so durations are exact and compared with `==`.
    mod pacer {
        use std::time::Duration;

        use tokio::time::{advance, Instant};

        use super::{config, MIN_LATENCY};
        use crate::layer::error_pacing::{ErrorPacer, ErrorPacingConfig};

        /// Reports a server error for a request that took `latency`, ending now.
        async fn fail(pacer: &ErrorPacer, latency: Duration) -> Option<Duration> {
            let start = Instant::now();
            advance(latency).await;
            pacer
                .on_server_error(start)
                .and_then(|decision| decision.hold)
        }

        #[tokio::test(start_paused = true)]
        async fn errors_are_held_once_over_the_allowed_rate() {
            let pacer = ErrorPacer::new(config(2));

            // Errors at the same instant read as 1, then 2: within the allowed rate of 2.
            assert_eq!(fail(&pacer, Duration::ZERO).await, None);
            assert_eq!(fail(&pacer, Duration::ZERO).await, None);
            // The third reads as 3, over it.
            assert_eq!(fail(&pacer, Duration::ZERO).await, Some(MIN_LATENCY));
        }

        #[tokio::test(start_paused = true)]
        async fn held_errors_only_wait_out_the_rest_of_the_minimum_latency() {
            let pacer = ErrorPacer::new(config(0));
            let latency = Duration::from_millis(15);

            assert_eq!(fail(&pacer, latency).await, Some(MIN_LATENCY - latency));
        }

        #[tokio::test(start_paused = true)]
        async fn slow_errors_are_not_held_but_still_count() {
            let pacer = ErrorPacer::new(config(1));

            // Reads as 1. The second reads as just under 2, over the allowed 1, but it already
            // took the minimum.
            assert_eq!(fail(&pacer, Duration::ZERO).await, None);
            assert_eq!(fail(&pacer, MIN_LATENCY).await, None);
            // Reads as almost 3: the slow error counted.
            assert_eq!(fail(&pacer, Duration::ZERO).await, Some(MIN_LATENCY));
        }

        #[tokio::test(start_paused = true)]
        async fn error_rate_decays_over_time() {
            let pacer = ErrorPacer::new(config(2));

            // Three errors at once read as 3, over the allowed 2.
            fail(&pacer, Duration::ZERO).await;
            fail(&pacer, Duration::ZERO).await;
            assert_eq!(fail(&pacer, Duration::ZERO).await, Some(MIN_LATENCY));

            // Ten seconds later the 3 has decayed to almost nothing, so the next error reads as
            // just over 1.
            advance(Duration::from_secs(10)).await;
            assert_eq!(fail(&pacer, Duration::ZERO).await, None);
        }

        #[tokio::test(start_paused = true)]
        async fn an_allowance_of_one_holds_errors_even_seconds_apart() {
            let pacer = ErrorPacer::new(config(1));

            assert_eq!(fail(&pacer, Duration::ZERO).await, None);
            // Ten seconds apart, each error still reads as just over 1.
            for _ in 0..5 {
                advance(Duration::from_secs(10)).await;
                assert_eq!(fail(&pacer, Duration::ZERO).await, Some(MIN_LATENCY));
            }
        }

        #[tokio::test(start_paused = true)]
        async fn an_allowance_of_zero_holds_every_error() {
            let pacer = ErrorPacer::new(config(0));

            assert_eq!(fail(&pacer, Duration::ZERO).await, Some(MIN_LATENCY));
        }

        /// With a setting missing, nothing is held, even at an error rate that would otherwise
        /// hold everything.
        #[tokio::test(start_paused = true)]
        async fn an_unset_setting_never_holds() {
            let unset = [
                ErrorPacingConfig::new(),
                ErrorPacingConfig::new().with_min_error_latency(MIN_LATENCY),
                ErrorPacingConfig::new().with_allowed_per_second(0),
            ];
            for config in unset {
                let pacer = ErrorPacer::new(config);
                for _ in 0..100 {
                    assert_eq!(fail(&pacer, Duration::ZERO).await, None, "{config:?}");
                }
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_zero_min_error_latency_never_holds() {
            let pacer = ErrorPacer::new(
                ErrorPacingConfig::new()
                    .with_min_error_latency(Duration::ZERO)
                    .with_allowed_per_second(0),
            );

            assert_eq!(fail(&pacer, Duration::ZERO).await, None);
        }
    }

    /// Rate behavior is covered by the `pacer` tests; these cover the wiring.
    mod layer {
        use std::time::Duration;

        use http::{Request, Response, StatusCode};
        use tokio::time::Instant;
        use tower::{Layer, Service, ServiceExt};

        use super::{config, MIN_LATENCY};
        use crate::layer::error_pacing::{ErrorPacingDelay, ErrorPacingLayer};

        /// A service that answers each request, after `latency`, with the status the request
        /// names, or with an error for `None`.
        fn app(
            latency: Duration,
        ) -> impl Service<
            Request<Option<StatusCode>>,
            Response = Response<()>,
            Error = &'static str,
            Future = impl std::future::Future<Output = Result<Response<()>, &'static str>> + Send,
        > + Clone {
            tower::service_fn(move |req: Request<Option<StatusCode>>| async move {
                tokio::time::sleep(latency).await;
                let status = req.into_body().ok_or("inner service failed")?;
                let mut response = Response::new(());
                *response.status_mut() = status;
                Ok(response)
            })
        }

        /// Sends one request asking for `status`, and returns how long it took and how long the
        /// layer held it.
        async fn send<S>(svc: &S, status: StatusCode) -> (Duration, Option<ErrorPacingDelay>)
        where
            S: Service<Request<Option<StatusCode>>, Response = Response<()>, Error = &'static str>
                + Clone,
        {
            let start = Instant::now();
            let response = svc
                .clone()
                .oneshot(Request::new(Some(status)))
                .await
                .unwrap();
            (start.elapsed(), response.extensions().get().copied())
        }

        fn layer(allowed_per_second: u32) -> ErrorPacingLayer {
            ErrorPacingLayer::new(config(allowed_per_second))
        }

        const OK: StatusCode = StatusCode::OK;
        const ERROR: StatusCode = StatusCode::INTERNAL_SERVER_ERROR;

        #[tokio::test(start_paused = true)]
        async fn successes_and_client_errors_are_never_held() {
            let svc = layer(0).layer(app(Duration::ZERO));

            for status in [OK, StatusCode::BAD_REQUEST] {
                for _ in 0..10 {
                    assert_eq!(send(&svc, status).await, (Duration::ZERO, None), "{status}");
                }
            }
        }

        #[tokio::test(start_paused = true)]
        async fn inner_service_errors_pass_through_unheld_and_uncounted() {
            let svc = layer(1).layer(app(Duration::ZERO));
            let start = Instant::now();

            for _ in 0..10 {
                let err = svc.clone().oneshot(Request::new(None)).await.unwrap_err();
                assert_eq!(err, "inner service failed");
            }
            assert_eq!(start.elapsed(), Duration::ZERO);
            // Had the `Err`s counted, this server error would read as 11, over the allowed 1.
            assert_eq!(send(&svc, ERROR).await, (Duration::ZERO, None));
        }

        #[tokio::test(start_paused = true)]
        async fn a_held_error_waits_out_the_rest_of_the_minimum_and_records_it() {
            let latency = Duration::from_millis(15);
            let svc = layer(0).layer(app(latency));

            let sent = send(&svc, StatusCode::SERVICE_UNAVAILABLE).await;
            assert_eq!(
                sent,
                (MIN_LATENCY, Some(ErrorPacingDelay(MIN_LATENCY - latency)))
            );
        }

        #[tokio::test(start_paused = true)]
        async fn services_from_one_layer_share_the_error_rate() {
            let layer = layer(1);
            let a = layer.layer(app(Duration::ZERO));
            let b = layer.layer(app(Duration::ZERO));

            // `a`'s error reads as 1, within the allowed 1; `b`'s reads as 2.
            assert_eq!(send(&a, ERROR).await.1, None);
            assert_eq!(send(&b, ERROR).await.1, Some(ErrorPacingDelay(MIN_LATENCY)));
        }

        #[tokio::test(start_paused = true)]
        async fn a_held_error_does_not_keep_its_concurrency_slot() {
            let svc = layer(0)
                .layer(tower::limit::ConcurrencyLimitLayer::new(1).layer(app(Duration::ZERO)));

            let held = tokio::spawn({
                let svc = svc.clone();
                async move { send(&svc, ERROR).await }
            });
            // Let the first request reach its hold. One yield is enough on the current-thread
            // test runtime. If it ever isn't, the assertion below fails (the second request
            // waits), so the test can't pass by accident.
            tokio::task::yield_now().await;

            // With the only slot free again, the second request is served at once.
            assert_eq!(send(&svc, OK).await, (Duration::ZERO, None));
            let held = held.await.unwrap();
            assert_eq!(held, (MIN_LATENCY, Some(ErrorPacingDelay(MIN_LATENCY))));
        }

        /// The failure mode the placement docs warn about: inside a concurrency limit, a held
        /// error keeps its permit for the whole hold.
        #[tokio::test(start_paused = true)]
        async fn inside_a_concurrency_limit_a_held_error_keeps_its_slot() {
            let svc = tower::limit::ConcurrencyLimitLayer::new(1)
                .layer(layer(0).layer(app(Duration::ZERO)));

            let held = tokio::spawn({
                let svc = svc.clone();
                async move { send(&svc, ERROR).await }
            });
            tokio::task::yield_now().await;

            // The second request waits for the held error to finish.
            assert_eq!(send(&svc, OK).await, (MIN_LATENCY, None));
            held.await.unwrap();
        }

        #[tokio::test(start_paused = true)]
        async fn dropping_a_held_response_is_clean() {
            let svc = layer(0).layer(app(Duration::ZERO));

            // Cancel the request halfway through its hold.
            let cancelled = tokio::time::timeout(MIN_LATENCY / 2, send(&svc, ERROR)).await;
            assert!(cancelled.is_err());

            // The layer keeps working.
            let sent = send(&svc, ERROR).await;
            assert_eq!(sent, (MIN_LATENCY, Some(ErrorPacingDelay(MIN_LATENCY))));
        }
    }
}
