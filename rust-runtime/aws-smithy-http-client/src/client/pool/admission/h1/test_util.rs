/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Observe supply records independently of the indexes that select them.
use super::*;

impl H1Supply {
    pub(in crate::client::pool::admission) fn retained_matches(
        &self,
    ) -> &HashMap<H1MatchId, H1Match> {
        &self.matches
    }

    pub(in crate::client::pool::admission) fn selectable_suppliers(
        &self,
    ) -> impl Iterator<Item = (PartitionId, &EligibilityGroup)> {
        self.index.records.iter().filter_map(|(&id, record)| {
            selectable(record).then_some((id, &record.eligibility_group))
        })
    }

    pub(in crate::client::pool::admission) fn check_indexes(&self) {
        for (id, record) in &self.index.records {
            assert_eq!(
                selectable(record),
                record.index_state.is_linked(),
                "H1 supply links for {id:?}"
            );
        }
        assert_eq!(self.by_requester.len(), self.matches.len());
        for (id, retained) in &self.matches {
            assert_eq!(Some(id), self.by_requester.get(&retained.requester));
            if retained.state == H1MatchState::Cancelling {
                assert!(
                    self.cancellations.contains(id),
                    "missing cancellation for {id:?}"
                );
            }
        }
    }
}

fn selectable(record: &H1SupplyRecord) -> bool {
    record.status.has_returnable_connection
        && !record.status.peer_use_blocked
        && record.reserved_by.is_none()
}

impl PreparedH1Match {
    /// Returns the match this crossing belongs to.
    pub(in crate::client::pool::admission) fn match_id(&self) -> H1MatchId {
        match self {
            Self::ProbeIdle(prepared) => prepared.match_id,
            Self::Reserve(prepared) => prepared.match_id,
        }
    }

    /// Returns the supplier cell this crossing goes to.
    pub(in crate::client::pool::admission) fn supplier(&self) -> PartitionId {
        match self {
            Self::ProbeIdle(prepared) => prepared.supplier,
            Self::Reserve(prepared) => prepared.supplier,
        }
    }
}
