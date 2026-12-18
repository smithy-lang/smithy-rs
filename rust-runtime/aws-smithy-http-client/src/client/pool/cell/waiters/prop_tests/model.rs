/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Expected state of the callers of an acquisition queue.
use super::super::WaiterId;
use crate::client::pool::admission::{
    DemandId, DemandSnapshot, ProtocolRequirement, SnapshotVersion,
};
use crate::client::pool::cell::AcquisitionOutcome;
use crate::client::pool::partition::EligibilityGroup;
use aws_smithy_runtime_api::client::result::ConnectorError;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Wake, Waker};

/// Identity carried through the queue inside an otherwise opaque outcome.
///
/// The queue never inspects an outcome, so a failed outcome stands in for
/// every variant. The token rides in the connector error's source.
#[derive(Debug)]
struct Token(u64);

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "harness token {}", self.0)
    }
}

impl Error for Token {}

/// Wraps `token` in an outcome the queue will carry without inspecting.
pub(super) fn tagged_outcome(token: u64) -> AcquisitionOutcome {
    AcquisitionOutcome::Failed(ConnectorError::other(Box::new(Token(token)), None))
}

/// Recovers the token from an outcome built by [`tagged_outcome`].
pub(super) fn token_of(outcome: &AcquisitionOutcome) -> u64 {
    let AcquisitionOutcome::Failed(error) = outcome else {
        panic!("harness only injects failed outcomes, saw {outcome:?}");
    };
    error
        .source()
        .and_then(|source| source.downcast_ref::<Token>())
        .expect("outcome did not carry a harness token")
        .0
}

/// A queue method must hand the waker to its caller. Only the driver may
/// wake it, after the queue returns and the caller would have unlocked.
#[derive(Debug, Default)]
pub(super) struct SlotWaker {
    wake_expected: AtomicBool,
}

impl Wake for SlotWaker {
    fn wake(self: Arc<Self>) {
        assert!(
            self.wake_expected.swap(false, Ordering::SeqCst),
            "unexpected wake"
        );
    }
}

/// What the harness believes one attempt's queue residence is.
///
/// Derived only from what the queue returned to the harness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
    /// Linked in the FIFO.
    Waiting,
    /// Reserved by a delivery that has not committed.
    Reserved,
    /// Reserved, and a local result arrived while the delivery was crossing.
    ReservedWithPending,
    /// Cancelled while reserved; the delivery must still commit.
    CancelledReserved,
    /// Holds a permit; the next poll starts establishment.
    Admitted,
    /// Poll handed out the permit; the task has not started.
    LaunchSubmitted,
    /// The establishment task started.
    LaunchStarted,
    /// Holds a terminal outcome; the next poll delivers it.
    HasResult(u64),
    /// The record is gone but an establishment task is still outstanding.
    Detached,
}

/// Whether an establishment task exists for a slot and what it has reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Launch {
    /// No permit has been handed out for this slot.
    None,
    /// Poll handed out a permit; the task has not reported start.
    Submitted,
    /// The task reported start and has not reported its result.
    Started,
    /// The task reported its result.
    Finished,
}

/// The harness's model of one live acquisition attempt.
#[derive(Debug)]
pub(super) struct Slot {
    /// Identity the queue assigned at registration.
    pub(super) waiter: WaiterId,
    /// Protocol the attempt accepts.
    pub(super) requirement: ProtocolRequirement,
    /// Queue residence the harness expects.
    pub(super) phase: Phase,
    /// Establishment task progress, which outlives the record.
    pub(super) launch: Launch,
    /// Waker this slot polls with.
    pub(super) waker: Arc<SlotWaker>,
    /// Polled `Pending` and the queue still holds this slot's waker. The
    /// transition that makes the next poll ready, or cancellation, must
    /// return that waker; nothing else may.
    pub(super) awaiting_wake: bool,
    /// Local result installed while a delivery was crossing.
    pub(super) pending_token: Option<u64>,
}

impl Slot {
    /// Creates a slot for a newly registered attempt.
    pub(super) fn new(waiter: WaiterId, requirement: ProtocolRequirement, phase: Phase) -> Self {
        Self {
            waiter,
            requirement,
            phase,
            launch: Launch::None,
            waker: Arc::default(),
            awaiting_wake: false,
            pending_token: None,
        }
    }

    pub(super) fn assert_owns_waker(&self, index: usize, waker: &Waker) {
        assert!(
            waker.will_wake(&Waker::from(self.waker.clone())),
            "wrong waker for slot {index}"
        );
    }

    pub(super) fn wake(&self, index: usize, waker: Waker) {
        self.assert_owns_waker(index, &waker);
        self.waker.wake_expected.store(true, Ordering::SeqCst);
        waker.wake();
        assert!(!self.waker.wake_expected.load(Ordering::SeqCst));
    }

    /// Whether the record is in the queue.
    pub(super) fn has_record(&self) -> bool {
        self.phase != Phase::Detached
    }

    /// Whether an establishment task will still call back.
    pub(super) fn task_outstanding(&self) -> bool {
        matches!(self.launch, Launch::Submitted | Launch::Started)
    }

    /// Whether the queue's compatible-protocol indexes should hold this slot.
    pub(super) fn is_indexed(&self) -> bool {
        matches!(
            self.phase,
            Phase::Reserved | Phase::Admitted | Phase::LaunchSubmitted | Phase::LaunchStarted
        )
    }

