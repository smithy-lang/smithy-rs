/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Bounded operation vocabulary for one acquisition queue.

use crate::client::pool::admission::ProtocolRequirement;
use proptest::prelude::*;

/// Number of harness slots that may each hold one live acquisition attempt.
pub(super) const SLOTS: u8 = 8;

/// Maximum number of reserved deliveries left uncommitted at once.
pub(super) const CROSSINGS: usize = 4;

/// Whether the cell has an admission bound.
///
/// Production never mixes the two within one cell, so each sequence runs in
/// one lane. Admission operations are meaningless in the unbounded lane and
/// are never generated for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Lane {
    /// Registrations join the FIFO and wait for a delivery.
    Bounded,
    /// Registrations start ready to establish; no demand is published.
    Unbounded,
}

impl Lane {
    /// Every lane, in the order coverage tests report them.
    pub(super) const ALL: [Self; 2] = [Self::Bounded, Self::Unbounded];

    /// Whether registrations in this lane wait for admission.
    pub(super) fn is_bounded(self) -> bool {
        self == Self::Bounded
    }
}

/// Protocol requirement selector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Requirement {
    /// Maps to [`ProtocolRequirement::H1Required`].
    H1Required,
    /// Maps to [`ProtocolRequirement::H1Compatible`].
    H1Compatible,
    /// Maps to [`ProtocolRequirement::H2Required`].
    H2Required,
}

impl Requirement {
    /// Returns the production requirement this selector names.
    pub(super) fn into_protocol(self) -> ProtocolRequirement {
        match self {
            Self::H1Required => ProtocolRequirement::H1Required,
            Self::H1Compatible => ProtocolRequirement::H1Compatible,
            Self::H2Required => ProtocolRequirement::H2Required,
        }
    }
}

/// Which demand generation an admission-side operation names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DemandSelector {
    /// The generation currently published for the FIFO head.
    Current,
    /// A retired generation, or one that was never issued.
    Stale,
}

/// Which peer-route cutoff an HTTP/2 activation offer carries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CutoffSelector {
    /// A local activation with no route priority.
    None,
    /// The cutoff the cell would record when attaching a peer route now.
    RouteCutoff,
    /// The identity of one harness slot, or none if that slot is empty.
    ///
    /// Skipped, as production would not offer, when no compatible attempt
    /// at or before that identity exists.
    Slot(u8),
}

/// One step a caller of the acquisition queue may take.
///
/// Each operation is skipped, and counted as skipped, when its slot or
/// crossing does not hold what the operation needs. The harness never issues
/// an operation the queue documents as a caller-contract panic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Operation {
    /// Registers a new attempt in an empty slot.
    Register { slot: u8, requirement: Requirement },
    /// Cancels the attempt in a slot.
    Cancel { slot: u8 },
    /// Polls the attempt in a slot with that slot's counting waker.
    Poll { slot: u8 },
    /// Polls from a different task, displacing any previously registered waker.
    PollWithNewWaker { slot: u8 },
    /// The establishment task reports its first poll.
    StartEstablishment { slot: u8 },
    /// The establishment task reports its terminal result.
    CommitEstablishment { slot: u8 },
    /// Admission reserves the FIFO head for a delivery naming a demand.
    ReserveDelivery { demand: DemandSelector },
    /// A reserved delivery arrives carrying capacity.
    CommitCapacity { crossing: u8 },
    /// A reserved delivery arrives carrying a borrowed HTTP/1 sender.
    CommitBorrowedH1 { crossing: u8 },
    /// A cell-owned HTTP/1 sender returns.
    OfferReturnedH1,
    /// An HTTP/2 generation offers an activation.
    OfferH2Activation { cutoff: CutoffSelector },
    /// Admission acknowledges a peer route for the head demand.
    SupersedeDemand { demand: DemandSelector },
    /// Drives every live attempt to a delivered outcome and asserts emptiness.
    Quiesce,
}

/// Longest generated sequence before shrinking.
const MAX_OPERATIONS: usize = 64;

/// Weighted toward `H1Compatible`, the default for most requests.
fn requirement() -> impl Strategy<Value = Requirement> {
    prop_oneof![
        2 => Just(Requirement::H1Required),
        4 => Just(Requirement::H1Compatible),
        2 => Just(Requirement::H2Required),
    ]
}

/// Weighted toward the current generation so most deliveries reserve.
fn demand_selector() -> impl Strategy<Value = DemandSelector> {
    prop_oneof![
        5 => Just(DemandSelector::Current),
        1 => Just(DemandSelector::Stale),
    ]
}

/// Mixes local activations, the queue's own cutoff, and arbitrary cutoffs.
fn cutoff() -> impl Strategy<Value = CutoffSelector> {
    prop_oneof![
        3 => Just(CutoffSelector::None),
        2 => Just(CutoffSelector::RouteCutoff),
        2 => (0u8..SLOTS).prop_map(CutoffSelector::Slot),
    ]
}

