/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use metrique::RootEntry;
use metrique_core::CloseEntry;
use metrique_writer::EntrySink;

use crate::default::SmithyMetrics;

/// A thread safe [`CloseEntry`]
pub trait ThreadSafeCloseEntry: CloseEntry + Send + Sync + 'static {}
impl<T> ThreadSafeCloseEntry for T where T: CloseEntry + Send + Sync + 'static {}

/// A thread safe [`EntrySink`]
pub trait ThreadSafeEntrySink<Entry>:
    EntrySink<RootEntry<Entry::Closed>> + Send + Sync + 'static
where
    Entry: CloseEntry + Send + Sync + 'static,
{
}
impl<T, Entry> ThreadSafeEntrySink<Entry> for T
where
    Entry: CloseEntry + Send + Sync + 'static,
    T: EntrySink<RootEntry<Entry::Closed>> + Send + Sync + 'static,
{
}

/// A metrics entry type that a [`MetricsLayer`](crate::MetricsLayer) can publish.
///
/// Implemented for [`SmithyMetrics`] and for the types defined by
/// [`custom_metrics!`](crate::custom_metrics). The layer constructs each request's entry from a
/// [`SmithyMetrics`] and accesses it again through [`AsMut`] when the request finishes.
pub trait MetricsEntry: From<SmithyMetrics> + AsMut<SmithyMetrics> + ThreadSafeCloseEntry {}
impl<T> MetricsEntry for T where T: From<SmithyMetrics> + AsMut<SmithyMetrics> + ThreadSafeCloseEntry
{}
