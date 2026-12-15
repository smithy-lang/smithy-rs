/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Applies operation sequences to production admission state.
//!
//! The harness owns one [`AdmissionState`] and stands in for every cell.
//! Prepared crossings that production hands to a detached action are held in
//! harness slots until a later operation settles them the way the action
//! would. After each operation the harness checks the relationships that no
//! single sub-state can see: permit conservation across admission and held
//! slots, assignment ownership, and match ownership.
//!
//! [`Harness::quiesce`] drains admission using the production action order
//! and then asserts that "nothing to do" is true of the raw state. That is the
//! liveness check: a readiness index that drifted from demand and supply shows
//! up as an assertion instead of a request that never completes.
//!
//! The harness states each selection rule a second time, in terms of record
//! fields read from the audit snapshots, and never through a production
//! selector. Every production selection is checked against that statement
//! when it is made (`checked_*`), the selection indexes are checked against
//! it after every operation (`audit_selection_indexes`), and the absence of
//! further selections is checked against it at quiesce (`assert_quiescent`).
//! Production's own `assert_consistent` checks its indexes against its
//! selectors; a selector and index that agree with each other but not with
//! the records fail only here.
//!
//! Not checked:
//!
//! - Which member of an eligible set a selector picks. The harness checks
//!   that a selected supplier, group, or head is eligible, not that it is the
//!   oldest or next in rotation.
//! - Cells, locks, wakers, and detached actions. Crossings are settled by
//!   direct calls in operation order; no two crossings run concurrently.
//! - Reclaim with `can_reclaim_h2_for_h1` disabled. The harness drives
//!   [`AdmissionState`] below that gate.
//! - The `MAX_H1_SUPPLIER_CHECKS` traversal bound. No profile has enough
//!   partitions for the bound to truncate a scan.
//! - Permit identity. Conservation is checked by count.

use super::super::demand::{DemandAudit, DemandResidence, DemandState, PreparedCapacityDelivery};
use super::super::h1::{
    H1MatchAudit, H1MatchId, H1MatchKind, H1MatchPhase, H1SupplierAudit, H1SupplyAudit,
    H1SupplyOutcome, H1SupplyStatus, PreparedH1Match,
};
use super::super::h2::{H2SupplyAudit, H2SupplyStatus, PreparedH2Reclaim, PreparedH2Route};
use super::super::{
    AdmissionState, CapacityPermit, DemandAssignment, DemandAssignmentOutcome, DemandId,
    DemandSnapshot, ProtocolRequirement, SnapshotVersion, SupplyRevision,
};
use super::operation_sequence::{
    Operation, Outcome, ProbeReply, Profile, Requirement, ReservationReply,
};
use crate::client::pool::cell::h2::H2GenerationId;
use crate::client::pool::partition::{EligibilityGroup, PartitionId};

/// Permits the harness may hold on behalf of established connections.
const PERMIT_SLOTS: usize = 4;
/// Assignment crossings the harness may hold on behalf of requesting cells.
const ASSIGNMENT_SLOTS: usize = 4;
/// HTTP/1 match crossings the harness may hold on behalf of supplier cells.
const MATCH_SLOTS: usize = 4;
/// Upper bound on quiesce iterations before the harness reports a livelock.
const QUIESCE_STEP_LIMIT: usize = 4_096;

/// Resource a held assignment will deliver.
#[derive(Debug)]
enum AssignmentSource {
    /// Permit removed from admission for a new establishment.
    Capacity(CapacityPermit),
    /// Sender borrowed through a retained HTTP/1 match.
    BorrowedH1 {
        match_id: H1MatchId,
        supplier: PartitionId,
    },
    /// Route to a peer HTTP/2 generation.
    H2Route(PreparedH2Route),
}

/// One assignment crossing to a requesting cell.
#[derive(Debug)]
struct HeldAssignment {
    /// Assignment admission is waiting to have settled.
    assignment: DemandAssignment,
    /// Resource the crossing carries, and what settling it must release.
    source: AssignmentSource,
}

/// Per-partition monotonic identities the cell would allocate.
#[derive(Debug, Default)]
struct PartitionCounters {
    /// Last demand identity published for this partition.
    next_demand: u64,
    /// Last HTTP/1 supply revision reported for this partition.
    next_h1_revision: u64,
    /// Last HTTP/2 supply revision reported for this partition.
    next_h2_revision: u64,
    /// Last HTTP/2 generation identity issued for this partition.
    next_generation: u64,
    /// Generation the partition currently reports as accepting, if any.
    current_generation: Option<H2GenerationId>,
}

/// Counts of what one sequence exercised, for coverage reporting.
#[derive(Debug, Default, Eq, PartialEq)]
pub(in crate::client::pool::admission) struct SequenceReport {
    /// Operations applied, including those skipped for want of a slot.
    pub(in crate::client::pool::admission) operations: usize,
    /// Capacity deliveries prepared, by operation or at quiesce.
    pub(in crate::client::pool::admission) capacity_deliveries: usize,
    /// HTTP/1 matches that resolved into a borrowed-sender assignment.
    pub(in crate::client::pool::admission) h1_borrows: usize,
    /// HTTP/1 matches that resolved into a capacity reclaim.
    pub(in crate::client::pool::admission) h1_reclaims: usize,
    /// HTTP/2 routes prepared, by operation or at quiesce.
    pub(in crate::client::pool::admission) h2_routes: usize,
    /// HTTP/2 reclaims settled, whether or not the connection closed.
    pub(in crate::client::pool::admission) h2_reclaims: usize,
    /// Iterations of the quiesce loop, including the terminating one.
    pub(in crate::client::pool::admission) quiesce_steps: usize,
}

