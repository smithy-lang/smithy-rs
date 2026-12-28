/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::{
    fmt,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
    task::Poll,
    time::{Duration, Instant},
};

use bytes::Buf;
use http_body::Frame;

use super::state::now;

/// The reads of a request body so far, shared between the body's [`RequestBodyMeter`] and the
/// request's metrics state, so that the metrics can account for reads up to any point in time,
/// including a wait still in progress.
#[derive(Debug, Default)]
pub(crate) struct RequestBodyReads {
    waits: Mutex<Waits>,
    /// Data bytes the reads have returned.
    bytes: AtomicU64,
}

#[derive(Debug, Default)]
struct Waits {
    /// Total duration of the waits that have ended.
    ended: Duration,
    /// When the wait in progress started, if one is.
    in_progress_since: Option<Instant>,
}

impl RequestBodyReads {
    fn lock_waits(&self) -> std::sync::MutexGuard<'_, Waits> {
        // Updates cannot leave the waits inconsistent, so a poisoned lock is safe to use.
        self.waits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start_wait(&self, now: Instant) {
        self.lock_waits().in_progress_since.get_or_insert(now);
    }

    fn end_wait(&self, now: Instant) {
        let mut waits = self.lock_waits();
        if let Some(since) = waits.in_progress_since.take() {
            waits.ended += now.saturating_duration_since(since);
        }
    }

    fn add_bytes(&self, bytes: u64) {
        // Wrapping is tolerated in the theoretically-possible event of overflow
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// The total duration of the waits up to `now`, counting a wait in progress until `now`.
    pub(crate) fn total_wait(&self, now: Instant) -> Duration {
        let waits = self.lock_waits();
        waits.ended
            + waits
                .in_progress_since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }

    /// The data bytes the reads have returned so far.
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// Measures the reads of a request body, for the request's standard metrics: the time they spend
/// waiting for data, and the number of data bytes they return.
///
/// A wait starts when a read of the body returns [`Poll::Pending`], and ends when a later read
/// returns [`Poll::Ready`] or the meter is dropped. The shared waits are only updated when a wait
/// starts or ends, not on every read; the byte count is updated without locking.
pub(crate) struct RequestBodyMeter {
    reads: Arc<RequestBodyReads>,
    waiting: bool,
}

impl RequestBodyMeter {
    pub(crate) fn new(reads: Arc<RequestBodyReads>) -> Self {
        Self { reads, waiting: false }
    }

    /// Accounts for a read of the body that returned `poll`.
    pub(crate) fn observe<D: Buf, E>(&mut self, poll: &Poll<Option<Result<Frame<D>, E>>>) {
        match (poll, self.waiting) {
            (Poll::Pending, false) => {
                self.reads.start_wait(now());
                self.waiting = true;
            }
            (Poll::Ready(_), true) => {
                self.reads.end_wait(now());
                self.waiting = false;
            }
            _ => {}
        }
        if let Poll::Ready(Some(Ok(frame))) = poll {
            if let Some(data) = frame.data_ref() {
                self.reads.add_bytes(data.remaining() as u64);
            }
        }
    }
}

impl Drop for RequestBodyMeter {
    fn drop(&mut self) {
        if self.waiting {
            self.reads.end_wait(now());
        }
    }
}

impl fmt::Debug for RequestBodyMeter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestBodyMeter")
            .field("waiting", &self.waiting)
            .finish_non_exhaustive()
    }
}
