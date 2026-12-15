/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Expectations about demand and supply, derived without calling the selectors.
use super::super::demand::{DemandAudit, DemandResidence, ProtocolRequirement};
use super::super::h1::{H1SupplierAudit, H1SupplyAudit};
use super::super::h2::{H2SupplyAudit, H2SupplyStatus};
use crate::client::pool::cell::h2::H2GenerationId;
use crate::client::pool::partition::{EligibilityGroup, PartitionId};

/// Per-partition monotonic identities the cell would allocate.
#[derive(Debug, Default)]
pub(super) struct PartitionCounters {
    /// Last demand identity published for this partition.
    pub(super) next_demand: u64,
    /// Last HTTP/1 supply revision reported for this partition.
    pub(super) next_h1_revision: u64,
    /// Last HTTP/2 supply revision reported for this partition.
    pub(super) next_h2_revision: u64,
    /// Last HTTP/2 generation identity issued for this partition.
    pub(super) next_generation: u64,
    /// Generation the partition currently reports as accepting, if any.
    pub(super) current_generation: Option<H2GenerationId>,
}

// Readiness recomputed from raw records.
//
// These helpers read audit snapshots only. They must not call a production
// selector; the point of each is to state the selection rule a second time,
// in terms of record fields, so that the two statements check each other.

/// Queued demand derived from audit records.
pub(super) struct AuditHead {
    /// Cell whose demand is queued.
    pub(super) requester: PartitionId,
    /// Protocol the queued demand accepts.
    pub(super) requirement: ProtocolRequirement,
    /// Eligibility group named by the queued demand.
    pub(super) group: EligibilityGroup,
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
pub(super) fn queued_head(demand: &DemandAudit) -> Option<AuditHead> {
    audit_head(demand, *demand.origin_order.first()?)
}

/// Returns the group-order head of `group` if it is queued.
pub(super) fn queued_group_head(
    demand: &DemandAudit,
    group: &EligibilityGroup,
) -> Option<AuditHead> {
    let (_, order) = demand
        .group_orders
        .iter()
        .find(|(candidate, _)| candidate == group)?;
    audit_head(demand, *order.first()?)
}

/// Whether one HTTP/1 record may be selected for borrow or reclaim.
pub(super) fn h1_selectable(record: &H1SupplierAudit) -> bool {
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
pub(super) fn has_selectable_h1_peer(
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
pub(super) fn has_accepting_h2_peer(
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
pub(super) fn has_idle_h2_generation(h2: &H2SupplyAudit) -> bool {
    h2.reclaiming.is_none()
        && h2.suppliers.iter().any(|(_, record)| {
            matches!(record.status, H2SupplyStatus::Accepting { idle: true, .. })
        })
}
