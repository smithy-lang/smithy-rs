/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Metrics publication for Smithy Rust servers.
//!
//! This crate provides [`MetricsLayer`], which publishes a [metrique] metrics entry for each
//! request. Each entry can contain:
//! 1. **Default metrics**: the standard server metrics collected by the server, if the generated
//!    service config builder's `enable_standard_metrics()` method has been called. See [Default
//!    metrics](#default-metrics) below.
//! 2. **Custom metrics**: metrics you define, recorded by the layers, plugins, operation handlers,
//!    and other middleware.
//!
//! Each entry is published once its request has finished: its response has been fully sent, sending
//! the response failed, or handling the request was abandoned.
//!
//! # Publishing default metrics
//!
//! Enable standard metrics in the service config, and add a [`MetricsLayer`] around the service:
//!
//! ```rust, ignore
//! use aws_smithy_http_server_metrics::MetricsLayer;
//! use tower::Layer;
//!
//! let config = PokemonServiceConfig::builder()
//!     .enable_standard_metrics()
//!     .build();
//! let app = PokemonService::builder(config)
//!     /* operation handlers */
//!     .build()?;
//! let app = MetricsLayer::new().layer(app);
//! ```
//!
//! [`MetricsLayer::new`] publishes to metrique's global sink for application-wide metrics,
//! [`ServiceMetrics`](metrique::ServiceMetrics), which must be configured, e.g.:
//!
//! ```rust
//! use metrique::ServiceMetrics;
//! use metrique_writer::AttachGlobalEntrySinkExt;
//! use metrique_writer::FormatExt;
//! use metrique_writer_format_emf::Emf;
//! use tracing_appender::rolling::RollingFileAppender;
//! use tracing_appender::rolling::Rotation;
//!
//! // Attach a global sink to ServiceMetrics (e.g. CloudWatch EMF)
//! let service_log_dir = "logs";
//! let service_log_name = "pokemon_service_metrics";
//!
//! let emf = Emf::builder(
//!         "Ns".to_string(),
//!         vec![
//!             vec![],
//!             vec![
//!                 "smithy_server_service".to_string(),
//!                 "smithy_server_service_version".to_string(),
//!                 "smithy_server_operation".to_string(),
//!             ],
//!         ],
//!     )
//!     .build()
//!     .output_to_makewriter(RollingFileAppender::new(
//!         Rotation::MINUTELY,
//!         service_log_dir,
//!         service_log_name,
//!     ));
//! ServiceMetrics::attach_to_stream(emf);
//! ```
//!
//! To publish to another sink, use [`MetricsLayer::new_with_sink`].
//!
//! # Publishing custom metrics
//!
//! Operation handlers record metrics by extracting [`OperationMetrics<T>`](OperationMetrics), where
//! `T` is any [metrique] metrics struct implementing [`Default`]. Its fields are added to the
//! request's entry when it is dropped:
//!
//! ```rust
//! use aws_smithy_http_server_metrics::OperationMetrics;
//! use metrique::unit_of_work::metrics;
//!
//! # // Normally this would be generated from the model
//! # struct GetPokemonSpeciesInput {
//! #     name: String,
//! # }
//!
//! #[metrics]
//! #[derive(Default)]
//! struct GetPokemonSpeciesMetrics {
//!     name_length: usize,
//! }
//!
//! async fn get_pokemon_species(
//!     input: GetPokemonSpeciesInput,
//!     mut metrics: OperationMetrics<GetPokemonSpeciesMetrics>,
//! ) {
//!     metrics.name_length = input.name.len();
//! }
//! ```
//!
//! Other middleware and libraries contribute metrics through the [`SmithyMetricsPool`] that the
//! metrics layer stores in the request extensions. They append metrics structs to it, which are
//! added to the request's entry when the request finishes. For example, a rate-limiting
//! middleware could record whether it throttled the request, published as
//! `rate_limiter_throttled`:
//!
//! ```rust
//! use aws_smithy_http_server_metrics::SmithyMetricsPool;
//! use metrique::unit_of_work::metrics;
//!
//! #[metrics]
//! struct RateLimiterMetrics {
//!     throttled: bool,
//! }
//!
//! // Called by the rate limiter with each request it handles.
//! fn record_rate_limiter_metrics<B>(req: &http::Request<B>, throttled: bool) {
//!     if let Some(pool) = req.extensions().get::<SmithyMetricsPool>() {
//!         pool.with_prefix(["rate_limiter"])
//!             .append(RateLimiterMetrics { throttled });
//!     }
//! }
//! ```
//!
//! Such middleware must be layered inside the metrics layer.
//!
//! Give each contributor field names distinct from the default metrics and from every other
//! contributor, e.g. by giving it a prefix (via
//! [`with_prefix`](metrique_util::MetricsPoolHandle::with_prefix) or
//! [`with_exact_prefix`](metrique_util::MetricsPoolHandle::with_exact_prefix)). For how the pool
//! resolves field-name collisions among its contributors, see the
//! [`MetricsPool`](metrique_util::MetricsPool) crate-level documentation. Names starting with the
//! `smithy_server_` prefix are reserved for [default metrics](#default-metrics).
//!
//! For a complete example, see the [pokemon-service
//! example](https://github.com/smithy-lang/smithy-rs/tree/main/examples/pokemon-service), which
//! uses CloudWatch EMF (Embedded Metric Format) as an output format.
//!
//! # Customizing the entry
//!
//! The entry published for each request is a [`SmithyMetrics`] by default. To apply
//! container-level [`metrics`](metrique::unit_of_work::metrics) attributes to the entry, such as
//! `rename_all` or `emf::dimension_sets`, define an entry type with [`custom_metrics!`] and pass it
//! to [`MetricsLayerBuilder::entry`]:
//!
//! ```rust
//! use aws_smithy_http_server_metrics::{custom_metrics, MetricsLayer};
//! use metrique::unit_of_work::metrics;
//!
//! custom_metrics! {
//!     #[metrics(rename_all = "PascalCase")]
//!     pub struct MyMetrics;
//! }
//!
//! let layer = MetricsLayer::builder().entry::<MyMetrics>().build();
//! ```
//!
//! Field names are inflected according to the entry's `rename_all`, except for those of metrics
//! structs with their own `rename_all`.
//!
//! # Default metrics
//!
//! When standard metrics are enabled, each entry contains the following default metrics, unless
//! they have been disabled in the [`MetricsLayerBuilder`] configuration.
//! Their names are inflected according to the entry's `rename_all`: with `rename_all =
//! "PascalCase"`, for example, `smithy_server_outstanding_requests` is published as
//! `SmithyServerOutstandingRequests`.
//!
//! The `smithy_server_` prefix, in any inflection, is reserved for default metrics, including ones
//! added in future versions. Don't use it for the names of your own metrics.
//!
//! | Metric | Description |
//! |--------|-------------|
//! | `smithy_server_service` | Name of the service |
//! | `smithy_server_service_version` | Version of the service, if the model specifies one |
//! | `smithy_server_operation` | Name of the operation the request was routed to; absent if it was not routed to an operation |
//! | `smithy_server_request_id` | ID assigned to the request by `ServerRequestIdProviderLayer`; absent if none was assigned |
//! | `smithy_server_outstanding_requests` | Number of requests to the service in progress when this request started, including this one |
//! | `smithy_server_http_status_code` | HTTP status code of the response |
//! | `smithy_server_success` | Whether the request succeeded |
//! | `smithy_server_client_error` | Whether the request failed because of the client |
//! | `smithy_server_server_error` | Whether the request failed because of the server |
//! | `smithy_server_internal_server_error` | Whether the request failed because of the server, with a response that wasn't serialized from a modeled error: for example, a response constructed by a layer or HTTP plugin, an extractor rejection, a failure while streaming the response body, or a panic (a server error whose [`OutcomeSource`](aws_smithy_http_server::metrics::OutcomeSource) is `Internal`; see below) |
//! | `smithy_server_total_time` | Time from when the request reached the Smithy service until its response was fully sent |
//! | `smithy_server_processing_time` | `smithy_server_total_time`, minus the time spent waiting for the request body to arrive and sending the response |
//! | `smithy_server_success_processing_time` | `smithy_server_processing_time`, published only for requests that succeeded |
//! | `smithy_server_request_body_read_length` | Bytes of request body data the Smithy service read, as received by the service (before any decompression by its layers or plugins) |
//! | `smithy_server_response_body_sent_length` | Bytes of response body data the Smithy service sent, as it left the service |
//!
//! The body lengths count the body data itself, so they are published even for bodies sent
//! with chunked transfer encoding, which have no `Content-Length` header.
//!
//! `smithy_server_http_status_code` and `smithy_server_response_body_sent_length` are absent if the
//! service produced no response. `smithy_server_success`, `smithy_server_client_error`,
//! `smithy_server_server_error` and `smithy_server_internal_server_error` are absent if the
//! request has no [outcome](aws_smithy_http_server::metrics::RequestMetrics::outcome): usually
//! because the service produced no response, but a panic that unwinds out of the service is
//! classified as a server error even though there is no response.
//! `smithy_server_success_processing_time` is absent unless the request succeeded. Requests are
//! classified as successes, client errors or server errors as described by
//! [`Outcome`](aws_smithy_http_server::metrics::Outcome).
//!
//! For `smithy_server_internal_server_error`, a *modeled error* is one serialized from the
//! operation's error type, whether the operation handler or a model plugin returned it. A model
//! plugin can also replace the handler's error with a hand-written error type. With schema-based
//! serialization, such an error is a modeled error if its schema declares the `@error` trait,
//! which then determines whether it's a client or server error. With generated serialization, it
//! is never a modeled error. Otherwise, its response is classified by its status code, like a
//! response constructed by a layer, and counts towards `smithy_server_internal_server_error` if
//! that is a server error status code.
//!
//! `smithy_server_success_processing_time` is not limited to requests that reached an operation
//! handler. It also includes early exits that are classified as successes: for example, a layer or
//! plugin that responds with a `2xx` or `3xx` status code without calling the operation, such as
//! for a cached or `304 Not Modified` response. These requests are often much faster than
//! requests that the operation handled.
//!
//! # Platform support
//!
//! MIPS and PowerPC are currently not supported due to lack of
//! [`AtomicU64`](std::sync::atomic::AtomicU64) support. Once
//! <https://github.com/smithy-lang/smithy-rs/pull/4487> and
//! <https://github.com/awslabs/metrique/issues/183> are complete, we can use the latest metrique
//! version and support these.

/* Automatically managed default lints */
#![cfg_attr(docsrs, feature(doc_cfg))]
/* End of automatically managed default lints */
#![cfg(not(any(target_arch = "mips", target_arch = "powerpc")))]

mod default;
pub mod layer;
pub mod operation;
pub mod pool;
pub mod service;
pub mod traits;
mod types;

pub use default::SmithyMetrics;
pub use layer::builder::MetricsLayerBuilder;
pub use layer::MetricsLayer;
pub use operation::Metrics as OperationMetrics;
pub use pool::SmithyMetricsPool;
