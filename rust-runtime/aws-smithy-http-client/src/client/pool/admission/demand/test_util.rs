/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Read-only access to an outstanding assignment for cross-structure checks.
use super::*;

impl DemandSchedule {
    pub(in crate::client::pool::admission) fn pending_assignment(
        &self,
        requester: &PartitionId,
    ) -> Option<&DemandAssignment> {
        match &self.records.get(requester)?.schedule_state {
            DemandScheduleState::PendingAssignment { assignment, .. } => Some(assignment),
            _ => None,
        }
    }
}