/// Production admission state plus every handle a cell would be holding.
pub(in crate::client::pool::admission) struct Harness {
    /// Partition layout and limit the sequence was generated for.
    profile: Profile,
    /// State under test.
    state: AdmissionState,
    /// Permits held by established connections.
    permits: [Option<CapacityPermit>; PERMIT_SLOTS],
    /// Assignments crossing to requesting cells.
    assignments: [Option<HeldAssignment>; ASSIGNMENT_SLOTS],
    /// HTTP/1 matches crossing to supplier cells.
    matches: [Option<H1MatchId>; MATCH_SLOTS],
    /// HTTP/2 reclaim crossing to its connection cell.
    h2_reclaim: Option<PreparedH2Reclaim>,
    /// Identity counters, indexed like `profile.all_partitions()`.
    counters: Vec<PartitionCounters>,
    /// Coverage counts accumulated so far.
    report: SequenceReport,
}

/// Runs one sequence and returns what it exercised.
pub(in crate::client::pool::admission) fn run_sequence(
    profile: Profile,
    operations: &[Operation],
) -> SequenceReport {
    Harness::after(profile, operations).drain()
}

/// Measures only explicit operations, then performs the usual teardown.
pub(in crate::client::pool::admission) fn run_before_quiesce(profile: Profile, operations: &[Operation]) -> SequenceReport {
    let mut harness = Harness::after(profile, operations);
    let report = std::mem::take(&mut harness.report);
    harness.drain();
    report
}

impl Harness {
    fn after(profile: Profile, operations: &[Operation]) -> Self {
        let mut harness = Self::new(profile);
        for operation in operations {
            harness.apply(operation);
        }
        harness
    }

    fn drain(mut self) -> SequenceReport {
        self.quiesce();
        self.finish()
    }

    /// Creates a harness over fresh admission state for `profile`.
    pub(in crate::client::pool::admission) fn new(profile: Profile) -> Self {
        assert!(
            profile.limit().get() <= PERMIT_SLOTS,
            "permit slots must hold every permit the profile can issue"
        );
        Self {
            profile,
            state: AdmissionState::new(profile.limit()),
            permits: Default::default(),
            assignments: Default::default(),
            matches: Default::default(),
            h2_reclaim: None,
            counters: (0..profile.partitions())
                .map(|_| PartitionCounters::default())
                .collect(),
            report: SequenceReport::default(),
        }
    }

    /// Applies one operation and audits the result.
    pub(in crate::client::pool::admission) fn apply(&mut self, operation: &Operation) {
        self.report.operations += 1;
        match operation.clone() {
            Operation::PublishDemand {
                partition,
                requirement,
            } => self.publish_demand(partition, requirement),
            Operation::BumpDemandVersion { partition } => self.bump_demand_version(partition),
            Operation::CancelDemand { partition } => self.cancel_demand(partition),
            Operation::TakePermit => self.take_permit(),
            Operation::ReturnPermit { slot } => self.return_permit(slot),
            Operation::PrepareCapacityDelivery => self.prepare_capacity_delivery(),
            Operation::SettleAssignment {
                slot,
                outcome,
                successor,
                stale_route,
            } => self.settle_assignment(slot, outcome, successor, stale_route),
            Operation::PublishH1Supply {
                partition,
                returnable,
                blocked,
            } => self.publish_h1_supply(partition, returnable, blocked),
            Operation::PrepareH1Match => self.prepare_h1_match(),
            Operation::H1ProbeReply { slot, reply } => self.h1_probe_reply(slot, reply),
            Operation::H1ReservationReply { slot, reply } => self.h1_reservation_reply(slot, reply),
            Operation::H1SenderReturned { slot, accepted } => {
                self.h1_sender_returned(slot, accepted)
            }
            Operation::H1CancelStep => self.h1_cancel_step(),
            Operation::PublishH2Supply {
                partition,
                fresh_generation,
                idle,
            } => self.publish_h2_supply(partition, fresh_generation, idle),
            Operation::PublishH2Unavailable { partition } => self.publish_h2_unavailable(partition),
            Operation::PrepareH2Route => self.prepare_h2_route(),
            Operation::PrepareH2Reclaim => self.prepare_h2_reclaim(),
            Operation::SettleH2Reclaim { closed } => self.settle_h2_reclaim(closed),
            Operation::Quiesce => self.quiesce(),
        }
        self.audit();
    }

    /// Returns every permit to admission and then returns the coverage report.
    ///
    /// Each capacity crossing is refused and each established connection
    /// closes, so every permit goes back through `return_permit`; a permit
    /// dropped instead panics in test builds. The final audit then checks
    /// that admission holds its full limit.
    pub(in crate::client::pool::admission) fn finish(mut self) -> SequenceReport {
        self.audit();
        for slot in 0..ASSIGNMENT_SLOTS {
            let carries_permit = matches!(
                &self.assignments[slot],
                Some(HeldAssignment {
                    source: AssignmentSource::Capacity(_),
                    ..
                })
            );
            if carries_permit {
                self.settle_assignment(slot as u8, Outcome::Refused, false, false);
            }
        }
        while self.return_one_held_permit() {}
        self.audit();
        self.report
    }

    // Identity helpers.

    /// Resolves an operation's partition selector within the profile.
    fn partition(&self, selector: u8) -> PartitionId {
        self.profile.partition(selector)
    }

    /// Returns the identity counters for one partition.
    fn counters(&mut self, partition: PartitionId) -> &mut PartitionCounters {
        let index = self
            .profile
            .all_partitions()
            .iter()
            .position(|candidate| *candidate == partition)
            .expect("partition belongs to the profile");
        &mut self.counters[index]
    }

    /// Allocates the next demand identity for one partition.
    fn next_demand_id(&mut self, partition: PartitionId) -> DemandId {
        let counters = self.counters(partition);
        counters.next_demand += 1;
        DemandId::from_u64(counters.next_demand)
    }

    /// Builds the supplier-live outcome a cell reports after a match settles.
    ///
    /// The status never blocks peer use; `PublishH1Supply` is the only way
    /// to set that flag.
    fn h1_live(&mut self, supplier: PartitionId, returnable: bool) -> H1SupplyOutcome {
        let counters = self.counters(supplier);
        counters.next_h1_revision += 1;
        H1SupplyOutcome::supplier_live(
            supplier,
            SupplyRevision::new(
                counters.next_h1_revision,
                H1SupplyStatus {
                    has_returnable_connection: returnable,
                    peer_use_blocked: false,
                },
            ),
        )
    }

