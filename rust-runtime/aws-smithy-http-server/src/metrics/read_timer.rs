/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::{
    fmt,
    sync::{Arc, Mutex, PoisonError},
    task::Poll,
    time::{Duration, Instant},
};

use super::state::now;

/// The waits for a request body's data so far, shared between the body's [`ReadTimer`] and the
/// request's metrics state, so that the metrics can account for waits up to any point in time,
/// including a wait still in progress.
#[derive(Debug, Default)]
pub(crate) struct ReadWaits(Mutex<Waits>);

#[derive(Debug, Default)]
struct Waits {
    /// Total duration of the waits that have ended.
    ended: Duration,
    /// When the wait in progress started, if one is.
    in_progress_since: Option<Instant>,
}

impl ReadWaits {
    fn lock(&self) -> std::sync::MutexGuard<'_, Waits> {
        // Updates cannot leave the waits inconsistent, so a poisoned lock is safe to use.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self, now: Instant) {
        self.lock().in_progress_since.get_or_insert(now);
    }

    fn end(&self, now: Instant) {
        let mut waits = self.lock();
        if let Some(since) = waits.in_progress_since.take() {
            waits.ended += now.saturating_duration_since(since);
        }
    }

    /// The total duration of the waits up to `now`, counting a wait in progress until `now`.
    pub(crate) fn total(&self, now: Instant) -> Duration {
        let waits = self.lock();
        waits.ended
            + waits
                .in_progress_since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }
}

/// Measures the time a request body's reads spend waiting for data, for the request's standard
/// metrics.
///
/// A wait starts when a read of the body returns [`Poll::Pending`], and ends when a later read
/// returns [`Poll::Ready`] or the timer is dropped. The shared [`ReadWaits`] are only updated when a
/// wait starts or ends, not on every read.
pub(crate) struct ReadTimer {
    waits: Arc<ReadWaits>,
    waiting: bool,
}

impl ReadTimer {
    pub(crate) fn new(waits: Arc<ReadWaits>) -> Self {
        Self { waits, waiting: false }
    }

    /// Accounts for a read of the body that returned `poll`.
    pub(crate) fn observe<T>(&mut self, poll: &Poll<Option<T>>) {
        match (poll, self.waiting) {
            (Poll::Pending, false) => {
                self.waits.start(now());
                self.waiting = true;
            }
            (Poll::Ready(_), true) => {
                self.waits.end(now());
                self.waiting = false;
            }
            _ => {}
        }
    }
}

impl Drop for ReadTimer {
    fn drop(&mut self) {
        if self.waiting {
            self.waits.end(now());
        }
    }
}

impl fmt::Debug for ReadTimer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadTimer")
            .field("waiting", &self.waiting)
            .finish_non_exhaustive()
    }
}
