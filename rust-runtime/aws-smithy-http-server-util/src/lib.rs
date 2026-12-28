/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

/* Automatically managed default lints */
#![cfg_attr(docsrs, feature(doc_cfg))]
/* End of automatically managed default lints */
#![warn(
    missing_docs,
    missing_debug_implementations,
    rust_2018_idioms,
    unreachable_pub
)]

//! Utilities, like middleware, for Smithy Rust servers.
//!
//! This crate is for server utilities that depend on more than one smithy-rs crate, such as
//! middleware that uses both `aws-smithy-http-server` and `aws-smithy-http-server-metrics`.
//!
//! The [`layer`] module holds [`Layer`]s to apply around a generated service.
//!
//! [`Layer`]: https://docs.rs/tower/latest/tower/trait.Layer.html
//!
//! # Crate features
//!
//! - `metrics`: middleware records metrics in the request's `aws-smithy-http-server-metrics`
//!   entry. See each module for what it records.

pub mod layer;
