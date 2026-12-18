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

//! Service customizations for the Smithy dynamic client.
//!
//! A service whose model doesn't express all of its behavior needs a customization.

#[cfg(feature = "s3")]
pub mod s3;
#[cfg(feature = "s3control")]
pub mod s3control;
#[cfg(any(feature = "s3", feature = "s3control"))]
mod sigv4;
