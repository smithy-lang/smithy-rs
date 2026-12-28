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
//! The demand model tracks the cell's versioned publications and a single FIFO.
//! A pending assignment retains its position. A group sees only its own members.
//! H1 decisions use the expected match and the selectable suppliers' records.
//! For H2 the model distinguishes the cell's observed generation from the newest
//! revision that has crossed to admission. Each operation and the final drain
//! compare these expectations with the state's selections, records and indexes.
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

use super::super::demand::{DemandState, PreparedCapacityDelivery, QueuedDemand};
use super::super::h1::{
    resolve_candidate, H1Match, H1MatchId, H1MatchKind, H1MatchState, H1Resolution,
    H1SupplyOutcome, H1SupplyStatus, PreparedH1Match,
};
use super::super::h2::{H2SupplyStatus, PreparedH2Reclaim, PreparedH2Route};
use super::super::{
    AdmissionState, CapacityPermit, DemandAssignment, DemandAssignmentOutcome, DemandId,
    DemandSnapshot, SnapshotVersion, SupplyRevision,
};
use super::model::{Cell, DemandModel, ExpectedMatch};
use super::operations::{
    Operation, Outcome, ProbeReply, Profile, Requirement, ReservationReply, Successor,
};
use crate::client::pool::cell::h2::H2GenerationId;
use crate::client::pool::partition::{EligibilityGroup, PartitionId};
use std::collections::{BTreeMap, BTreeSet};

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

/// Counts of what one sequence exercised, for coverage reporting.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct SequenceReport {
    /// Operations applied, including those skipped for want of a slot.
    pub(super) operations: usize,
    /// Capacity deliveries prepared, by operation or at quiesce.
    pub(super) capacity_deliveries: usize,
    /// HTTP/1 matches that resolved into a borrowed-sender assignment.
    pub(super) h1_borrows: usize,
    /// HTTP/1 matches that resolved into a capacity reclaim.
    pub(super) h1_reclaims: usize,
    /// HTTP/2 routes prepared, by operation or at quiesce.
    pub(super) h2_routes: usize,
    /// HTTP/2 reclaims settled, whether or not the connection closed.
    pub(super) h2_reclaims: usize,
    /// Iterations of the quiesce loop, including the terminating one.
    pub(super) quiesce_steps: usize,
}

/// Production admission state plus every handle a cell would be holding.
struct Harness {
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
    /// Status observed at the cell and updates delivered to admission.
    cells: BTreeMap<PartitionId, Cell>,
    demand: DemandModel,
    expected_matches: BTreeMap<H1MatchId, ExpectedMatch>,
    reclaim_reply: Option<SupplyRevision<H2SupplyStatus>>,
    /// Coverage counts accumulated so far.
    report: SequenceReport,
}

/// Runs one sequence and returns what it exercised.
pub(super) fn run_sequence(profile: Profile, operations: &[Operation]) -> SequenceReport {
    Harness::after(profile, operations).drain()
}

