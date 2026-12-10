/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Collection of standard server metrics.

use std::time::{Duration, Instant, SystemTime};

use crate::shape_id::ShapeId;

#[doc(hidden)]
pub use self::outcome::ModeledOutcome;
pub(crate) use self::request_body_meter::RequestBodyMeter;
pub(crate) use self::state::{collecting, record_operation, record_request_id, MetricsState};
pub use self::{
    outcome::{ErrorOutcome, Fault, Outcome, OutcomeSource, SuccessOutcome},
    request_ext::RequestExt,
    service::{MetricsService, MetricsServiceFuture},
};

mod body;
mod outcome;
mod request_body_meter;
mod request_ext;
mod service;
mod state;
#[cfg(test)]
mod test_util;

/// A point in time, as both a monotonic [`Instant`] and a wall-clock [`SystemTime`].
///
/// Use it to convert other [`Instant`]s to wall-clock time, by calling [`Self::system_time_of`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeAnchor {
    /// The point in time on the monotonic clock.
    pub instant: Instant,
    /// The same point in time on the wall clock.
    pub system_time: SystemTime,
}

impl TimeAnchor {
    /// Converts `instant` to wall-clock time, relative to this anchor. `instant` may be earlier or
    /// later than [`self.instant`](Self::instant).
    ///
    /// # Panics
    ///
    /// Panics if the result cannot be represented as a [`SystemTime`].
    pub fn system_time_of(&self, instant: Instant) -> SystemTime {
        if instant >= self.instant {
            self.system_time + (instant - self.instant)
        } else {
            self.system_time - (self.instant - instant)
        }
    }
}

/// Standard server metrics collected for a single request.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RequestMetrics {
    start_time: TimeAnchor,
    end_time: Instant,
    service: ShapeId,
    service_version: Option<&'static str>,
    outcome: Option<Outcome>,
    operation: Option<ShapeId>,
    request_read_duration: Duration,
    request_body_read_length: u64,
    response_send_duration: Option<Duration>,
    response_body_sent_length: Option<u64>,
    concurrent_requests_count: usize,
    #[cfg(feature = "request-id")]
    request_id: Option<crate::request::request_id::ServerRequestId>,
    http: HttpRequestMetrics,
}

/// The HTTP-specific parts of [`RequestMetrics`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct HttpRequestMetrics {
    status_code: Option<http::StatusCode>,
}

impl HttpRequestMetrics {
    /// The HTTP status code of the response the service produced.
    ///
    /// This method may return `None` in rare circumstances where no response was produced. See the
    /// docs for [`RequestMetrics::outcome`] for details about these circumstances.
    ///
    /// Metrics publishers should *not* use the status code to infer whether a request was a
    /// success, a client error, or a server error. Instead, use [`RequestMetrics::outcome`] and
    /// match against the [`Outcome::result`] field.
    pub fn status_code(&self) -> Option<http::StatusCode> {
        self.status_code
    }
}

impl RequestMetrics {
    /// When the service began handling the request, as both a monotonic and a wall-clock time.
    ///
    /// This is when the request reached the Smithy service, after its headers were received, and
    /// after any middleware wrapped around the service had handled it.
    ///
    /// Other timestamps are only monotonic. To convert one to wall-clock time, use
    /// [`TimeAnchor::system_time_of`]:
    ///
    /// ```
    /// # use aws_smithy_http_server::metrics::RequestMetrics;
    /// # use std::time::SystemTime;
    /// fn end_system_time(metrics: &RequestMetrics) -> SystemTime {
    ///     metrics.start_time().system_time_of(metrics.end_time())
    /// }
    /// ```
    pub fn start_time(&self) -> TimeAnchor {
        self.start_time
    }