    /// Builds the next HTTP/2 supply revision for one partition.
    fn h2_revision(
        &mut self,
        supplier: PartitionId,
        status: H2SupplyStatus,
    ) -> SupplyRevision<H2SupplyStatus> {
        let counters = self.counters(supplier);
        counters.next_h2_revision += 1;
        SupplyRevision::new(counters.next_h2_revision, status)
    }

    /// Returns the first empty slot, if any.
    fn free_slot<T>(slots: &[Option<T>]) -> Option<usize> {
        slots.iter().position(Option::is_none)
    }

    /// Simulates a closed connection returning its lease.
    fn return_one_held_permit(&mut self) -> bool {
        let Some(slot) = self.permits.iter().position(Option::is_some) else {
            return false;
        };
        let permit = self.permits[slot].take().expect("slot was occupied");
        self.state.return_permit(permit);
        true
    }

    /// Builds the successor the requesting cell would publish on settlement.
    fn successor_snapshot(&mut self, requester: PartitionId) -> DemandSnapshot {
        let requirement = self
            .state
            .demand
            .latest_for_test(&requester)
            .and_then(|latest| match &latest.state {
                DemandState::Active { requirement, .. } => Some(*requirement),
                DemandState::Inactive => None,
            })
            .unwrap_or(ProtocolRequirement::H1Compatible);
        let id = self.next_demand_id(requester);
        DemandSnapshot::active(
            id,
            SnapshotVersion::INITIAL,
            requirement,
            self.profile.group_of(requester),
        )
    }

    /// Forgets a match the harness no longer holds a crossing for.
    fn clear_match_slot(&mut self, match_id: H1MatchId) {
        for slot in &mut self.matches {
            if *slot == Some(match_id) {
                *slot = None;
            }
        }
    }

    // Demand.
    //
    // Each handler applies one `Operation` variant of the same name. Handlers
    // return without effect when the operation's precondition does not hold,
    // as documented on the variant.

    fn publish_demand(&mut self, partition: u8, requirement: Requirement) {
        let partition = self.partition(partition);
        let id = self.next_demand_id(partition);
        let snapshot = DemandSnapshot::active(
            id,
            SnapshotVersion::INITIAL,
            requirement.into(),
            self.profile.group_of(partition),
        );
        self.state.apply_demand_snapshot(partition, snapshot);
    }

    fn bump_demand_version(&mut self, partition: u8) {
        let partition = self.partition(partition);
        let Some(latest) = self.state.demand.latest_for_test(&partition).cloned() else {
            return;
        };
        let DemandState::Active {
            requirement,
            eligibility_group,
        } = latest.state
        else {
            return;
        };
        self.state.apply_demand_snapshot(
            partition,
            DemandSnapshot::active(
                latest.id,
                latest.version.next(),
                requirement,
                eligibility_group,
            ),
        );
    }

    fn cancel_demand(&mut self, partition: u8) {
        let partition = self.partition(partition);
        let Some(latest) = self.state.demand.latest_for_test(&partition).cloned() else {
            return;
        };
        if !latest.is_active() {
            return;
        }
        self.state.apply_demand_snapshot(
            partition,
            DemandSnapshot::inactive(latest.id, latest.version.next()),
        );
    }

    // Permits.

    fn take_permit(&mut self) {
        let Some(slot) = Self::free_slot(&self.permits) else {
            return;
        };
        if let Some(permit) = self.state.take_permit() {
            self.permits[slot] = Some(permit);
        }
    }

    fn return_permit(&mut self, slot: u8) {
        if let Some(permit) = self.permits[slot as usize % PERMIT_SLOTS].take() {
            self.state.return_permit(permit);
        }
    }

    // Capacity delivery.

    fn prepare_capacity_delivery(&mut self) {
        let Some(slot) = Self::free_slot(&self.assignments) else {
            return;
        };
        if let Some(prepared) = self.checked_capacity_delivery() {
            self.assignments[slot] = Some(HeldAssignment {
                assignment: prepared.assignment,
                source: AssignmentSource::Capacity(prepared.permit),
            });
        }
    }

    /// Settles a held assignment and releases the resource it carried.
    ///
    /// Each source follows its production guard: an accepted permit becomes
    /// an establishment lease and any other outcome returns it; a borrowed
    /// sender settles the assignment and then the match; a route first
    /// withdraws the generation when `stale_route` says the cell found it gone.
    fn settle_assignment(
        &mut self,
        slot: u8,
        outcome: Outcome,
        successor: bool,
        stale_route: bool,
    ) {
        let Some(held) = self.assignments[slot as usize % ASSIGNMENT_SLOTS].take() else {
            return;
        };
        let requester = held.assignment.requester;
        let successor = successor.then(|| self.successor_snapshot(requester));
        let outcome = match outcome {
            Outcome::Accepted => DemandAssignmentOutcome::Accepted { successor },
            Outcome::Refused => DemandAssignmentOutcome::Refused { successor },
            Outcome::Retry => DemandAssignmentOutcome::RetrySamePosition,
        };
        match held.source {
            AssignmentSource::Capacity(permit) => {
                // An accepted permit becomes the establishment's lease. Any
                // other outcome returns it before the assignment settles, as
                // `DeliveryGuard` does.
                match &outcome {
                    DemandAssignmentOutcome::Accepted { .. } => {
                        let slot = Self::free_slot(&self.permits)
                            .expect("permit slots hold every issued permit");
                        self.permits[slot] = Some(permit);
                    }
                    _ => self.state.return_permit(permit),
                }
                self.state.settle_assignment(&held.assignment, outcome);
            }
            AssignmentSource::BorrowedH1 { match_id, supplier } => {
                // `settle_borrow_delivery`: the assignment settles, then the
                // supplier cell reports its status and the match is removed.
                self.state.settle_assignment(&held.assignment, outcome);
                let live = self.h1_live(supplier, true);
                self.state.h1_supply.settle_match_for_test(match_id, live);
            }
            AssignmentSource::H2Route(prepared) => {
                if stale_route {
                    let AdmissionState {
                        h2_supply, demand, ..
                    } = &mut self.state;
                    h2_supply.remove_exact_generation_for_test(
                        &prepared.supplier,
                        prepared.generation,
                        demand,
                    );
                }
                self.state.settle_assignment(&held.assignment, outcome);
            }
        }
    }

