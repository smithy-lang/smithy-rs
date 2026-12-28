/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Cell publications, FIFO positions and crossings expected from the operation history.
use super::super::demand::{
    DemandAssignment, DemandAssignmentOutcome, DemandId, DemandSnapshot, DemandState, QueuedDemand,
    SnapshotVersion,
};
use super::super::h1::H1MatchKind;
use super::super::h2::H2SupplyStatus;
use super::super::SupplyRevision;
use crate::client::pool::partition::PartitionId;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Cell {
    pub(super) next_demand: u64,
    pub(super) next_h1_revision: u64,
    pub(super) next_generation: u64,
    /// Most recent status observed under the cell lock.
    pub(super) observed: Option<SupplyRevision<H2SupplyStatus>>,
    /// Newest status that has actually crossed to admission.
    pub(super) published: Option<SupplyRevision<H2SupplyStatus>>,
}

impl Cell {
    pub(super) fn observe(&mut self, status: H2SupplyStatus) -> SupplyRevision<H2SupplyStatus> {
        let revision = SupplyRevision::new(self.observed.map_or(1, |r| r.revision + 1), status);
        self.observed = Some(revision);
        revision
    }

    pub(super) fn publish(&mut self, report: SupplyRevision<H2SupplyStatus>) {
        if self
            .published
            .is_none_or(|current| report.revision > current.revision)
        {
            self.published = Some(report);
        }
    }
}

#[derive(Default)]
pub(super) struct DemandModel {
    pub(super) latest: BTreeMap<PartitionId, DemandSnapshot>,
    pub(super) previous: BTreeMap<PartitionId, DemandSnapshot>,
    // Both production lists append together. Each profile assigns a stable group.
    order: Vec<PartitionId>,
    pending: BTreeMap<PartitionId, (DemandAssignment, SnapshotVersion)>,
}

fn newer(candidate: &DemandSnapshot, current: &DemandSnapshot) -> bool {
    (candidate.id, candidate.version) > (current.id, current.version)
}

impl DemandModel {
    pub(super) fn publish(&mut self, requester: PartitionId, snapshot: &DemandSnapshot) {
        let current = self.latest.get(&requester);
        if current.is_some_and(|old| !newer(snapshot, old)) {
            return;
        }
        let same_generation = current.is_some_and(|old| old.id == snapshot.id && old.is_active());
        if let Some(old) = self.latest.insert(requester, snapshot.clone()) {
            self.previous.insert(requester, old);
        }
        if !self.pending.contains_key(&requester) && !(same_generation && snapshot.is_active()) {
            self.requeue(requester);
        }
    }

    fn requeue(&mut self, requester: PartitionId) {
        self.order.retain(|id| *id != requester);
        if self.latest[&requester].is_active() {
            self.order.push(requester);
        }
    }

    pub(super) fn head(
        &self,
        accepts_partition: impl Fn(PartitionId) -> bool,
    ) -> Option<QueuedDemand> {
        let requester = *self.order.iter().find(|id| accepts_partition(**id))?;
        let latest = &self.latest[&requester];
        if self.pending.contains_key(&requester) {
            return None;
        }
        let DemandState::Active {
            requirement,
            eligibility_group,
        } = &latest.state
        else {
            panic!("inactive partition in model FIFO");
        };
        Some(QueuedDemand {
            requester,
            demand: latest.id,
            requirement: *requirement,
            eligibility_group: eligibility_group.clone(),
        })
    }

    pub(super) fn queued(&self, requester: PartitionId, demand: DemandId) -> bool {
        !self.pending.contains_key(&requester)
            && self
                .latest
                .get(&requester)
                .is_some_and(|s| s.id == demand && s.is_active())
    }

    pub(super) fn assign(&mut self, assignment: &DemandAssignment) {
        assert!(
            self.queued(assignment.requester, assignment.demand),
            "assignment did not name the queued generation"
        );
        let version = self.latest[&assignment.requester].version;
        self.pending
            .insert(assignment.requester, (assignment.clone(), version));
    }

    pub(super) fn settle(
        &mut self,
        assignment: &DemandAssignment,
        outcome: &DemandAssignmentOutcome,
    ) {
        let requester = assignment.requester;
        let (expected, version) = self
            .pending
            .remove(&requester)
            .expect("model has an assignment");
        assert_eq!(&expected, assignment);
        let current = &self.latest[&requester];
        match outcome {
            DemandAssignmentOutcome::RetrySamePosition => {
                if self.queued(requester, assignment.demand) {
                    return;
                }
            }
            DemandAssignmentOutcome::Accepted { successor }
            | DemandAssignmentOutcome::Refused { successor } => {
                let replacement = successor
                    .as_ref()
                    .filter(|s| s.id > assignment.demand && newer(s, current))
                    .cloned()
                    .unwrap_or_else(|| DemandSnapshot::inactive(assignment.demand, version.next()));
                if newer(&replacement, current) {
                    self.previous.insert(
                        requester,
                        self.latest.insert(requester, replacement).unwrap(),
                    );
                }
            }
        }
        self.requeue(requester);
    }
}

/// Identity fixed when a candidate is requested. A later retry of the same
/// demand cannot revive a reservation that has already been cancelled.
pub(super) struct ExpectedMatch {
    pub(super) requester: PartitionId,
    pub(super) demand: DemandId,
    pub(super) kind: H1MatchKind,
    pub(super) supplier: PartitionId,
    pub(super) probed: Vec<PartitionId>,
    pub(super) cancelled: bool,
}

impl ExpectedMatch {
    pub(super) fn decision(&self, demand: &DemandModel) -> Option<H1MatchKind> {
        if self.cancelled || !demand.queued(self.requester, self.demand) {
            return None;
        }
        if self.kind == H1MatchKind::BorrowSender
            && demand.head(|_| true)?.requester != self.requester
        {
            return None;
        }
        Some(self.kind)
    }
}
