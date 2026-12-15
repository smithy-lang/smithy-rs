/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Construct saturation and demand explicitly so every generated example
//! must reach the named transition before the driver drains outstanding work.

use super::super::test_util::model_harness::run_before_quiesce;
use super::super::test_util::operation_sequence::{
    Operation::{self, *},
    Profile, Requirement, ReservationReply,
};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]
    #[test]
    fn admission_paths(requester in 0u8..4, idle in any::<bool>()) {
        for profile in Profile::ALL {
            check_paths(profile, requester, idle);
        }
    }
}

fn check_paths(profile: Profile, requester: u8, idle: bool) {
    let requester = requester % profile.partitions();
    let peer = (requester ^ 1) % profile.partitions();
    let reuses = matches!(profile, Profile::TwoGroups | Profile::SharedGroup);
    let demand = |requirement| PublishDemand {
        partition: requester,
        requirement,
    };
    let run = |ops: &[Operation]| {
        let mut sequence = vec![TakePermit; profile.limit().get()];
        sequence.extend_from_slice(ops);
        run_before_quiesce(profile, &sequence)
    };

    let capacity = run_before_quiesce(
        profile,
        &[demand(Requirement::H1Compatible), PrepareCapacityDelivery],
    );
    assert_eq!(capacity.capacity_deliveries, 1);

    let h1 = PublishH1Supply {
        partition: peer,
        returnable: true,
        blocked: false,
    };
    let candidate = H1ReservationReply {
        slot: 0,
        reply: ReservationReply::Candidate,
    };
    let compatible = run(&[
        h1.clone(),
        demand(Requirement::H1Compatible),
        PrepareH1Match,
        candidate.clone(),
    ]);
    assert_eq!(compatible.h1_borrows, usize::from(reuses));
    let reclaim = run(&[
        h1,
        demand(Requirement::H2Required),
        PrepareH1Match,
        candidate,
    ]);
    assert_eq!(reclaim.h1_reclaims, 1);

    let route = run(&[
        PublishH2Supply {
            partition: peer,
            fresh_generation: true,
            idle,
        },
        demand(Requirement::H2Required),
        PrepareH2Route,
    ]);
    assert_eq!(route.h2_routes, usize::from(reuses));
    let reclaim = run(&[
        PublishH2Supply {
            partition: peer,
            fresh_generation: true,
            idle: true,
        },
        demand(Requirement::H1Required),
        PrepareH2Reclaim,
        SettleH2Reclaim { closed: true },
    ]);
    assert_eq!(reclaim.h2_reclaims, 1);
}