    // HTTP/1 supply and matches.

    fn publish_h1_supply(&mut self, partition: u8, returnable: bool, blocked: bool) {
        let partition = self.partition(partition);
        let group = self.profile.group_of(partition);
        let counters = self.counters(partition);
        counters.next_h1_revision += 1;
        let revision = SupplyRevision::new(
            counters.next_h1_revision,
            H1SupplyStatus {
                has_returnable_connection: returnable,
                peer_use_blocked: blocked,
            },
        );
        self.state
            .h1_supply
            .apply_revision_for_test(partition, group, revision);
    }

    fn prepare_h1_match(&mut self) {
        let Some(slot) = Self::free_slot(&self.matches) else {
            return;
        };
        if let Some(prepared) = self.checked_h1_match() {
            self.matches[slot] = Some(prepared.match_id());
        }
    }

    /// Returns the match in one slot if admission still retains it.
    fn held_match(&self, slot: u8) -> Option<(usize, H1MatchId, H1MatchAudit)> {
        let slot = slot as usize % MATCH_SLOTS;
        let match_id = self.matches[slot]?;
        let audit = self.state.h1_supply.match_audit(match_id)?;
        Some((slot, match_id, audit))
    }

    fn h1_probe_reply(&mut self, slot: u8, reply: ProbeReply) {
        let Some((slot, match_id, audit)) = self.held_match(slot) else {
            return;
        };
        if audit.phase != H1MatchPhase::ProbingIdle {
            return;
        }
        match reply {
            ProbeReply::IdleFound => {
                if !self
                    .state
                    .h1_supply
                    .probe_found_candidate_for_test(match_id)
                {
                    self.reject_candidate(match_id, audit.supplier);
                    self.matches[slot] = None;
                    return;
                }
                self.resolve_match(match_id, audit.supplier);
                self.matches[slot] = None;
            }
            ProbeReply::Busy | ProbeReply::Expired => {
                let outcome = if reply == ProbeReply::Busy {
                    self.h1_live(audit.supplier, true)
                } else {
                    H1SupplyOutcome::supplier_expired(audit.supplier)
                };
                let AdmissionState {
                    h1_supply, demand, ..
                } = &mut self.state;
                if h1_supply
                    .probe_missed_for_test(match_id, demand, outcome)
                    .is_none()
                {
                    self.matches[slot] = None;
                }
            }
        }
    }

    fn h1_reservation_reply(&mut self, slot: u8, reply: ReservationReply) {
        let Some((slot, match_id, audit)) = self.held_match(slot) else {
            return;
        };
        if audit.phase != H1MatchPhase::Reserving {
            return;
        }
        match reply {
            ReservationReply::Candidate => {
                if !self
                    .state
                    .h1_supply
                    .reservation_settled_for_test(match_id, true)
                {
                    self.reject_candidate(match_id, audit.supplier);
                    self.matches[slot] = None;
                    return;
                }
                self.resolve_match(match_id, audit.supplier);
                self.matches[slot] = None;
            }
            ReservationReply::Installed => {
                self.state
                    .h1_supply
                    .reservation_settled_for_test(match_id, false);
            }
            ReservationReply::Rejected => {
                let live = self.h1_live(audit.supplier, true);
                self.state.h1_supply.settle_match_for_test(match_id, live);
                self.matches[slot] = None;
            }
            ReservationReply::Expired => {
                self.state.h1_supply.settle_match_for_test(
                    match_id,
                    H1SupplyOutcome::supplier_expired(audit.supplier),
                );
                self.matches[slot] = None;
            }
        }
    }

    fn h1_sender_returned(&mut self, slot: u8, accepted: bool) {
        let Some((slot, match_id, audit)) = self.held_match(slot) else {
            return;
        };
        if !matches!(
            audit.phase,
            H1MatchPhase::WaitingForSender | H1MatchPhase::Cancelling
        ) {
            return;
        }
        if accepted {
            self.resolve_match(match_id, audit.supplier);
        } else {
            self.reject_candidate(match_id, audit.supplier);
        }
        self.matches[slot] = None;
    }

    fn h1_cancel_step(&mut self) {
        let Some(prepared) = self.state.h1_supply.prepare_cancellation() else {
            return;
        };
        let match_id = prepared.match_id();
        let live = self.h1_live(prepared.supplier(), true);
        self.state.h1_supply.settle_match_for_test(match_id, live);
        self.clear_match_slot(match_id);
    }

    /// Mirrors `h1::reject_candidate`: the sender goes back to its cell.
    fn reject_candidate(&mut self, match_id: H1MatchId, supplier: PartitionId) {
        let live = self.h1_live(supplier, true);
        self.state.h1_supply.settle_match_for_test(match_id, live);
    }

    /// Mirrors `h1::resolve_match` for a match whose sender is available.
    fn resolve_match(&mut self, match_id: H1MatchId, supplier: PartitionId) {
        let Some(retained) = self.state.h1_supply.begin_resolution_for_test(match_id) else {
            self.reject_candidate(match_id, supplier);
            return;
        };
        if retained.cancelled
            || !self
                .state
                .demand
                .is_current_queued(&retained.requester, retained.demand)
        {
            self.reject_candidate(match_id, retained.supplier);
            return;
        }
        match retained.kind {
            H1MatchKind::BorrowSender => {
                let Some(slot) = Self::free_slot(&self.assignments) else {
                    self.reject_candidate(match_id, retained.supplier);
                    return;
                };
                let assignment_id = self.state.take_assignment_id();
                let old_group = self.state.demand.group_for(&retained.requester);
                let Some(assignment) = self.state.demand.prepare_h1_assignment(
                    &retained.requester,
                    retained.demand,
                    assignment_id,
                ) else {
                    self.reject_candidate(match_id, retained.supplier);
                    return;
                };
                self.state
                    .reconcile_demand_indexes(&assignment.requester, old_group);
                self.report.h1_borrows += 1;
                self.assignments[slot] = Some(HeldAssignment {
                    assignment,
                    source: AssignmentSource::BorrowedH1 {
                        match_id,
                        supplier: retained.supplier,
                    },
                });
            }
            H1MatchKind::ReclaimCapacity => {
                // `H1CapacityReclaim`: the connection closes, its lease returns
                // the permit, then the match settles with the supplier's
                // post-close status.
                let closed = self.return_one_held_permit();
                self.report.h1_reclaims += 1;
                let outcome = self.h1_live(retained.supplier, !closed);
                self.state
                    .h1_supply
                    .settle_match_for_test(match_id, outcome);
            }
        }
    }

