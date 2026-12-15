/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Bounded operation vocabulary and origin profiles.

use crate::client::pool::admission::ProtocolRequirement;
use crate::client::pool::partition::{EligibilityGroup, PartitionId};
use proptest::prelude::*;
use std::num::NonZeroUsize;
use std::sync::Arc;

/// Fixed partition layout and connection limit for one sequence lane.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Profile {
    /// One bounded partition with no peers.
    ///
    /// Peer borrow and route paths must stay inert. Reclaim may still close
    /// the partition's own idle connection for protocol-incompatible demand.
    Single,
    /// Four partitions sharing one eligibility group.
    ///
    /// Every partition may borrow and route to every other. This is the
    /// partitioned pool without interface bindings.
    SharedGroup,
    /// Four partitions in two eligibility groups of two.
    ///
    /// Supply is group-scoped while permits and reclaim stay origin-wide.
    TwoGroups,
    /// Four partitions, each its own eligibility group.
    ///
    /// No peer reuse is possible; reclaim remains origin-wide.
    PartitionLocal,
}

impl Profile {
    /// Every profile, in the order coverage tests report them.
    pub(super) const ALL: [Self; 4] = [
        Self::Single,
        Self::SharedGroup,
        Self::TwoGroups,
        Self::PartitionLocal,
    ];

    /// Returns the number of partitions in this profile.
    pub(super) const fn partitions(self) -> u8 {
        match self {
            Self::Single => 1,
            Self::SharedGroup | Self::TwoGroups | Self::PartitionLocal => 4,
        }
    }

    /// Returns the bounded connection limit for the origin.
    pub(super) fn limit(self) -> NonZeroUsize {
        NonZeroUsize::new(match self {
            Self::Single => 1,
            Self::SharedGroup | Self::TwoGroups | Self::PartitionLocal => 2,
        })
        .expect("profile limit is nonzero")
    }

    /// Maps a partition selector to its identity.
    pub(super) fn partition(self, selector: u8) -> PartitionId {
        match self {
            Self::Single => PartitionId::ANONYMOUS,
            _ => PartitionId::from_index((selector % self.partitions()) as usize),
        }
    }

    /// Returns every partition identity in this profile.
    pub(super) fn all_partitions(self) -> Vec<PartitionId> {
        (0..self.partitions())
            .map(|selector| self.partition(selector))
            .collect()
    }

    /// Returns the eligibility group for one partition.
    pub(super) fn group_of(self, partition: PartitionId) -> EligibilityGroup {
        match self {
            Self::Single | Self::PartitionLocal => EligibilityGroup::Partition(partition),
            Self::SharedGroup => EligibilityGroup::NetworkInterface(None),
            Self::TwoGroups => {
                let index = self
                    .all_partitions()
                    .iter()
                    .position(|candidate| *candidate == partition)
                    .expect("partition belongs to the profile");
                let interface: Arc<str> = if index < 2 {
                    Arc::from("interface-a")
                } else {
                    Arc::from("interface-b")
                };
                EligibilityGroup::NetworkInterface(Some(interface))
            }
        }
    }

    /// Returns every distinct eligibility group in this profile.
    pub(super) fn groups(self) -> Vec<EligibilityGroup> {
        let mut groups: Vec<_> = self
            .all_partitions()
            .into_iter()
            .map(|partition| self.group_of(partition))
            .collect();
        groups.sort();
        groups.dedup();
        groups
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

impl From<Requirement> for ProtocolRequirement {
    fn from(requirement: Requirement) -> Self {
        match requirement {
            Requirement::H1Required => Self::H1Required,
            Requirement::H1Compatible => Self::H1Compatible,
            Requirement::H2Required => Self::H2Required,
        }
    }
}

/// Requesting-cell verdict on a delivered assignment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Outcome {
    /// The cell committed the delivery to its waiter.
    Accepted,
    /// The cell's waiter no longer accepted the delivery.
    Refused,
    /// The delivery failed before reaching the waiter, which keeps its queue
    /// position.
    Retry,
}

/// Demand snapshot carried by an assignment acknowledgement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Successor {
    None,
    Fresh(Requirement),
    Previous,
}

/// Supplier-cell reply to an HTTP/1 idle probe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProbeReply {
    /// The supplier had an idle sender; the match resolves now.
    IdleFound,
    /// The supplier was busy and remains live.
    Busy,
    /// The supplier cell no longer exists.
    Expired,
}

/// Supplier-cell reply to an HTTP/1 exact reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReservationReply {
    /// An idle sender was taken; the match resolves now.
    Candidate,
    /// The reservation was installed to intercept the next return.
    Installed,
    /// The supplier refused the reservation and remains live.
    Rejected,
    /// The supplier cell no longer exists.
    Expired,
}