/// Generates operations weighted toward the ones that create work.
///
/// Registration is weighted highest so sequences populate several slots.
/// Cancellation is weighted low so most attempts reach a delivery. The
/// bounded lane adds the admission-side operations; the unbounded lane
/// never sees them because production never calls them for such a cell.
fn operation(lane: Lane) -> BoxedStrategy<Operation> {
    let slot = 0u8..SLOTS;
    let crossing = 0u8..CROSSINGS as u8;
    match lane {
        Lane::Unbounded => prop_oneof![
            8 => (slot.clone(), requirement())
                .prop_map(|(slot, requirement)| Operation::Register { slot, requirement }),
            3 => slot.clone().prop_map(|slot| Operation::Cancel { slot }),
            6 => slot.clone().prop_map(|slot| Operation::Poll { slot }),
            2 => slot.clone().prop_map(|slot| Operation::PollWithNewWaker { slot }),
            4 => slot.clone().prop_map(|slot| Operation::StartEstablishment { slot }),
            4 => slot.prop_map(|slot| Operation::CommitEstablishment { slot }),
            4 => Just(Operation::OfferReturnedH1),
            4 => cutoff().prop_map(|cutoff| Operation::OfferH2Activation { cutoff }),
            1 => Just(Operation::Quiesce),
        ]
        .boxed(),
        Lane::Bounded => prop_oneof![
            8 => (slot.clone(), requirement())
                .prop_map(|(slot, requirement)| Operation::Register { slot, requirement }),
            3 => slot.clone().prop_map(|slot| Operation::Cancel { slot }),
            8 => slot.clone().prop_map(|slot| Operation::Poll { slot }),
            2 => slot.clone().prop_map(|slot| Operation::PollWithNewWaker { slot }),
            5 => slot.clone().prop_map(|slot| Operation::StartEstablishment { slot }),
            4 => slot.prop_map(|slot| Operation::CommitEstablishment { slot }),
            8 => demand_selector().prop_map(|demand| Operation::ReserveDelivery { demand }),
            6 => crossing.clone().prop_map(|crossing| Operation::CommitCapacity { crossing }),
            3 => crossing.prop_map(|crossing| Operation::CommitBorrowedH1 { crossing }),
            3 => Just(Operation::OfferReturnedH1),
            3 => cutoff().prop_map(|cutoff| Operation::OfferH2Activation { cutoff }),
            2 => demand_selector().prop_map(|demand| Operation::SupersedeDemand { demand }),
            1 => Just(Operation::Quiesce),
        ]
        .boxed(),
    }
}

/// Construct crossings, local offers and cancellations from each queue residence.
pub(super) fn targeted_sequences(lane: Lane, slot: u8, other: u8) -> Vec<Vec<Operation>> {
    use DemandSelector::*;
    use Operation::*;
    let register = Register {
        slot,
        requirement: Requirement::H1Compatible,
    };
    let reserve = ReserveDelivery { demand: Current };
    let capacity = CommitCapacity { crossing: 0 };
    let borrowed = CommitBorrowedH1 { crossing: 0 };
    let poll = Poll { slot };
    let cancel = Cancel { slot };
    let start = StartEstablishment { slot };
    let finish = CommitEstablishment { slot };
    let h2 = OfferH2Activation {
        cutoff: CutoffSelector::None,
    };
    let mut sequences = Vec::new();
    let mut add = |setup: &[Operation], events: &[Operation]| {
        let mut ops = setup.to_vec();
        ops.extend_from_slice(events);
        sequences.push(ops);
    };
    add(&[], &[OfferReturnedH1, h2.clone()]);
    let mut admitted = vec![register.clone()];
    if lane.is_bounded() {
        let waiting = admitted.clone();
        let reserved = [register.clone(), poll.clone(), reserve.clone()];
        add(
            &waiting,
            &[
                Register {
                    slot: other,
                    requirement: Requirement::H2Required,
                },
                Cancel { slot: other },
                cancel.clone(),
            ],
        );
        add(
            &waiting,
            &[
                ReserveDelivery { demand: Stale },
                SupersedeDemand { demand: Stale },
                SupersedeDemand { demand: Current },
            ],
        );
        for offer in [OfferReturnedH1, h2.clone()] {
            add(&waiting, &[offer.clone()]);
            for commit in [capacity.clone(), borrowed.clone()] {
                add(&reserved, &[offer.clone(), commit.clone(), poll.clone()]);
                add(
                    &reserved,
                    &[offer.clone(), cancel.clone(), cancel.clone(), commit],
                );
            }
        }
        add(&reserved, &[borrowed, poll.clone()]);
        admitted.extend([reserve, capacity]);
    }
    add(&admitted, &[cancel.clone()]);
    for offer in [OfferReturnedH1, h2] {
        add(&admitted, &[offer.clone(), cancel.clone()]);
        add(
            &admitted,
            &[poll.clone(), poll.clone(), offer, poll.clone()],
        );
    }
    add(
        &admitted,
        &[
            poll.clone(),
            cancel.clone(),
            cancel,
            start.clone(),
            finish.clone(),
        ],
    );
    add(&admitted, &[poll.clone(), finish.clone(), poll.clone()]);
    add(&admitted, &[poll.clone(), start, finish, poll]);
    sequences
}

pub(super) fn sequence(lane: Lane) -> impl Strategy<Value = Vec<Operation>> {
    let prefix = prop_oneof![
        3 => Just(Vec::new()),
        1 => (0..SLOTS, 1..SLOTS).prop_flat_map(move |(slot, offset)|
            prop::sample::select(targeted_sequences(lane, slot, (slot + offset) % SLOTS))),
    ];
    (
        prefix,
        prop::collection::vec(operation(lane), 1..=MAX_OPERATIONS),
    )
        .prop_map(|(mut prefix, tail)| {
            prefix.extend(tail.into_iter().take(MAX_OPERATIONS - prefix.len()));
            prefix
        })
}