    // HTTP/2 supply, routes, and reclaim.

    fn publish_h2_supply(&mut self, partition: u8, fresh_generation: bool, idle: bool) {
        let partition = self.partition(partition);
        let group = self.profile.group_of(partition);
        let counters = self.counters(partition);
        let generation = match counters.current_generation {
            Some(current) if !fresh_generation => current,
            _ => {
                counters.next_generation += 1;
                H2GenerationId::for_test(counters.next_generation)
            }
        };
        counters.current_generation = Some(generation);
        let revision = self.h2_revision(partition, H2SupplyStatus::Accepting { generation, idle });
        let AdmissionState {
            h2_supply, demand, ..
        } = &mut self.state;
        h2_supply.apply_revision_for_test(partition, group, revision, demand);
    }

    fn publish_h2_unavailable(&mut self, partition: u8) {
        let partition = self.partition(partition);
        let group = self.profile.group_of(partition);
        self.counters(partition).current_generation = None;
        let revision = self.h2_revision(partition, H2SupplyStatus::Unavailable);
        let AdmissionState {
            h2_supply, demand, ..
        } = &mut self.state;
        h2_supply.apply_revision_for_test(partition, group, revision, demand);
    }

    fn prepare_h2_route(&mut self) {
        let Some(slot) = Self::free_slot(&self.assignments) else {
            return;
        };
        if let Some(route) = self.checked_h2_route() {
            self.assignments[slot] = Some(HeldAssignment {
                assignment: route.assignment.clone(),
                source: AssignmentSource::H2Route(route),
            });
        }
    }

    fn prepare_h2_reclaim(&mut self) {
        if self.h2_reclaim.is_some() {
            return;
        }
        if let Some(prepared) = self.checked_h2_reclaim() {
            self.h2_reclaim = Some(prepared);
        }
    }

    fn settle_h2_reclaim(&mut self, closed: bool) {
        let Some(prepared) = self.h2_reclaim.take() else {
            return;
        };
        self.report.h2_reclaims += 1;
        let status = if closed {
            // `reclaim_idle_h2` logically closed the generation; its lease
            // returned the permit before admission settled the reclaim.
            self.return_one_held_permit();
            self.counters(prepared.supplier).current_generation = None;
            H2SupplyStatus::Unavailable
        } else {
            match self.counters(prepared.supplier).current_generation {
                Some(generation) => H2SupplyStatus::Accepting {
                    generation,
                    idle: false,
                },
                None => H2SupplyStatus::Unavailable,
            }
        };
        let revision = self.h2_revision(prepared.supplier, status);
        let AdmissionState {
            h2_supply, demand, ..
        } = &mut self.state;
        h2_supply.settle_reclaim_for_test(&prepared, Some(revision), demand);
    }

    // Liveness.

    /// Drains admission in production action order, then checks for stalls.
    ///
    /// Each prepared crossing is settled the way its detached action most
    /// commonly would: permits and routes are accepted, HTTP/1 matches find an
    /// idle sender, and reclaims close their connection. Every step removes a
    /// demand, a match, a generation, or a permit from play, so the loop
    /// terminates.
    pub(in crate::client::pool::admission) fn quiesce(&mut self) {
        let mut steps = 0;
        loop {
            steps += 1;
            self.report.quiesce_steps += 1;
            assert!(
                steps <= QUIESCE_STEP_LIMIT,
                "quiesce did not converge after {QUIESCE_STEP_LIMIT} steps"
            );
            if let Some(prepared) = self.state.h1_supply.prepare_cancellation() {
                let match_id = prepared.match_id();
                let live = self.h1_live(prepared.supplier(), true);
                self.state.h1_supply.settle_match_for_test(match_id, live);
                self.clear_match_slot(match_id);
                continue;
            }
            if let Some(prepared) = self.checked_capacity_delivery() {
                let slot =
                    Self::free_slot(&self.permits).expect("permit slots hold every issued permit");
                self.permits[slot] = Some(prepared.permit);
                self.state.settle_assignment(
                    &prepared.assignment,
                    DemandAssignmentOutcome::Accepted { successor: None },
                );
                continue;
            }
            if let Some(route) = self.checked_h2_route() {
                self.state.settle_assignment(
                    &route.assignment,
                    DemandAssignmentOutcome::Accepted { successor: None },
                );
                continue;
            }
            if let Some(prepared) = self.checked_h1_match() {
                let match_id = prepared.match_id();
                let supplier = prepared.supplier();
                let resolving = match prepared {
                    PreparedH1Match::ProbeIdle(_) => self
                        .state
                        .h1_supply
                        .probe_found_candidate_for_test(match_id),
                    PreparedH1Match::Reserve(_) => self
                        .state
                        .h1_supply
                        .reservation_settled_for_test(match_id, true),
                };
                assert!(resolving, "freshly prepared match refused its candidate");
                self.resolve_match_for_quiesce(match_id, supplier);
                continue;
            }
            if let Some(prepared) = self.checked_h2_reclaim() {
                self.h2_reclaim = Some(prepared);
                self.settle_h2_reclaim(true);
                continue;
            }
            break;
        }
        self.assert_quiescent();
    }