    /// Whether `pending_count` should include this slot.
    pub(super) fn is_pending(&self) -> bool {
        matches!(
            self.phase,
            Phase::Waiting
                | Phase::Reserved
                | Phase::ReservedWithPending
                | Phase::Admitted
                | Phase::LaunchSubmitted
                | Phase::LaunchStarted
        )
    }
}

/// Where each injected outcome is right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TokenPlace {
    /// Handed to the queue during the current operation; residence unknown.
    Injected,
    /// Held in a record.
    StateOwned,
    /// Returned to the harness as a detached step.
    Returned,
    /// Delivered to the attempt through poll.
    Delivered,
}

/// Tracks every injected outcome by token from injection to delivery.
#[derive(Debug, Default)]
pub(super) struct TokenLedger {
    /// Next token to allocate.
    next: u64,
    /// Current place of every token ever injected.
    places: BTreeMap<u64, TokenPlace>,
}

impl TokenLedger {
    /// Returns a fresh token.
    pub(super) fn allocate(&mut self) -> u64 {
        let token = self.next;
        self.next += 1;
        token
    }

    /// Records that `token` is being handed to the queue.
    pub(super) fn inject(&mut self, token: u64) {
        let replaced = self.places.insert(token, TokenPlace::Injected);
        assert_eq!(None, replaced, "token {token} injected twice");
    }

    /// Records that the queue returned `token` as a detached step.
    pub(super) fn returned(&mut self, token: u64) {
        let place = self.places.get_mut(&token).expect("returned unknown token");
        assert!(
            matches!(*place, TokenPlace::Injected | TokenPlace::StateOwned),
            "token {token} returned from {place:?}"
        );
        *place = TokenPlace::Returned;
    }

    /// Records that poll delivered `token` to its attempt.
    pub(super) fn delivered(&mut self, token: u64) {
        let place = self
            .places
            .get_mut(&token)
            .expect("delivered unknown token");
        assert_eq!(
            TokenPlace::StateOwned,
            *place,
            "token {token} delivered from {place:?}"
        );
        *place = TokenPlace::Delivered;
    }

    /// Everything injected this operation and not returned is state-owned.
    pub(super) fn settle(&mut self) {
        for place in self.places.values_mut() {
            if *place == TokenPlace::Injected {
                *place = TokenPlace::StateOwned;
            }
        }
    }

    /// Returns every token the queue currently holds.
    pub(super) fn state_owned(&self) -> BTreeSet<u64> {
        self.places
            .iter()
            .filter(|(_, place)| **place == TokenPlace::StateOwned)
            .map(|(token, _)| *token)
            .collect()
    }

    /// Whether a token was handed to the queue and not yet settled.
    pub(super) fn any_injected(&self) -> bool {
        self.places
            .values()
            .any(|place| *place == TokenPlace::Injected)
    }
}

/// The demand generation the queue should currently be publishing.
#[derive(Debug)]
pub(super) struct ActiveDemand {
    /// Generation identity.
    pub(super) id: DemandId,
    /// Latest version published for the generation.
    pub(super) version: SnapshotVersion,
    /// Slot the queue should describe as the FIFO head.
    pub(super) head: usize,
    /// Protocol the FIFO head accepts.
    pub(super) requirement: ProtocolRequirement,
}

/// The harness's copy of the demand generation sequence.
#[derive(Debug, Default)]
pub(super) struct DemandLedger {
    /// Generation for the current FIFO head, if the FIFO is non-empty.
    pub(super) active: Option<ActiveDemand>,
    /// Every retired generation, oldest first.
    retired: Vec<DemandId>,
    /// Next generation identity to issue.
    next_id: u64,
}

impl DemandLedger {
    /// Starts the generation for a new FIFO head and returns its snapshot.
    pub(super) fn begin(
        &mut self,
        head: usize,
        requirement: ProtocolRequirement,
        group: &EligibilityGroup,
    ) -> DemandSnapshot {
        assert!(self.active.is_none(), "began a demand while one was active");
        let id = DemandId::from_u64(self.next_id);
        self.next_id += 1;
        self.active = Some(ActiveDemand {
            id,
            version: SnapshotVersion::INITIAL,
            head,
            requirement,
        });
        DemandSnapshot::active(id, SnapshotVersion::INITIAL, requirement, group.clone())
    }

    /// Ends the active generation and returns the snapshot that retires it.
    pub(super) fn retire(&mut self) -> DemandSnapshot {
        let active = self.active.take().expect("retired without active demand");
        self.retired.push(active.id);
        DemandSnapshot::inactive(active.id, active.version.next())
    }

    /// Returns the snapshot of the active generation at its latest version.
    pub(super) fn current_snapshot(&self, group: &EligibilityGroup) -> Option<DemandSnapshot> {
        self.active.as_ref().map(|active| {
            DemandSnapshot::active(active.id, active.version, active.requirement, group.clone())
        })
    }

    /// A generation the queue must refuse: the most recently retired one, or
    /// one that was never issued.
    pub(super) fn stale_id(&self) -> DemandId {
        self.retired
            .last()
            .copied()
            .unwrap_or(DemandId::from_u64(u64::MAX))
    }
}