/// One state transition attempted against admission.
///
/// Slot and partition fields are selectors normalized against the state
/// present when the operation executes. An inapplicable selector leaves the
/// state unchanged, which keeps every shrunk sequence valid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Operation {
    // Demand.
    /// Publishes a fresh demand generation for one partition.
    PublishDemand {
        partition: u8,
        requirement: Requirement,
    },
    /// Republishes the current generation at the next version.
    BumpDemandVersion { partition: u8 },
    /// Publishes an inactive snapshot for the current generation.
    CancelDemand { partition: u8 },
    /// Redeliver a duplicate or older cell publication.
    ReplayDemand { partition: u8, previous: bool },

    // Permits held outside admission, standing in for connection leases.
    /// Takes one permit for an establishment that bypasses demand.
    ///
    /// Skipped when no permit is available or every permit slot is full.
    TakePermit,
    /// Returns the permit in one slot, as a closed connection's lease would.
    ReturnPermit { slot: u8 },

    // Capacity delivery.
    /// Prepares a capacity delivery and holds the assignment crossing.
    ///
    /// Skipped when every assignment slot is full.
    PrepareCapacityDelivery,
    /// Settles one held assignment of any source.
    ///
    /// `successor` selects a fresh, previously published, or absent snapshot.
    /// `stale_route` applies only to an HTTP/2 route and
    /// reports that the requesting cell found the selected generation gone.
    SettleAssignment {
        slot: u8,
        outcome: Outcome,
        successor: Successor,
        stale_route: bool,
    },

    // HTTP/1 supply and retained matches.
    /// Reports one partition's HTTP/1 supply status at the next revision.
    ///
    /// `returnable` reports an idle or returnable connection; `blocked`
    /// reports that the cell forbids peer use of it.
    PublishH1Supply {
        partition: u8,
        returnable: bool,
        blocked: bool,
    },
    /// Prepares an HTTP/1 borrow or reclaim match and holds its crossing.
    ///
    /// Skipped when every match slot is full.
    PrepareH1Match,
    /// Replies to the idle probe held in one match slot.
    ///
    /// Skipped unless that match is probing.
    H1ProbeReply { slot: u8, reply: ProbeReply },
    /// Replies to the exact reservation held in one match slot.
    ///
    /// Skipped unless that match is reserving.
    H1ReservationReply { slot: u8, reply: ReservationReply },
    /// A sender returned to a supplier holding an installed reservation.
    ///
    /// `accepted` resolves the match with the sender; otherwise the sender
    /// goes back to its cell. Skipped unless the match is waiting for a
    /// sender or cancelling.
    H1SenderReturned { slot: u8, accepted: bool },
    /// Runs one queued cancellation crossing.
    H1CancelStep,

    // HTTP/2 supply, routes, and reclaim.
    /// Reports one partition's HTTP/2 generation as accepting.
    ///
    /// `fresh_generation` replaces the partition's current generation with a
    /// new identity; otherwise the current one is reported again. `idle`
    /// reports no open streams.
    PublishH2Supply {
        partition: u8,
        fresh_generation: bool,
        idle: bool,
    },
    /// Reports that one partition has no accepting HTTP/2 generation.
    PublishH2Unavailable { partition: u8 },
    /// Prepares an HTTP/2 route and holds the assignment crossing.
    ///
    /// Skipped when every assignment slot is full.
    PrepareH2Route,
    /// Prepares an HTTP/2 idle reclaim and holds its crossing.
    ///
    /// Skipped while a reclaim crossing is already held.
    PrepareH2Reclaim,
    /// Settles the held HTTP/2 reclaim.
    ///
    /// `closed` requests closure if the selected generation is still idle.
    /// An earlier `ObserveH2Reclaim` supplies the reply when present.
    SettleH2Reclaim { closed: bool },
    /// Observe the cell response now and deliver it in a later settlement.
    ObserveH2Reclaim { closed: bool },

    // Liveness.
    /// Drains admission the way production would and checks for stalls.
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

/// Weighted toward `Accepted` so most deliveries complete.
fn outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        5 => Just(Outcome::Accepted),
        2 => Just(Outcome::Refused),
        2 => Just(Outcome::Retry),
    ]
}

/// Weighted toward replies that keep the supplier live.
fn probe_reply() -> impl Strategy<Value = ProbeReply> {
    prop_oneof![
        4 => Just(ProbeReply::IdleFound),
        3 => Just(ProbeReply::Busy),
        1 => Just(ProbeReply::Expired),
    ]
}

/// Weighted toward replies that keep the supplier live.
fn reservation_reply() -> impl Strategy<Value = ReservationReply> {
    prop_oneof![
        3 => Just(ReservationReply::Candidate),
        3 => Just(ReservationReply::Installed),
        2 => Just(ReservationReply::Rejected),
        1 => Just(ReservationReply::Expired),
    ]
}