    // Checked selection.
    //
    // Each wrapper runs one production selector, then checks the selection
    // against the raw records the selector should have read. Together with
    // `assert_quiescent`, which checks that nothing was missed, this gives
    // the harness its own statement of each selection rule.

    /// Selects a capacity delivery and checks it went to the queued origin head.
    fn checked_capacity_delivery(&mut self) -> Option<PreparedCapacityDelivery> {
        let demand = self.state.demand.audit();
        let expected = (self.state.capacity.available > 0)
            .then(|| queued_head(&demand))
            .flatten();
        let prepared = self.state.prepare_capacity_delivery();
        assert_eq!(
            prepared
                .as_ref()
                .map(|prepared| prepared.assignment.requester),
            expected.map(|head| head.requester),
            "capacity delivery did not go to the queued origin head"
        );
        if prepared.is_some() {
            self.report.capacity_deliveries += 1;
        }
        prepared
    }

    /// Selects an HTTP/1 match and checks the pair against the records.
    ///
    /// Borrow may select any selectable peer in the head's group; reclaim
    /// for an HTTP/1-capable head may select any selectable peer; reclaim
    /// for an HTTP/2-required head may select any selectable supplier at
    /// all. The harness checks membership in that set, not which member,
    /// because FIFO position is production's own order.
    fn checked_h1_match(&mut self) -> Option<PreparedH1Match> {
        let demand = self.state.demand.audit();
        let h1 = self.state.h1_supply.audit();
        let head = queued_head(&demand).filter(|head| {
            !h1.by_requester
                .iter()
                .any(|(requester, _)| *requester == head.requester)
        });
        let prepared = self.state.h1_supply.prepare_match(&self.state.demand);
        let Some(head) = head else {
            assert!(
                prepared.is_none(),
                "HTTP/1 match prepared with no eligible origin head"
            );
            return None;
        };
        let expected_kind = if head.requirement.accepts_h1() {
            if has_selectable_h1_peer(&h1, Some(&head.group), head.requester) {
                Some(H1MatchKind::BorrowSender)
            } else if has_selectable_h1_peer(&h1, None, head.requester) {
                Some(H1MatchKind::ReclaimCapacity)
            } else {
                None
            }
        } else if h1.suppliers.iter().any(|(_, record)| h1_selectable(record)) {
            Some(H1MatchKind::ReclaimCapacity)
        } else {
            None
        };
        let Some(prepared) = prepared else {
            assert_eq!(
                expected_kind, None,
                "HTTP/1 match not prepared for head {:?} with selectable supply",
                head.requester
            );
            return None;
        };
        let retained = self
            .state
            .h1_supply
            .match_audit(prepared.match_id())
            .expect("prepared match is retained");
        assert_eq!(
            Some(retained.kind),
            expected_kind,
            "HTTP/1 match kind does not follow the records"
        );
        assert_eq!(
            retained.requester, head.requester,
            "HTTP/1 match requester is not the queued origin head"
        );
        let (_, record) = h1
            .suppliers
            .iter()
            .find(|(supplier, _)| *supplier == prepared.supplier())
            .expect("HTTP/1 match supplier is indexed");
        assert!(
            h1_selectable(record),
            "HTTP/1 match selected an unselectable supplier"
        );
        let peer_required = head.requirement.accepts_h1();
        assert!(
            !peer_required || prepared.supplier() != head.requester,
            "HTTP/1 match selected the requester as its own supplier"
        );
        if retained.kind == H1MatchKind::BorrowSender {
            assert_eq!(
                record.eligibility_group, head.group,
                "HTTP/1 borrow crossed an eligibility group"
            );
        }
        Some(prepared)
    }

    /// Selects an HTTP/2 route and checks the pair against the records.
    ///
    /// Which ready group is served depends on production's rotation; the
    /// harness checks only that the served group was ready and that the
    /// route pairs its queued head with an accepting peer in that group.
    fn checked_h2_route(&mut self) -> Option<PreparedH2Route> {
        let demand = self.state.demand.audit();
        let h2 = self.state.h2_supply.audit();
        let any_ready = self.profile.groups().into_iter().any(|group| {
            queued_group_head(&demand, &group).is_some_and(|head| {
                head.requirement.accepts_h2() && has_accepting_h2_peer(&h2, &group, head.requester)
            })
        });
        let route = self.state.prepare_h2_route();
        assert_eq!(
            route.is_some(),
            any_ready,
            "HTTP/2 route preparation does not follow route readiness"
        );
        let route = route?;
        self.report.h2_routes += 1;
        let head = queued_group_head(&demand, &route.eligibility_group)
            .expect("routed group had a queued head");
        assert_eq!(
            route.assignment.requester, head.requester,
            "HTTP/2 route requester is not the group's queued head"
        );
        assert!(
            head.requirement.accepts_h2(),
            "HTTP/2 route served a head that does not accept HTTP/2"
        );
        assert_ne!(
            route.supplier, head.requester,
            "HTTP/2 route selected the requester as its own supplier"
        );
        let (_, record) = h2
            .suppliers
            .iter()
            .find(|(supplier, _)| *supplier == route.supplier)
            .expect("HTTP/2 route supplier is indexed");
        assert_eq!(
            record.eligibility_group, route.eligibility_group,
            "HTTP/2 route crossed an eligibility group"
        );
        assert_eq!(
            record.status,
            H2SupplyStatus::Accepting {
                generation: route.generation,
                idle: matches!(record.status, H2SupplyStatus::Accepting { idle: true, .. }),
            },
            "HTTP/2 route does not name the supplier's accepting generation"
        );
        Some(route)
    }