    /// When the request finished: its response was fully sent, sending the response failed, or
    /// handling the request was abandoned.
    ///
    /// The request's total duration is `end_time() - start_time().instant`. Subtracting
    /// [`request_read_duration`](Self::request_read_duration) and
    /// [`response_send_duration`](Self::response_send_duration) from it gives the time the
    /// service spent handling the request other than waiting for the request body and sending the
    /// response:
    ///
    /// ```
    /// # use aws_smithy_http_server::metrics::RequestMetrics;
    /// # use std::time::Duration;
    /// fn processing_duration(metrics: &RequestMetrics) -> Duration {
    ///     metrics
    ///         .end_time()
    ///         .saturating_duration_since(metrics.start_time().instant)
    ///         .saturating_sub(metrics.request_read_duration())
    ///         .saturating_sub(metrics.response_send_duration().unwrap_or_default())
    /// }
    /// ```
    pub fn end_time(&self) -> Instant {
        self.end_time
    }

    /// The total time the service spent waiting for the request body's data to arrive, before it
    /// produced the response.
    ///
    /// This counts the time from each read of the request body that had to wait for more data,
    /// until that data was available. It includes waits by every component inside the Smithy
    /// service that read the body, such as [layers], [HTTP plugins], and the operation's input
    /// deserializer. Reads that found data already available count as zero. It is zero if the
    /// body was not read.
    ///
    /// Only the waits before the service produced the response are counted: a wait in progress
    /// at that point counts until then. The body may still be read after the response is
    /// produced, as with an operation whose input and output are both event streams; that time is
    /// part of the [`response_send_duration`](Self::response_send_duration). If the service did
    /// not produce a response, waits count until the request finished.
    ///
    /// [layers]: tower::Layer
    /// [HTTP plugins]: crate::plugin::HttpMarker
    pub fn request_read_duration(&self) -> Duration {
        self.request_read_duration
    }

    /// The number of bytes of request body data the service read.
    ///
    /// This counts the data as it entered the Smithy service, before any component inside the
    /// service, such as a [layer] or [HTTP plugin], transformed it (by decompressing it, for
    /// example). Data read by such a component and then replayed to later readers is counted once.
    /// It does not depend on a `Content-Length` header, so it also counts bodies sent with chunked
    /// transfer encoding. Trailers are not counted.
    ///
    /// Only data that was read counts: if the service did not read the body to its end, this is
    /// less than the length of the body the client sent. It is zero if the body was not read.
    ///
    /// Unlike [Self::request_read_duration], reads are counted toward `request_body_read_length`
    /// regardless of whether they occur before or after the response is produced.
    ///
    /// [layer]: tower::Layer
    /// [HTTP plugin]: crate::plugin::HttpMarker
    pub fn request_body_read_length(&self) -> u64 {
        self.request_body_read_length
    }

    /// The time from when the service produced the response until the request finished (see
    /// [`end_time`](Self::end_time)), or `None` if the service did not produce a response.
    ///
    /// This includes the time spent producing any parts of the response body that are produced
    /// while it is sent, such as the events of an event stream, any time spent reading the
    /// request body after the response was produced, and the time any middleware wrapped around
    /// the service spends handling the response.
    pub fn response_send_duration(&self) -> Option<Duration> {
        self.response_send_duration
    }

    /// The number of bytes of response body data the service sent, or `None` if the service did not
    /// produce a response.
    ///
    /// This counts the data as it left the Smithy service, after every component inside the
    /// service, such as a [layer] or [HTTP plugin], transformed it (by compressing it, for example),
    /// but before any middleware wrapped around the service did. It does not depend on a
    /// `Content-Length` header, so it also counts bodies sent with chunked transfer encoding, such
    /// as event streams. Trailers are not counted.
    ///
    /// Only data sent before the request finished (see [`end_time`](Self::end_time)) counts: if
    /// sending the body failed or was abandoned, this is less than the body's full length.
    ///
    /// [layer]: tower::Layer
    /// [HTTP plugin]: crate::plugin::HttpMarker
    pub fn response_body_sent_length(&self) -> Option<u64> {
        self.response_body_sent_length
    }

