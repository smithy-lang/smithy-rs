/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

/* Automatically managed default lints */
#![cfg_attr(docsrs, feature(doc_cfg))]
/* End of automatically managed default lints */
#![forbid(unsafe_code)]
#![warn(
    missing_docs,
    rustdoc::missing_crate_level_docs,
    unreachable_pub,
    rust_2018_idioms
)]

//! Call Smithy services from a model loaded at runtime, without generated code.
//!
//! The dynamic client reads a Smithy model when the program runs, and calls the model's
//! operations by name. Inputs and outputs are documents shaped by the model.

mod auth;
#[cfg(feature = "aws")]
mod aws_chunked;
pub mod call;
#[cfg(feature = "aws")]
mod checksum;
mod checksum_required;
pub mod client;
mod compression;
pub mod config;
mod endpoint;
// The functions of the endpoint rules standard library and the AWS library, as generated clients
// use them. The files are copied as they are, so they keep the lint levels of their source crate.
#[allow(dead_code, rust_2018_idioms)]
mod endpoint_lib;
pub mod error;
mod idempotency;
mod protocol;
mod serde;

pub use call::{DynamicInput, DynamicOutput};
pub use client::DynamicClient;
pub use endpoint::BoundEndpointParams;
pub use error::BuildError;