/// Generates operations weighted toward the ones that create work.
///
/// Prepare and settle operations are no-ops until demand and supply exist,
/// so publication is weighted highest. Cancellation and version bumps are
/// weighted low so most sequences reach saturation.
fn operation(profile: Profile) -> impl Strategy<Value = Operation> {
    let partition = 0u8..profile.partitions();
    let slot = 0u8..4;
    let successor = prop_oneof![
        Just(Successor::None),
        requirement().prop_map(Successor::Fresh),
        Just(Successor::Previous),
    ];
    prop_oneof![
        8 => (partition.clone(), requirement())
            .prop_map(|(partition, requirement)| Operation::PublishDemand { partition, requirement }),
        1 => partition.clone().prop_map(|partition| Operation::BumpDemandVersion { partition }),
        2 => partition.clone().prop_map(|partition| Operation::CancelDemand { partition }),
        2 => (partition.clone(), any::<bool>()).prop_map(|(partition, previous)| Operation::ReplayDemand { partition, previous }),
        3 => Just(Operation::TakePermit),
        3 => slot.clone().prop_map(|slot| Operation::ReturnPermit { slot }),
        6 => Just(Operation::PrepareCapacityDelivery),
        6 => (slot.clone(), outcome(), successor, any::<bool>()).prop_map(
            |(slot, outcome, successor, stale_route)| Operation::SettleAssignment {
                slot,
                outcome,
                successor,
                stale_route,
            },
        ),
        6 => (partition.clone(), any::<bool>(), any::<bool>()).prop_map(
            |(partition, returnable, blocked)| Operation::PublishH1Supply {
                partition,
                returnable,
                blocked,
            },
        ),
        5 => Just(Operation::PrepareH1Match),
        4 => (slot.clone(), probe_reply())
            .prop_map(|(slot, reply)| Operation::H1ProbeReply { slot, reply }),
        4 => (slot.clone(), reservation_reply())
            .prop_map(|(slot, reply)| Operation::H1ReservationReply { slot, reply }),
        3 => (slot.clone(), any::<bool>())
            .prop_map(|(slot, accepted)| Operation::H1SenderReturned { slot, accepted }),
        2 => Just(Operation::H1CancelStep),
        6 => (partition.clone(), any::<bool>(), any::<bool>()).prop_map(
            |(partition, fresh_generation, idle)| Operation::PublishH2Supply {
                partition,
                fresh_generation,
                idle,
            },
        ),
        2 => partition.prop_map(|partition| Operation::PublishH2Unavailable { partition }),
        5 => Just(Operation::PrepareH2Route),
        3 => Just(Operation::PrepareH2Reclaim),
        2 => any::<bool>().prop_map(|closed| Operation::ObserveH2Reclaim { closed }),
        3 => any::<bool>().prop_map(|closed| Operation::SettleH2Reclaim { closed }),
        1 => Just(Operation::Quiesce),
    ]
}

/// Prefixes shared by the reachability checks and the unrestricted property.
#[derive(Clone, Copy, Debug)]
pub(super) enum Path {
    Capacity,
    H1Reuse,
    H1Reclaim,
    H2Route,
    H2Reclaim,
}

impl Path {
    pub(super) const ALL: [Self; 5] = [
        Self::Capacity,
        Self::H1Reuse,
        Self::H1Reclaim,
        Self::H2Route,
        Self::H2Reclaim,
    ];

    pub(super) fn prefix(self, profile: Profile, requester: u8, idle: bool) -> Vec<Operation> {
        use Operation::*;
        let requester = requester % profile.partitions();
        let peer = (requester ^ 1) % profile.partitions();
        let demand = |requirement| PublishDemand {
            partition: requester,
            requirement,
        };
        if matches!(self, Self::Capacity) {
            return vec![demand(Requirement::H1Compatible), PrepareCapacityDelivery];
        }
        let mut ops = vec![TakePermit; profile.limit().get()];
        match self {
            Self::Capacity => unreachable!(),
            Self::H1Reuse | Self::H1Reclaim => {
                let requirement = if matches!(self, Self::H1Reuse) {
                    Requirement::H1Compatible
                } else {
                    Requirement::H2Required
                };
                ops.extend([
                    PublishH1Supply {
                        partition: peer,
                        returnable: true,
                        blocked: false,
                    },
                    demand(requirement),
                    PrepareH1Match,
                    H1ReservationReply {
                        slot: 0,
                        reply: ReservationReply::Candidate,
                    },
                ]);
            }
            Self::H2Route => ops.extend([
                PublishH2Supply {
                    partition: peer,
                    fresh_generation: true,
                    idle,
                },
                demand(Requirement::H2Required),
                PrepareH2Route,
            ]),
            Self::H2Reclaim => ops.extend([
                PublishH2Supply {
                    partition: peer,
                    fresh_generation: true,
                    idle: true,
                },
                demand(Requirement::H1Required),
                PrepareH2Reclaim,
                SettleH2Reclaim { closed: true },
            ]),
        }
        ops
    }
}

/// Some sequences begin with a guaranteed crossing. Subsequent operations
/// can settle, cancel or replace the resulting demand and supply.
pub(super) fn sequence(profile: Profile) -> impl Strategy<Value = Vec<Operation>> {
    let prefix = prop_oneof![
        3 => Just(Vec::new()),
        1 => (prop::sample::select(Path::ALL.to_vec()), 0..profile.partitions(), any::<bool>())
            .prop_map(move |(path, requester, idle)| path.prefix(profile, requester, idle)),
    ];
    (
        prefix,
        prop::collection::vec(operation(profile), 1..=MAX_OPERATIONS),
    )
        .prop_map(|(mut prefix, tail)| {
            prefix.extend(tail.into_iter().take(MAX_OPERATIONS - prefix.len()));
            prefix
        })
}
