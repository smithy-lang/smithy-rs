/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Copied from `rust-runtime/inlineable/src/endpoint_lib.rs`, without the `bdd_interpreter`,
// `coalesce` and `ite` modules. Those serve generated resolvers, and the dynamic client
// evaluates the rules itself. The module has the same path as in generated crates, so the copied
// files keep their `crate::endpoint_lib` paths.
//
// The `aws.*` functions need the `aws` feature, as only AWS SDK clients get them from codegen.

#[cfg(feature = "aws")]
pub(crate) mod arn;
pub(crate) mod diagnostic;
pub(crate) mod host;
pub(crate) mod parse_url;
#[cfg(feature = "aws")]
pub(crate) mod partition;
#[cfg(feature = "aws")]
pub(crate) mod s3;
pub(crate) mod split;
pub(crate) mod substring;
pub(crate) mod uri_encode;
