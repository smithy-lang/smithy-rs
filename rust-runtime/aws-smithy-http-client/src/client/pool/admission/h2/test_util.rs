/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Compare each real supplier record and its index memberships with the cell's reports.
use super::*;

impl H2Supply {
    pub(in crate::client::pool::admission) fn check_supplier(
        &self,
        supplier: PartitionId,
        group: &EligibilityGroup,
        expected: Option<SupplyRevision<H2SupplyStatus>>,
    ) {
        let record = self.index.records.get(&supplier);
        assert_eq!(
            expected,
            record.map(|r| SupplyRevision::new(r.revision, r.status)),
            "H2 report for {supplier:?}"
        );
        if let Some(record) = record {
            assert_eq!(&record.eligibility_group, group);
            let accepting = matches!(record.status, H2SupplyStatus::Accepting { .. });
            let idle = matches!(record.status, H2SupplyStatus::Accepting { idle: true, .. });
            let reserved = self
                .reclaiming
                .as_ref()
                .is_some_and(|r| r.supplier == supplier);
            assert_eq!(accepting, record.group_index.links().is_some());
            assert_eq!(idle && !reserved, record.reclaim_links.is_some());
        }
    }

    pub(in crate::client::pool::admission) fn ready_groups(&self) -> &BTreeSet<EligibilityGroup> {
        &self.index.route_ready_groups
    }

    pub(in crate::client::pool::admission) fn reclaiming(&self) -> Option<&PreparedH2Reclaim> {
        self.reclaiming.as_ref()
    }
}
