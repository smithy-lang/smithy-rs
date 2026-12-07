/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::{
    fmt,
    task::Poll,
    time::{Duration, Instant},
};

use super::state::{now, MetricsState};

/// Measures the time a request body's reads spend waiting for data, for the request's standard
/// metrics.
///
/// A wait starts when a read of the body returns [`Poll::Pending`], and ends when a later read
/// returns [`Poll::Ready`]. Waits are accumulated locally, and added to the request's metrics once:
/// when the body ends, or when the timer is dropped. A wait still in progress then counts until
/// that point.
pub(crate) struct ReadTimer {
    state: MetricsState,
    waiting: Duration,
    pending_since: Option<Instant>,
}

impl ReadTimer {
    pub(crate) fn new(state: MetricsState) -> Self {
        Self {
            state,
            waiting: Duration::ZERO,
            pending_since: None,
        }
    }

    /// Accounts for a read of the body that returned `poll`.
    pub(crate) fn observe<T>(&mut self, poll: &Poll<Option<T>>) {
        match poll {
            Poll::Pending => {
                // Only the first of consecutive pending reads starts a wait.
                if self.pending_since.is_none() {
                    self.pending_since = Some(now());
                }
            }
            Poll::Ready(frame) => {
                self.end_wait();
                if frame.is_none() {
                    self.flush();
                }
            }
        }
    }

    fn end_wait(&mut self) {
        if let Some(since) = self.pending_since.take() {
            self.waiting += now().saturating_duration_since(since);
        }
    }

    /// Adds the waiting time accumulated so far to the request's metrics.
    fn flush(&mut self) {
        self.end_wait();
        let waiting = std::mem::take(&mut self.waiting);
        if !waiting.is_zero() {
            self.state.add_request_read_duration(waiting);
        }
    }
}

impl Drop for ReadTimer {
    fn drop(&mut self) {
        self.flush();
    }
}

impl fmt::Debug for ReadTimer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadTimer")
            .field("waiting", &self.waiting)
            .field("pending_since", &self.pending_since)
            .finish_non_exhaustive()
    }
}
