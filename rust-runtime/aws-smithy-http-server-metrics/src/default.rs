/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Default metrics types and configuration.
//!
//! This module contains the types [`MetricsLayer`](crate::MetricsLayer) uses to publish the
//! standard server metrics collected by `aws-smithy-http-server`.

use std::fmt::Debug;
use std::time::Duration;

use metrique::unit::Byte;
use metrique::unit_of_work::metrics;
use metrique_util::MetricsPool;

use aws_smithy_http_server::metrics::{Fault, OutcomeSource, RequestMetrics};

/// The default metrics entry published by [`MetricsLayer`](crate::MetricsLayer) for each request.
///
/// It contains the standard server metrics and every metrics struct contributed through
/// [`SmithyMetricsPool`](crate::SmithyMetricsPool) or [`OperationMetrics`](crate::OperationMetrics).
///
/// To customize the entry with container-level `#[metrics(...)]` attributes such as `rename_all`
/// or `emf::dimension_sets`, wrap it with [`custom_metrics!`](crate::custom_metrics).
#[metrics]
pub struct SmithyMetrics {
    #[metrics(flatten, prefix = "smithy_server_")]
    pub(crate) default_metrics: DefaultMetrics,
    #[metrics(flatten)]
    pub(crate) metrics_pool: MetricsPool,
}

impl SmithyMetrics {
    pub(crate) fn new() -> Self {
        Self {
            default_metrics: DefaultMetrics::default(),
            metrics_pool: MetricsPool::new(),
        }
    }
}

impl Debug for SmithyMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmithyMetrics")
            .field("default_metrics", &self.default_metrics)
            .field("metrics_pool", &self.metrics_pool)
            .finish()
    }
}

impl AsMut<SmithyMetrics> for SmithyMetrics {
    fn as_mut(&mut self) -> &mut SmithyMetrics {
        self
    }
}

