/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Middleware for handling [ALB health
//! checks](https://docs.aws.amazon.com/elasticloadbalancing/latest/application/target-group-health-checks.html).
//!
//! # Example
//!
//! ```no_run
//! use aws_smithy_http_server_util::layer::alb_health_check::AlbHealthCheckLayer;
//! use http::StatusCode;
//! use tower::Layer;
//!
//! // Handle all `/ping` health check requests by returning a `200 OK`.
//! let ping_layer = AlbHealthCheckLayer::from_handler("/ping", |_req: hyper::Request<hyper::body::Incoming>| async {
//!     StatusCode::OK
//! });
//! # async fn handle() { }
//! let app = tower::service_fn(handle);
//! let app = ping_layer.layer(app);
//! ```

// The implementation lives in `aws-smithy-http-server` for now, so there is one copy. It moves here
// when it is removed from that crate.
pub use aws_smithy_http_server::layer::alb_health_check::{
    AlbHealthCheckFuture, AlbHealthCheckLayer, AlbHealthCheckService,
};