    /// Selects an HTTP/2 reclaim and checks it against the records.
    ///
    /// Production also gates reclaim on the transport guaranteeing HTTP/1
    /// for an HTTP/1-required attempt; the harness always permits it.
    fn checked_h2_reclaim(&mut self) -> Option<PreparedH2Reclaim> {
        let demand = self.state.demand.audit();
        let h2 = self.state.h2_supply.audit();
        let expected = queued_head(&demand)
            .filter(|head| !head.requirement.accepts_h2() && has_idle_h2_generation(&h2));
        let prepared = self.state.h2_supply.prepare_reclaim(&self.state.demand);
        assert_eq!(
            prepared.as_ref().map(|prepared| prepared.requester),
            expected.map(|head| head.requester),
            "HTTP/2 reclaim does not follow the queued origin head and idle supply"
        );
        let prepared = prepared?;
        let (_, record) = h2
            .suppliers
            .iter()
            .find(|(supplier, _)| *supplier == prepared.supplier)
            .expect("HTTP/2 reclaim supplier is indexed");
        assert_eq!(
            record.status,
            H2SupplyStatus::Accepting {
                generation: prepared.generation,
                idle: true
            },
            "HTTP/2 reclaim does not name an idle accepting generation"
        );
        Some(prepared)
    }

    /// Resolves a match during quiesce and settles any borrow it produces.
    fn resolve_match_for_quiesce(&mut self, match_id: H1MatchId, supplier: PartitionId) {
        self.resolve_match(match_id, supplier);
        let Some(slot) = self.assignments.iter().position(|held| {
            matches!(
                held,
                Some(HeldAssignment {
                    source: AssignmentSource::BorrowedH1 { match_id: held_id, .. },
                    ..
                }) if *held_id == match_id
            )
        }) else {
            return;
        };
        let held = self.assignments[slot].take().expect("slot was occupied");
        let AssignmentSource::BorrowedH1 { supplier, .. } = held.source else {
            unreachable!("slot held a borrowed assignment");
        };
        self.state.settle_assignment(
            &held.assignment,
            DemandAssignmentOutcome::Accepted { successor: None },
        );
        let live = self.h1_live(supplier, true);
        self.state.h1_supply.settle_match_for_test(match_id, live);
    }

    /// Checks that no work remains once admission reports none.
    ///
    /// Every predicate is evaluated over the raw demand and supply records in
    /// the audit snapshots. None of them calls a production selector, so a
    /// selector that misses eligible supply fails here instead of agreeing
    /// with itself.
    ///
    /// These predicates state the current scheduler's contract. Permits and
    /// HTTP/1 supply are selected for the origin head only; HTTP/2 routes are
    /// selected per eligibility group. A scheduler that offers HTTP/1 supply
    /// per group strengthens the HTTP/1 predicate to match the HTTP/2 one.
    fn assert_quiescent(&self) {
        let demand = self.state.demand.audit();
        let h1 = self.state.h1_supply.audit();
        let h2 = self.state.h2_supply.audit();
        if self.state.capacity.available > 0 {
            assert!(
                queued_head(&demand).is_none(),
                "a permit is available while the origin head is queued"
            );
        }
        if let Some(head) = queued_head(&demand) {
            let retained = h1
                .by_requester
                .iter()
                .any(|(requester, _)| *requester == head.requester);
            if !retained {
                if head.requirement.accepts_h1() {
                    assert!(
                        !has_selectable_h1_peer(&h1, Some(&head.group), head.requester),
                        "origin head {:?} could borrow an idle peer sender",
                        head.requester
                    );
                    assert!(
                        !has_selectable_h1_peer(&h1, None, head.requester),
                        "origin head {:?} could reclaim a peer HTTP/1 connection",
                        head.requester
                    );
                } else {
                    assert!(
                        !h1.suppliers
                            .iter()
                            .any(|(_, supplier)| h1_selectable(supplier)),
                        "HTTP/2-required head {:?} could reclaim an HTTP/1 connection",
                        head.requester
                    );
                }
            }
            if !head.requirement.accepts_h2() {
                assert!(
                    !has_idle_h2_generation(&h2),
                    "HTTP/1-required head {:?} could reclaim an idle HTTP/2 generation",
                    head.requester
                );
            }
        }
        for group in self.profile.groups() {
            let Some(head) = queued_group_head(&demand, &group) else {
                continue;
            };
            if head.requirement.accepts_h2() {
                assert!(
                    !has_accepting_h2_peer(&h2, &group, head.requester),
                    "group head {:?} could route to a peer HTTP/2 generation",
                    head.requester
                );
            }
        }
    }

    // Cross-structure audit.

    /// Checks relationships between admission state and held handles.
    ///
    /// Each sub-state already checks its own consistency after every
    /// mutation. This audit adds the facts that span them.
    fn audit(&self) {
        let limit = self.state.capacity.limit;
        let available = self.state.capacity.available;
        let held = self.permits.iter().flatten().count();
        let crossing = self
            .assignments
            .iter()
            .flatten()
            .filter(|held| matches!(held.source, AssignmentSource::Capacity(_)))
            .count();
        assert_eq!(
            available + held + crossing,
            limit,
            "permits were created or lost: available {available}, held {held}, crossing {crossing}"
        );

        let demand = self.state.demand.audit();
        let held_assignments: Vec<_> = self.assignments.iter().flatten().collect();
        assert_eq!(
            self.state.demand.pending_assignment_count(),
            held_assignments.len(),
            "pending assignments do not match held assignments"
        );
        for held in &held_assignments {
            let partition = demand
                .partition(&held.assignment.requester)
                .expect("assigned requester has a demand record");
            assert_eq!(
                partition.assignment(),
                Some(&held.assignment),
                "held assignment is not the requester's pending assignment"
            );
        }

        let h1 = self.state.h1_supply.audit();
        let mut owned_matches: Vec<H1MatchId> = self.matches.iter().flatten().copied().collect();
        owned_matches.extend(
            held_assignments
                .iter()
                .filter_map(|held| match held.source {
                    AssignmentSource::BorrowedH1 { match_id, .. } => Some(match_id),
                    _ => None,
                }),
        );
        owned_matches.sort();
        let retained: Vec<H1MatchId> = h1.matches.iter().map(|(match_id, _)| *match_id).collect();
        assert_eq!(
            owned_matches, retained,
            "retained matches do not match harness-held matches"
        );
        for (match_id, retained) in &h1.matches {
            if retained.cancelled {
                continue;
            }
            let latest = self
                .state
                .demand
                .latest_for_test(&retained.requester)
                .expect("match requester has a demand record");
            assert!(
                latest.id == retained.demand && latest.is_active(),
                "match {match_id:?} is not cancelled but its demand is no longer current"
            );
        }

        let h2 = self.state.h2_supply.audit();
        assert_eq!(
            h2.reclaiming, self.h2_reclaim,
            "admission's reclaim reservation does not match the held one"
        );

        self.audit_selection_indexes(&demand, &h1, &h2);
    }