/// Measures only explicit operations, then performs the usual teardown.
pub(super) fn run_before_quiesce(profile: Profile, operations: &[Operation]) -> SequenceReport {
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
    fn new(profile: Profile) -> Self {
        assert!(
            profile.limit().get() <= PERMIT_SLOTS,
            "permit slots must hold every permit the profile can issue"
        );
        assert!(usize::from(profile.partitions()) <= ASSIGNMENT_SLOTS);
        Self {
            profile,
            state: AdmissionState::new(profile.limit()),
            permits: Default::default(),
            assignments: Default::default(),
            matches: Default::default(),
            h2_reclaim: None,
            cells: profile
                .all_partitions()
                .into_iter()
                .map(|id| (id, Cell::default()))
                .collect(),
            demand: Default::default(),
            expected_matches: Default::default(),
            reclaim_reply: None,
            report: SequenceReport::default(),
        }
    }

    /// Applies one operation and audits the result.
    fn apply(&mut self, operation: &Operation) {
        self.report.operations += 1;
        match operation.clone() {
            Operation::PublishDemand {
                partition,
                requirement,
            } => self.publish_demand(partition, requirement),
            Operation::BumpDemandVersion { partition } => self.bump_demand_version(partition),
            Operation::CancelDemand { partition } => self.cancel_demand(partition),
            Operation::ReplayDemand {
                partition,
                previous,
            } => {
                let partition = self.partition(partition);
                let history = if previous {
                    &self.demand.previous
                } else {
                    &self.demand.latest
                };
                if let Some(snapshot) = history.get(&partition).cloned() {
                    self.apply_snapshot(partition, snapshot);
                }
            }
            Operation::ObserveH2Reclaim { closed } => self.observe_h2_reclaim(closed),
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
    fn finish(mut self) -> SequenceReport {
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
                self.settle_assignment(slot as u8, Outcome::Refused, Successor::None, false);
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

    fn cell(&mut self, partition: PartitionId) -> &mut Cell {
        self.cells
            .get_mut(&partition)
            .expect("partition belongs to profile")
    }

    /// Allocates the next demand identity for one partition.
    fn next_demand_id(&mut self, partition: PartitionId) -> DemandId {
        let counters = self.cell(partition);
        counters.next_demand += 1;
        DemandId::from_u64(counters.next_demand)
    }

    /// Builds the supplier-live outcome a cell reports after a match settles.
    ///
    /// The status never blocks peer use; `PublishH1Supply` is the only way
    /// to set that flag.
    fn h1_live(&mut self, supplier: PartitionId, returnable: bool) -> H1SupplyOutcome {
        let counters = self.cell(supplier);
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

    fn reconcile_match(&mut self, requester: PartitionId) {
        for retained in self
            .expected_matches
            .values_mut()
            .filter(|m| m.requester == requester)
        {
            retained.cancelled |= !self.demand.queued(requester, retained.demand);
        }
    }

    fn apply_snapshot(&mut self, partition: PartitionId, snapshot: DemandSnapshot) {
        self.demand.publish(partition, &snapshot);
        self.reconcile_match(partition);
        self.state.apply_demand_snapshot(partition, snapshot);
    }

    fn publish_demand(&mut self, partition: u8, requirement: Requirement) {
        let partition = self.partition(partition);
        let id = self.next_demand_id(partition);
        let snapshot = DemandSnapshot::active(
            id,
            SnapshotVersion::INITIAL,
            requirement.into(),
            self.profile.group_of(partition),
        );
        self.apply_snapshot(partition, snapshot);
    }

    fn bump_demand_version(&mut self, partition: u8) {
        let partition = self.partition(partition);
        let Some(latest) = self.demand.latest.get(&partition).cloned() else {
            return;
        };
        let DemandState::Active {
            requirement,
            eligibility_group,
        } = latest.state
        else {
            return;
        };
        self.apply_snapshot(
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
        let Some(latest) = self.demand.latest.get(&partition).cloned() else {
            return;
        };
        if !latest.is_active() {
            return;
        }
        self.apply_snapshot(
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

    fn acknowledge(&mut self, assignment: &DemandAssignment, outcome: DemandAssignmentOutcome) {
        self.demand.settle(assignment, &outcome);
        self.reconcile_match(assignment.requester);
        self.state.settle_assignment(assignment, outcome);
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
        successor: Successor,
        stale_route: bool,
    ) {
        let Some(held) = self.assignments[slot as usize % ASSIGNMENT_SLOTS].take() else {
            return;
        };
        let requester = held.assignment.requester;
        let successor = match successor {
            Successor::None => None,
            Successor::Previous => self.demand.previous.get(&requester).cloned(),
            Successor::Fresh(requirement) => Some(DemandSnapshot::active(
                self.next_demand_id(requester),
                SnapshotVersion::INITIAL,
                requirement.into(),
                self.profile.group_of(requester),
            )),
        };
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
                self.acknowledge(&held.assignment, outcome);
            }
            AssignmentSource::BorrowedH1 { match_id, supplier } => {
                // `settle_borrow_delivery`: the assignment settles, then the
                // supplier cell reports its status and the match is removed.
                self.acknowledge(&held.assignment, outcome);
                let live = self.h1_live(supplier, true);
                self.complete_match(match_id, live);
            }
            AssignmentSource::H2Route(prepared) => {
                if stale_route {
                    let cell = self.cell(prepared.supplier);
                    for report in [&mut cell.published, &mut cell.observed]
                        .into_iter()
                        .flatten()
                    {
                        if matches!(report.status, H2SupplyStatus::Accepting { generation, .. } if generation == prepared.generation)
                        {
                            report.status = H2SupplyStatus::Unavailable;
                        }
                    }
                    let AdmissionState {
                        h2_supply, demand, ..
                    } = &mut self.state;
                    h2_supply.remove_exact_generation(
                        &prepared.supplier,
                        prepared.generation,
                        demand,
                    );
                }
                self.acknowledge(&held.assignment, outcome);
            }
        }
    }

    // HTTP/1 supply and matches.

    fn publish_h1_supply(&mut self, partition: u8, returnable: bool, blocked: bool) {
        let partition = self.partition(partition);
        let group = self.profile.group_of(partition);
        let counters = self.cell(partition);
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
            .apply_revision(partition, group, revision);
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
    fn held_match(&self, slot: u8) -> Option<(usize, H1MatchId, H1Match)> {
        let slot = slot as usize % MATCH_SLOTS;
        let match_id = self.matches[slot]?;
        let audit = self
            .state
            .h1_supply
            .retained_matches()
            .get(&match_id)?
            .clone();
        Some((slot, match_id, audit))
    }

    fn h1_probe_reply(&mut self, slot: u8, reply: ProbeReply) {
        let Some((slot, match_id, audit)) = self.held_match(slot) else {
            return;
        };
        if !matches!(audit.state, H1MatchState::ProbingIdle { .. }) {
            return;
        }
        match reply {
            ProbeReply::IdleFound => {
                self.state
                    .h1_supply
                    .settle_idle_probe_candidate(match_id)
                    .expect("probe held a candidate");
                self.resolve_match(match_id, audit.supplier);
                self.matches[slot] = None;
            }
            ProbeReply::Busy | ProbeReply::Expired => {
                let outcome = if reply == ProbeReply::Busy {
                    self.h1_live(audit.supplier, true)
                } else {
                    H1SupplyOutcome::supplier_expired(audit.supplier)
                };
                let expected = &self.expected_matches[&match_id];
                let eligible: Vec<_> = self
                    .state
                    .h1_supply
                    .selectable_suppliers()
                    .filter(|(id, group)| {
                        *id != expected.requester
                            && **group == self.profile.group_of(expected.requester)
                            && !expected.probed.contains(id)
                    })
                    .map(|(id, _)| id)
                    .collect();
                let live =
                    !expected.cancelled && self.demand.queued(expected.requester, expected.demand);
                let followup = self.state.h1_supply.prepare_next_idle_probe(
                    match_id,
                    &self.state.demand,
                    outcome,
                );
                assert_eq!(
                    live && !eligible.is_empty(),
                    followup.is_some(),
                    "probe continuation for {match_id:?}"
                );
                if let Some(next) = followup {
                    assert_eq!(match_id, next.match_id());
                    assert!(
                        eligible.contains(&next.supplier()),
                        "follow-up revisited or chose an ineligible supplier"
                    );
                    assert_eq!(
                        eligible.len() > 1,
                        matches!(next, PreparedH1Match::ProbeIdle(_))
                    );
                    let expected = self.expected_matches.get_mut(&match_id).unwrap();
                    expected.supplier = next.supplier();
                    expected.probed.push(next.supplier());
                } else {
                    self.expected_matches.remove(&match_id);
                    self.matches[slot] = None;
                }
            }
        }
    }

    fn h1_reservation_reply(&mut self, slot: u8, reply: ReservationReply) {
        let Some((slot, match_id, audit)) = self.held_match(slot) else {
            return;
        };
        if audit.state != H1MatchState::Reserving {
            return;
        }
        match reply {
            ReservationReply::Candidate => {
                self.state
                    .h1_supply
                    .settle_reservation(match_id, true)
                    .expect("reservation held a candidate");
                self.resolve_match(match_id, audit.supplier);
                self.matches[slot] = None;
            }
            ReservationReply::Installed => {
                self.state
                    .h1_supply
                    .settle_reservation(match_id, false)
                    .expect("reservation installed");
            }
            ReservationReply::Rejected => {
                let live = self.h1_live(audit.supplier, true);
                self.complete_match(match_id, live);
                self.matches[slot] = None;
            }
            ReservationReply::Expired => {
                self.complete_match(match_id, H1SupplyOutcome::supplier_expired(audit.supplier));
                self.matches[slot] = None;
            }
        }
    }

    fn h1_sender_returned(&mut self, slot: u8, accepted: bool) {
        let Some((slot, match_id, audit)) = self.held_match(slot) else {
            return;
        };
        if !matches!(
            audit.state,
            H1MatchState::WaitingForSender | H1MatchState::Cancelling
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
        let match_id = prepared.match_id;
        let live = self.h1_live(prepared.supplier, true);
        self.complete_match(match_id, live);
        self.clear_match_slot(match_id);
    }

    fn complete_match(&mut self, id: H1MatchId, outcome: H1SupplyOutcome) {
        self.expected_matches
            .remove(&id)
            .expect("match held by model");
        self.state
            .h1_supply
            .settle_match(id, outcome)
            .expect("match held by admission");
    }

    /// Mirrors `h1::reject_candidate`: the sender goes back to its cell.
    fn reject_candidate(&mut self, match_id: H1MatchId, supplier: PartitionId) {
        let live = self.h1_live(supplier, true);
        self.complete_match(match_id, live);
    }

    /// Holds or settles the resource named by the production admission decision.
    fn resolve_match(&mut self, match_id: H1MatchId, supplier: PartitionId) {
        let expected = &self.expected_matches[&match_id];
        let decision = expected.decision(&self.demand);
        let resolution = resolve_candidate(&mut self.state, match_id);
        let actual = match &resolution {
            H1Resolution::Reject => None,
            H1Resolution::Borrow {
                assignment,
                supplier,
            } => {
                assert_eq!(
                    (*supplier, assignment.requester, assignment.demand),
                    (expected.supplier, expected.requester, expected.demand)
                );
                Some(H1MatchKind::BorrowSender)
            }
            H1Resolution::Reclaim { requester } => {
                assert_eq!(*requester, expected.requester);
                Some(H1MatchKind::ReclaimCapacity)
            }
        };
        assert_eq!(decision, actual, "candidate decision for {match_id:?}");
        match resolution {
            H1Resolution::Reject => self.reject_candidate(match_id, supplier),
            H1Resolution::Borrow {
                assignment,
                supplier,
            } => {
                let slot = Self::free_slot(&self.assignments)
                    .expect("one slot per partition can hold every outstanding assignment");
                self.demand.assign(&assignment);
                self.reconcile_match(assignment.requester);
                self.report.h1_borrows += 1;
                self.assignments[slot] = Some(HeldAssignment {
                    assignment,
                    source: AssignmentSource::BorrowedH1 { match_id, supplier },
                });
            }
            H1Resolution::Reclaim { .. } => {
                // `H1CapacityReclaim`: the connection closes, its lease returns
                // the permit, then the match settles with the supplier's
                // post-close status.
                let closed = self.return_one_held_permit();
                self.report.h1_reclaims += 1;
                let outcome = self.h1_live(supplier, !closed);
                self.complete_match(match_id, outcome);
            }
        }
    }

    // HTTP/2 supply, routes, and reclaim.

    fn publish_h2_supply(&mut self, partition: u8, fresh_generation: bool, idle: bool) {
        let partition = self.partition(partition);
        let group = self.profile.group_of(partition);
        let cell = self.cell(partition);
        let generation = match cell.observed.map(|r| r.status) {
            Some(H2SupplyStatus::Accepting { generation, .. }) if !fresh_generation => generation,
            _ => {
                cell.next_generation += 1;
                H2GenerationId::for_test(cell.next_generation)
            }
        };
        let revision = cell.observe(H2SupplyStatus::Accepting { generation, idle });
        cell.publish(revision);
        self.state
            .h2_supply
            .apply_revision(partition, group, revision, &self.state.demand);
    }

    fn publish_h2_unavailable(&mut self, partition: u8) {
        let partition = self.partition(partition);
        let group = self.profile.group_of(partition);
        let cell = self.cell(partition);
        let revision = cell.observe(H2SupplyStatus::Unavailable);
        cell.publish(revision);
        self.state
            .h2_supply
            .apply_revision(partition, group, revision, &self.state.demand);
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

    fn observe_h2_reclaim(&mut self, closed: bool) {
        let Some(prepared) = self.h2_reclaim.as_ref() else {
            return;
        };
        if self.reclaim_reply.is_some() {
            return;
        }
        let supplier = prepared.supplier;
        let exact_idle = H2SupplyStatus::Accepting {
            generation: prepared.generation,
            idle: true,
        };
        let observed = self.cells[&supplier]
            .observed
            .expect("selected supplier reported a generation");
        let status = if observed.status == exact_idle {
            if closed {
                self.return_one_held_permit();
                H2SupplyStatus::Unavailable
            } else {
                H2SupplyStatus::Accepting {
                    generation: prepared.generation,
                    idle: false,
                }
            }
        } else {
            observed.status
        };
        self.reclaim_reply = Some(self.cell(supplier).observe(status));
    }

    fn settle_h2_reclaim(&mut self, closed: bool) {
        self.observe_h2_reclaim(closed);
        let Some(prepared) = self.h2_reclaim.take() else {
            return;
        };
        let report = self.reclaim_reply.take().expect("cell observed reclaim");
        self.cell(prepared.supplier).publish(report);
        self.state
            .h2_supply
            .settle_reclaim(&prepared, Some(report), &self.state.demand);
        self.report.h2_reclaims += 1;
    }

    // Liveness.

    /// Drains admission in production action order, then checks for stalls.
    ///
    /// Each prepared crossing is settled the way its detached action most
    /// commonly would: permits and routes are accepted, HTTP/1 matches find an
    /// idle sender, and reclaims close their connection. Every step removes a
    /// demand, a match, a generation, or a permit from play, so the loop
    /// terminates.
    fn quiesce(&mut self) {
        let mut steps = 0;
        loop {
            steps += 1;
            self.report.quiesce_steps += 1;
            assert!(
                steps <= QUIESCE_STEP_LIMIT,
                "quiesce did not converge after {QUIESCE_STEP_LIMIT} steps"
            );
            if let Some(prepared) = self.state.h1_supply.prepare_cancellation() {
                let match_id = prepared.match_id;
                let live = self.h1_live(prepared.supplier, true);
                self.complete_match(match_id, live);
                self.clear_match_slot(match_id);
                continue;
            }
            if let Some(prepared) = self.checked_capacity_delivery() {
                let slot =
                    Self::free_slot(&self.permits).expect("permit slots hold every issued permit");
                self.permits[slot] = Some(prepared.permit);
                self.acknowledge(
                    &prepared.assignment,
                    DemandAssignmentOutcome::Accepted { successor: None },
                );
                continue;
            }
            if let Some(route) = self.checked_h2_route() {
                self.acknowledge(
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
                        .settle_idle_probe_candidate(match_id)
                        .is_some(),
                    PreparedH1Match::Reserve(_) => self
                        .state
                        .h1_supply
                        .settle_reservation(match_id, true)
                        .is_some(),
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

    fn origin_head(&self) -> Option<QueuedDemand> {
        self.demand.head(|_| true)
    }

    fn group_head(&self, group: &EligibilityGroup) -> Option<QueuedDemand> {
        self.demand
            .head(|partition| self.profile.group_of(partition) == *group)
    }

    fn checked_capacity_delivery(&mut self) -> Option<PreparedCapacityDelivery> {
        let expected = self
            .origin_head()
            .filter(|_| self.state.capacity.available > 0);
        let prepared = self.state.prepare_capacity_delivery();
        assert_eq!(
            expected.map(|h| (h.requester, h.demand)),
            prepared
                .as_ref()
                .map(|p| (p.assignment.requester, p.assignment.demand)),
            "capacity delivery did not go to the queued origin head"
        );
        if let Some(prepared) = &prepared {
            self.demand.assign(&prepared.assignment);
            self.reconcile_match(prepared.assignment.requester);
            self.report.capacity_deliveries += 1;
        }
        prepared
    }

    /// Eligible suppliers before preparation reserves one of them. Reuse is
    /// group-scoped. Reclaim is origin-wide and may serve incompatible demand.
    fn h1_candidates(&self) -> Option<(QueuedDemand, H1MatchKind, Vec<PartitionId>)> {
        let head = self.origin_head()?;
        if self
            .expected_matches
            .values()
            .any(|m| m.requester == head.requester)
        {
            return None;
        }
        let mut borrow = Vec::new();
        let mut reclaim = Vec::new();
        for (id, group) in self.state.h1_supply.selectable_suppliers() {
            if head.requirement.accepts_h1() {
                if id == head.requester {
                    continue;
                }
                if *group == head.eligibility_group {
                    borrow.push(id);
                }
            }
            reclaim.push(id);
        }
        if !borrow.is_empty() {
            Some((head, H1MatchKind::BorrowSender, borrow))
        } else if !reclaim.is_empty() {
            Some((head, H1MatchKind::ReclaimCapacity, reclaim))
        } else {
            None
        }
    }

    fn checked_h1_match(&mut self) -> Option<PreparedH1Match> {
        let expected = self.h1_candidates();
        let prepared = self.state.h1_supply.prepare_match(&self.state.demand);
        assert_eq!(expected.is_some(), prepared.is_some(), "H1 match readiness");
        let (head, kind, eligible) = expected?;
        let prepared = prepared.unwrap();
        let supplier = prepared.supplier();
        assert!(
            eligible.contains(&supplier),
            "ineligible supplier for {kind:?}"
        );
        let probe = kind == H1MatchKind::BorrowSender && eligible.len() > 1;
        assert_eq!(probe, matches!(prepared, PreparedH1Match::ProbeIdle(_)));
        let old = self.expected_matches.insert(
            prepared.match_id(),
            ExpectedMatch {
                requester: head.requester,
                demand: head.demand,
                supplier,
                kind,
                cancelled: false,
                probed: if probe { vec![supplier] } else { vec![] },
            },
        );
        assert!(old.is_none(), "match id is already outstanding");
        Some(prepared)
    }

    fn ready_groups(&self) -> BTreeSet<EligibilityGroup> {
        self.profile
            .groups()
            .into_iter()
            .filter(|group| {
                self.group_head(group).is_some_and(|head| {
                    head.requirement.accepts_h2()
                        && self.cells.iter().any(|(id, cell)| {
                            *id != head.requester
                                && self.profile.group_of(*id) == *group
                                && matches!(
                                    cell.published.map(|r| r.status),
                                    Some(H2SupplyStatus::Accepting { .. })
                                )
                        })
                })
            })
            .collect()
    }

    fn checked_h2_route(&mut self) -> Option<PreparedH2Route> {
        let groups = self.ready_groups();
        let route = self.state.prepare_h2_route();
        assert_eq!(!groups.is_empty(), route.is_some(), "H2 route readiness");
        let route = route?;
        assert!(groups.contains(&route.eligibility_group));
        let head = self
            .group_head(&route.eligibility_group)
            .expect("ready group has queued demand");
        assert_eq!(
            (head.requester, head.demand),
            (route.assignment.requester, route.assignment.demand)
        );
        assert_ne!(head.requester, route.supplier);
        assert_eq!(
            self.profile.group_of(route.supplier),
            head.eligibility_group
        );
        assert!(
            matches!(self.cells[&route.supplier].published.map(|r| r.status),
            Some(H2SupplyStatus::Accepting {generation,..}) if generation == route.generation)
        );
        self.demand.assign(&route.assignment);
        self.report.h2_routes += 1;
        Some(route)
    }

    fn h2_reclaim_head(&self) -> Option<QueuedDemand> {
        self.origin_head().filter(|head| {
            !head.requirement.accepts_h2()
                && self.h2_reclaim.is_none()
                && self.cells.values().any(|cell| {
                    matches!(
                        cell.published.map(|r| r.status),
                        Some(H2SupplyStatus::Accepting { idle: true, .. })
                    )
                })
        })
    }

    fn checked_h2_reclaim(&mut self) -> Option<PreparedH2Reclaim> {
        let expected = self.h2_reclaim_head().map(|h| (h.requester, h.demand));
        let prepared = self.state.h2_supply.prepare_reclaim(&self.state.demand);
        assert_eq!(
            expected,
            prepared.as_ref().map(|p| (p.requester, p.demand)),
            "H2 reclaim head"
        );
        let prepared = prepared?;
        assert_eq!(
            self.cells[&prepared.supplier].published.map(|r| r.status),
            Some(H2SupplyStatus::Accepting {
                generation: prepared.generation,
                idle: true
            })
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
        self.settle_assignment(slot as u8, Outcome::Accepted, Successor::None, false);
    }

    /// Crossings already held by a cell may remain outstanding. Once the
    /// driver stops, the model must agree that no further action can start.
    fn assert_quiescent(&self) {
        assert!(self.state.capacity.available == 0 || self.origin_head().is_none());
        assert!(self.h1_candidates().is_none());
        assert!(self.ready_groups().is_empty());
        assert!(self.h2_reclaim_head().is_none());
        self.audit();
    }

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

        let held = self.assignments.iter().flatten();
        assert_eq!(
            self.state.demand.pending_assignment_count(),
            held.clone().count()
        );
        for held in held {
            assert_eq!(
                self.state
                    .demand
                    .pending_assignment(&held.assignment.requester),
                Some(&held.assignment)
            );
        }
        let head_id = |head: Option<QueuedDemand>| {
            head.map(|h| (h.requester, h.demand, h.requirement, h.eligibility_group))
        };
        assert_eq!(
            head_id(self.origin_head()),
            head_id(self.state.demand.queued_head()),
            "origin head"
        );
        for group in self.profile.groups() {
            assert_eq!(
                head_id(self.group_head(&group)),
                head_id(self.state.demand.queued_group_head(&group)),
                "head for {group:?}"
            );
        }
        for (&partition, cell) in &self.cells {
            assert_eq!(
                self.demand.latest.get(&partition),
                self.state.demand.latest_for_test(&partition),
                "demand for {partition:?}"
            );
            self.state.h2_supply.check_supplier(
                partition,
                &self.profile.group_of(partition),
                cell.published,
            );
        }
        assert_eq!(&self.ready_groups(), self.state.h2_supply.ready_groups());
        assert_eq!(self.h2_reclaim.as_ref(), self.state.h2_supply.reclaiming());

        let mut crossings: Vec<_> = self.matches.iter().flatten().copied().collect();
        crossings.extend(
            self.assignments
                .iter()
                .flatten()
                .filter_map(|held| match held.source {
                    AssignmentSource::BorrowedH1 { match_id, .. } => Some(match_id),
                    _ => None,
                }),
        );
        crossings.sort();
        assert!(
            crossings
                .iter()
                .copied()
                .eq(self.expected_matches.keys().copied()),
            "H1 crossing ownership"
        );
        let actual = self.state.h1_supply.retained_matches();
        assert_eq!(self.expected_matches.len(), actual.len());
        self.state.h1_supply.check_indexes();
        for (id, expected) in &self.expected_matches {
            let retained = &actual[id];
            assert_eq!(
                (
                    expected.requester,
                    expected.demand,
                    expected.kind,
                    expected.supplier,
                    expected.cancelled
                ),
                (
                    retained.requester,
                    retained.demand,
                    retained.kind,
                    retained.supplier,
                    retained.cancelled
                ),
                "retained match {id:?}"
            );
        }
    }
}