/// Defines a metrics entry type wrapping [`SmithyMetrics`], for use as the entry type of a
/// [`MetricsLayer`](crate::MetricsLayer).
///
/// The struct's attributes are applied to the generated struct. Use a `#[metrics(...)]` attribute
/// to configure the entry with container-level [`metrics`] attributes, such as `rename_all` or
/// `emf::dimension_sets`:
///
/// ```rust
/// use aws_smithy_http_server_metrics::{custom_metrics, MetricsLayer};
/// use metrique::unit_of_work::metrics;
///
/// custom_metrics! {
///     #[metrics(rename_all = "PascalCase")]
///     pub struct MyMetrics;
/// }
///
/// let layer = MetricsLayer::builder().entry::<MyMetrics>().build();
/// ```
///
/// The `metrics` attribute macro must be in scope where `custom_metrics!` is invoked.
#[macro_export]
macro_rules! custom_metrics {
    (
        $(#[$attr:meta])*
        $vis:vis struct $name:ident;
    ) => {
        $(#[$attr])*
        $vis struct $name {
            #[metrics(flatten)]
            smithy_metrics: $crate::SmithyMetrics,
        }

        impl ::core::convert::From<$crate::SmithyMetrics> for $name {
            fn from(smithy_metrics: $crate::SmithyMetrics) -> Self {
                Self { smithy_metrics }
            }
        }

        impl ::core::convert::AsMut<$crate::SmithyMetrics> for $name {
            fn as_mut(&mut self) -> &mut $crate::SmithyMetrics {
                &mut self.smithy_metrics
            }
        }
    };
}

/// Default metrics published for each request.
#[metrics]
#[derive(Debug, Default)]
pub(crate) struct DefaultMetrics {
    pub(crate) service: Option<String>,
    pub(crate) service_version: Option<String>,
    pub(crate) operation: Option<String>,
    pub(crate) request_id: Option<String>,
    pub(crate) outstanding_requests: Option<usize>,
    pub(crate) http_status_code: Option<String>,
    /// Whether the request succeeded.
    pub(crate) success: Option<bool>,
    /// Whether the request failed because of the client.
    pub(crate) client_error: Option<bool>,
    /// Whether the request failed because of the server.
    pub(crate) server_error: Option<bool>,
    /// Whether the request failed because of the server, with a response that wasn't serialized
    /// from a modeled error (see the crate documentation).
    pub(crate) internal_server_error: Option<bool>,
    /// Time from when the request reached the service until its response was fully sent.
    pub(crate) total_time: Option<Duration>,
    /// `total_time`, minus the time spent waiting for the request body and sending the response.
    pub(crate) processing_time: Option<Duration>,
    /// `processing_time`, published only for requests that succeeded, including early exits that
    /// are classified as successes (see the crate documentation).
    pub(crate) success_processing_time: Option<Duration>,
    /// Bytes of request body data the service read.
    #[metrics(unit = Byte)]
    pub(crate) request_body_read_length: Option<u64>,
    /// Bytes of response body data the service sent.
    #[metrics(unit = Byte)]
    pub(crate) response_body_sent_length: Option<u64>,
}

impl DefaultMetrics {
    /// The default metrics for a request, as enabled by `config`.
    pub(crate) fn new(metrics: &RequestMetrics, config: &DefaultMetricsConfig) -> Self {
        if config.disable_all {
            return Self::default();
        }
        // `None` if there was no response, `Some(None)` if the request succeeded, and
        // `Some(Some(fault))` if it failed.
        let fault = metrics.outcome().map(|outcome| {
            outcome
                .result
                .as_ref()
                .err()
                .map(|error| error.fault.clone())
        });
        let total_time = metrics
            .end_time()
            .saturating_duration_since(metrics.start_time().instant);
        let processing_time = total_time
            .saturating_sub(metrics.request_read_duration())
            .saturating_sub(metrics.response_send_duration().unwrap_or_default());
        Self {
            service: (!config.disable_service).then(|| metrics.service().name().to_owned()),
            service_version: metrics
                .service_version()
                .filter(|_| !config.disable_service_version)
                .map(str::to_owned),
            operation: metrics
                .operation()
                .filter(|_| !config.disable_operation)
                .map(|operation| operation.name().to_owned()),
            // Checked first, so a disabled request ID isn't formatted.
            request_id: (!config.disable_request_id)
                .then(|| metrics.request_id())
                .flatten(),
            // Count this request too.
            outstanding_requests: (!config.disable_outstanding_requests)
                .then(|| metrics.concurrent_requests_count() + 1),
            http_status_code: metrics
                .http()
                .status_code()
                .filter(|_| !config.disable_http_status_code)
                .map(|status| status.as_str().to_owned()),
            success: fault
                .as_ref()
                .filter(|_| !config.disable_success)
                .map(Option::is_none),
            client_error: fault
                .as_ref()
                .filter(|_| !config.disable_client_error)
                .map(|fault| *fault == Some(Fault::Client)),
            server_error: fault
                .as_ref()
                .filter(|_| !config.disable_server_error)
                .map(|fault| *fault == Some(Fault::Server)),
            internal_server_error: metrics
                .outcome()
                .filter(|_| !config.disable_internal_server_error)
                .map(|outcome| {
                    outcome.source == OutcomeSource::Internal
                        && matches!(&outcome.result, Err(error) if error.fault == Fault::Server)
                }),
            total_time: (!config.disable_total_time).then_some(total_time),
            processing_time: (!config.disable_processing_time).then_some(processing_time),
            success_processing_time: (!config.disable_success_processing_time
                && fault == Some(None))
            .then_some(processing_time),
            request_body_read_length: (!config.disable_request_body_read_length)
                .then(|| metrics.request_body_read_length()),
            response_body_sent_length: metrics
                .response_body_sent_length()
                .filter(|_| !config.disable_response_body_sent_length),
        }
    }
}

/// Configuration for disabling specific default metrics.
#[derive(Default, Debug, Clone)]
pub(crate) struct DefaultMetricsConfig {
    pub(crate) disable_all: bool,
    pub(crate) disable_service: bool,
    pub(crate) disable_service_version: bool,
    pub(crate) disable_operation: bool,
    pub(crate) disable_request_id: bool,
    pub(crate) disable_outstanding_requests: bool,
    pub(crate) disable_http_status_code: bool,
    pub(crate) disable_success: bool,
    pub(crate) disable_client_error: bool,
    pub(crate) disable_server_error: bool,
    pub(crate) disable_internal_server_error: bool,
    pub(crate) disable_total_time: bool,
    pub(crate) disable_processing_time: bool,
    pub(crate) disable_success_processing_time: bool,
    pub(crate) disable_request_body_read_length: bool,
    pub(crate) disable_response_body_sent_length: bool,
}