    /// The number of requests to the Smithy service that had started but not finished, measured
    /// just before this request started. This request is *not* included in the count.
    pub fn concurrent_requests_count(&self) -> usize {
        // Excluding the current request is a departure from certain traditions, but is a deliberate
        // choice here. It has the nice property that under a Poisson arrival assumption, the
        // distribution of these values will approximate the distribution of a counter sampled at
        // random points in time.
        //
        // If a metrics publisher needs to include the current request, all they have to do is add
        // one to this count.
        self.concurrent_requests_count
    }

    /// The request's ID, if the service assigned one with [`ServerRequestIdProviderLayer`], which
    /// requires the `request-id` feature.
    ///
    #[cfg_attr(
        feature = "request-id",
        doc = "[`ServerRequestIdProviderLayer`]: crate::request::request_id::ServerRequestIdProviderLayer"
    )]
    #[cfg_attr(
        not(feature = "request-id"),
        doc = concat!(
            "[`ServerRequestIdProviderLayer`]: https://docs.rs/aws-smithy-http-server/",
            env!("CARGO_PKG_VERSION"),
            "/aws_smithy_http_server/request/request_id/struct.ServerRequestIdProviderLayer.html",
        ),
    )]
    pub fn request_id(&self) -> Option<String> {
        #[cfg(feature = "request-id")]
        return self.request_id.as_ref().map(ToString::to_string);
        #[cfg(not(feature = "request-id"))]
        None
    }

    /// The HTTP-specific metrics of the request.
    pub fn http(&self) -> &HttpRequestMetrics {
        &self.http
    }

    /// The [`ShapeId`] of the service that handled the request.
    pub fn service(&self) -> &ShapeId {
        &self.service
    }

    /// The version of the service that handled the request, if its model specifies one.
    pub fn service_version(&self) -> Option<&str> {
        self.service_version
    }

    /// The [`ShapeId`] of the operation the request was routed to, or `None` if it was not routed to
    /// an operation.
    pub fn operation(&self) -> Option<&ShapeId> {
        self.operation.as_ref()
    }

    /// How the request turned out.
    ///
    /// See the documentation for [Outcome] for details on how outcomes are classified.
    ///
    /// This method may return `None` in some rare circumstances:
    ///
    /// - The client disconnects before a response was produced.
    /// - The server is [gracefully shut down] and the [graceful shutdown timeout] expires while a
    ///   request is in flight.
    /// - Custom middleware surrounding the Smithy service drops [MetricsServiceFuture] before it
    ///   yields a response. (For example, a bespoke implementation of graceful shutdown.)
    /// - [MetricsService] has been manually wrapped around a custom non-Smithy [Tower service] that
    ///   returns `Err`. (Smithy services cannot return `Err` because their error type is
    ///   [Infallible].)
    ///
    /// A panic that unwinds out of the Smithy service or out of its response body is classified as
    /// a server error (see [Outcome]), whether or not middleware surrounding the service catches
    /// it. A panic caught inside the service is classified by the response the service produces
    /// instead. If the process is built with `panic = "abort"`, no metrics are produced for the
    /// request at all.
    ///
    /// [gracefully shut down]: crate::serve::Serve::with_graceful_shutdown
    /// [graceful shutdown timeout]: crate::serve::ServeWithGracefulShutdown::with_shutdown_timeout
    /// [Tower service]: tower::Service
    /// [Infallible]: std::convert::Infallible
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn time_anchor_converts_earlier_and_later_instants() {
        let anchor = TimeAnchor {
            instant: tokio::time::Instant::now().into_std(),
            system_time: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
        };
        let later = anchor.instant + Duration::from_secs(5);
        let earlier = anchor.instant - Duration::from_secs(5);
        assert_eq!(
            anchor.system_time_of(later),
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_005)
        );
        assert_eq!(
            anchor.system_time_of(earlier),
            SystemTime::UNIX_EPOCH + Duration::from_secs(995)
        );
        assert_eq!(anchor.system_time_of(anchor.instant), anchor.system_time);
    }
}