    /// Checks production's selection indexes against the raw records.
    ///
    /// Production maintains each index incrementally and checks it against
    /// its own selectors. This recomputes every index membership from record
    /// fields alone, so an index and a selector that agree with each other
    /// but not with the records fail here.
    fn audit_selection_indexes(
        &self,
        demand: &DemandAudit,
        h1: &H1SupplyAudit,
        h2: &H2SupplyAudit,
    ) {
        assert_eq!(
            queued_head(demand).map(|head| head.requester),
            self.state.demand.queued_head().map(|head| head.requester),
            "harness and production disagree on the queued origin head"
        );
        for group in self.profile.groups() {
            assert_eq!(
                queued_group_head(demand, &group).map(|head| head.requester),
                self.state
                    .demand
                    .queued_group_head(&group)
                    .map(|head| head.requester),
                "harness and production disagree on the queued head of {group:?}"
            );
        }

        for (supplier, record) in &h1.suppliers {
            assert_eq!(
                record.linked,
                h1_selectable(record),
                "HTTP/1 supplier {supplier:?} link state does not follow its record"
            );
        }

        let reclaiming = h2.reclaiming.as_ref().map(|prepared| prepared.supplier);
        for (supplier, record) in &h2.suppliers {
            let accepting = matches!(record.status, H2SupplyStatus::Accepting { .. });
            assert_eq!(
                record.group_linked, accepting,
                "HTTP/2 supplier {supplier:?} group link does not follow its status"
            );
            let idle = matches!(record.status, H2SupplyStatus::Accepting { idle: true, .. });
            assert_eq!(
                record.reclaim_linked,
                idle && reclaiming != Some(*supplier),
                "HTTP/2 supplier {supplier:?} reclaim link does not follow its status"
            );
        }

        let expected_ready: Vec<EligibilityGroup> = self
            .profile
            .groups()
            .into_iter()
            .filter(|group| {
                queued_group_head(demand, group).is_some_and(|head| {
                    head.requirement.accepts_h2()
                        && has_accepting_h2_peer(h2, group, head.requester)
                })
            })
            .collect();
        assert_eq!(
            expected_ready, h2.route_ready_groups,
            "HTTP/2 route-ready groups do not follow demand and supply records"
        );
    }
}

// Readiness recomputed from raw records.
//
// These helpers read audit snapshots only. They must not call a production
// selector; the point of each is to state the selection rule a second time,
// in terms of record fields, so that the two statements check each other.

/// Queued demand derived from audit records.
struct AuditHead {
    /// Cell whose demand is queued.
    requester: PartitionId,
    /// Protocol the queued demand accepts.
    requirement: ProtocolRequirement,
    /// Eligibility group named by the queued demand.
    group: EligibilityGroup,
}

/// Returns `requester`'s demand if its record says it is queued.
fn audit_head(demand: &DemandAudit, requester: PartitionId) -> Option<AuditHead> {
    let partition = demand.partition(&requester)?;
    if !matches!(partition.residence, DemandResidence::Queued { .. }) {
        return None;
    }
    Some(AuditHead {
        requester,
        requirement: partition
            .requirement
            .expect("queued demand has an active requirement"),
        group: partition
            .active_group
            .clone()
            .expect("queued demand has an active eligibility group"),
    })
}

/// Returns the origin-order head if it is queued.
fn queued_head(demand: &DemandAudit) -> Option<AuditHead> {
    audit_head(demand, *demand.origin_order.first()?)
}

/// Returns the group-order head of `group` if it is queued.
fn queued_group_head(demand: &DemandAudit, group: &EligibilityGroup) -> Option<AuditHead> {
    let (_, order) = demand
        .group_orders
        .iter()
        .find(|(candidate, _)| candidate == group)?;
    audit_head(demand, *order.first()?)
}

/// Whether one HTTP/1 record may be selected for borrow or reclaim.
fn h1_selectable(record: &H1SupplierAudit) -> bool {
    record.status.has_returnable_connection
        && !record.status.peer_use_blocked
        && record.reserved_by.is_none()
}

/// Whether a selectable HTTP/1 supplier other than `requester` exists.
///
/// `group` restricts the search to one eligibility group, as borrow does.
/// `None` searches origin-wide, as reclaim does.
///
/// Production bounds its traversal at `MAX_H1_SUPPLIER_CHECKS` entries past
/// the order head. Every profile has at most four partitions, so the bound
/// never truncates and an unbounded scan states the same rule.
fn has_selectable_h1_peer(
    h1: &H1SupplyAudit,
    group: Option<&EligibilityGroup>,
    requester: PartitionId,
) -> bool {
    h1.suppliers.iter().any(|(supplier, record)| {
        *supplier != requester
            && group.is_none_or(|group| record.eligibility_group == *group)
            && h1_selectable(record)
    })
}

/// Whether an accepting HTTP/2 generation other than `requester`'s exists in `group`.
fn has_accepting_h2_peer(
    h2: &H2SupplyAudit,
    group: &EligibilityGroup,
    requester: PartitionId,
) -> bool {
    h2.suppliers.iter().any(|(supplier, record)| {
        *supplier != requester
            && record.eligibility_group == *group
            && matches!(record.status, H2SupplyStatus::Accepting { .. })
    })
}

/// Whether reclaim could select an idle HTTP/2 generation right now.
fn has_idle_h2_generation(h2: &H2SupplyAudit) -> bool {
    h2.reclaiming.is_none()
        && h2.suppliers.iter().any(|(_, record)| {
            matches!(record.status, H2SupplyStatus::Accepting { idle: true, .. })
        })
}
