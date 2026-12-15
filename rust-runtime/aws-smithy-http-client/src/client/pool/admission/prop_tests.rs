/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Generated operation sequences against production admission state.
//!
//! Each generated sequence is applied by the harness, which audits after
//! every operation and quiesces at the end; see [`driver`] for what
//! those checks cover. The deterministic tests below pin harness behavior
//! that the generated tests rely on.

mod coverage;
mod driver;
mod model;
mod operations;

use driver::{run_sequence, SequenceReport};
use operations::{sequence, Operation, Outcome, Profile, Requirement, Successor};
use proptest::prelude::*;

macro_rules! profile_property {
    ($name:ident, $profile:expr) => {
        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 256,
                ..ProptestConfig::default()
            })]
            #[test]
            fn $name(operations in sequence($profile)) {
                run_sequence($profile, &operations);
            }
        }
    };
}

profile_property!(
    single_partition_sequences_preserve_invariants,
    Profile::Single
);
profile_property!(
    shared_group_sequences_preserve_invariants,
    Profile::SharedGroup
);
profile_property!(two_group_sequences_preserve_invariants, Profile::TwoGroups);
profile_property!(
    partition_local_sequences_preserve_invariants,
    Profile::PartitionLocal
);

// Longer soak for local runs; not part of the default suite.
proptest! {
    #![proptest_config(ProptestConfig {
        cases: 10_000,
        ..ProptestConfig::default()
    })]
    #[test]
    #[ignore = "long soak; run explicitly"]
    fn soak_shared_group_sequences(operations in sequence(Profile::SharedGroup)) {
        run_sequence(Profile::SharedGroup, &operations);
    }
}

// Deterministic sequences that pin the harness's own behavior so a broken
// harness cannot pass the generated tests vacuously.

#[test]
fn empty_sequence_is_quiescent_in_every_profile() {
    for profile in Profile::ALL {
        let report = run_sequence(profile, &[]);
        assert_eq!(0, report.operations);
        assert_eq!(0, report.capacity_deliveries);
    }
}

#[test]
fn demand_with_available_capacity_is_delivered_at_quiesce() {
    let report = run_sequence(
        Profile::SharedGroup,
        &[
            Operation::PublishDemand {
                partition: 0,
                requirement: Requirement::H1Compatible,
            },
            Operation::PublishDemand {
                partition: 1,
                requirement: Requirement::H1Compatible,
            },
            Operation::PublishDemand {
                partition: 2,
                requirement: Requirement::H1Compatible,
            },
        ],
    );
    // Two permits serve two of the three demands; the third stays queued
    // with no permit or supply, which is a valid quiescent state.
    assert_eq!(2, report.capacity_deliveries);
}

#[test]
fn idle_peer_sender_is_borrowed_at_saturation() {
    let report = run_sequence(
        Profile::SharedGroup,
        &[
            Operation::TakePermit,
            Operation::TakePermit,
            Operation::PublishH1Supply {
                partition: 1,
                returnable: true,
                blocked: false,
            },
            Operation::PublishDemand {
                partition: 0,
                requirement: Requirement::H1Compatible,
            },
        ],
    );
    assert_eq!(0, report.capacity_deliveries);
    assert_eq!(1, report.h1_borrows);
}

#[test]
fn peer_h2_generation_is_routed_at_saturation() {
    let report = run_sequence(
        Profile::SharedGroup,
        &[
            Operation::TakePermit,
            Operation::TakePermit,
            Operation::PublishH2Supply {
                partition: 1,
                fresh_generation: true,
                idle: false,
            },
            Operation::PublishDemand {
                partition: 0,
                requirement: Requirement::H1Compatible,
            },
        ],
    );
    assert_eq!(0, report.capacity_deliveries);
    assert_eq!(1, report.h2_routes);
    assert_eq!(0, report.h1_borrows);
}

#[test]
fn incompatible_head_reclaims_idle_h2_at_saturation() {
    let report = run_sequence(
        Profile::SharedGroup,
        &[
            Operation::TakePermit,
            Operation::TakePermit,
            Operation::PublishH2Supply {
                partition: 1,
                fresh_generation: true,
                idle: true,
            },
            Operation::PublishDemand {
                partition: 0,
                requirement: Requirement::H1Required,
            },
        ],
    );
    // Reclaim closes the idle generation, its permit returns, and the
    // returned permit is delivered to the H1-required head.
    assert_eq!(1, report.h2_reclaims);
    assert_eq!(1, report.capacity_deliveries);
}

#[test]
fn partition_local_scope_never_borrows_or_routes() {
    let report = run_sequence(
        Profile::PartitionLocal,
        &[
            Operation::TakePermit,
            Operation::TakePermit,
            Operation::PublishH1Supply {
                partition: 1,
                returnable: true,
                blocked: false,
            },
            Operation::PublishH2Supply {
                partition: 2,
                fresh_generation: true,
                idle: false,
            },
            Operation::PublishDemand {
                partition: 0,
                requirement: Requirement::H1Compatible,
            },
        ],
    );
    assert_eq!(0, report.h1_borrows);
    assert_eq!(0, report.h2_routes);
    // The only way forward is reclaiming a peer's HTTP/1 connection.
    assert_eq!(1, report.h1_reclaims);
}

#[test]
fn report_counts_are_exact_for_a_mixed_sequence() {
    let report = run_sequence(
        Profile::TwoGroups,
        &[
            Operation::PublishDemand {
                partition: 0,
                requirement: Requirement::H1Compatible,
            },
            Operation::PrepareCapacityDelivery,
            Operation::SettleAssignment {
                slot: 0,
                outcome: Outcome::Accepted,
                successor: Successor::None,
                stale_route: false,
            },
        ],
    );
    assert_eq!(
        SequenceReport {
            operations: 3,
            capacity_deliveries: 1,
            quiesce_steps: 1,
            ..SequenceReport::default()
        },
        report
    );
}

#[test]
fn acknowledgement_installs_successor_and_ignores_replayed_demand() {
    use Operation::*;
    for outcome in [Outcome::Accepted, Outcome::Refused] {
        let report = driver::run_before_quiesce(
            Profile::SharedGroup,
            &[
                PublishDemand {
                    partition: 0,
                    requirement: Requirement::H1Required,
                },
                PrepareCapacityDelivery,
                SettleAssignment {
                    slot: 0,
                    outcome,
                    successor: Successor::Fresh(Requirement::H2Required),
                    stale_route: false,
                },
                ReplayDemand {
                    partition: 0,
                    previous: true,
                },
                PrepareCapacityDelivery,
            ],
        );
        assert_eq!(report.capacity_deliveries, 2);
    }
}

#[test]
fn cancelled_h1_reservation_cannot_serve_a_replacement_or_retried_demand() {
    use operations::ReservationReply;
    use Operation::*;
    for retry in [false, true] {
        let demand = PublishDemand {
            partition: 0,
            requirement: Requirement::H1Compatible,
        };
        let mut ops = vec![
            PublishH1Supply {
                partition: 1,
                returnable: true,
                blocked: false,
            },
            demand.clone(),
            PrepareH1Match,
            H1ReservationReply {
                slot: 0,
                reply: ReservationReply::Installed,
            },
        ];
        if retry {
            ops.extend([
                PrepareCapacityDelivery,
                SettleAssignment {
                    slot: 0,
                    outcome: Outcome::Retry,
                    successor: Successor::None,
                    stale_route: false,
                },
            ]);
        } else {
            ops.extend([CancelDemand { partition: 0 }, demand]);
        }
        ops.push(H1SenderReturned {
            slot: 0,
            accepted: true,
        });
        assert_eq!(
            0,
            driver::run_before_quiesce(Profile::SharedGroup, &ops).h1_borrows
        );
    }
}

#[test]
fn cancellation_releases_an_installed_h1_reservation() {
    use operations::ReservationReply;
    use Operation::*;
    let demand = PublishDemand {
        partition: 0,
        requirement: Requirement::H1Compatible,
    };
    for cancel_before_install in [false, true] {
        let install = H1ReservationReply {
            slot: 0,
            reply: ReservationReply::Installed,
        };
        let cancel = CancelDemand { partition: 0 };
        let mut ops = vec![
            PublishH1Supply {
                partition: 1,
                returnable: true,
                blocked: false,
            },
            demand.clone(),
            PrepareH1Match,
        ];
        ops.extend(if cancel_before_install {
            [cancel, install]
        } else {
            [install, cancel]
        });
        ops.extend([
            H1CancelStep,
            demand.clone(),
            PrepareH1Match,
            H1ReservationReply {
                slot: 0,
                reply: ReservationReply::Candidate,
            },
        ]);
        assert_eq!(
            1,
            driver::run_before_quiesce(Profile::SharedGroup, &ops).h1_borrows
        );
    }
}

#[test]
fn missed_h1_probes_reserve_the_last_untried_peer() {
    use operations::{ProbeReply, ReservationReply};
    use Operation::*;
    let mut ops: Vec<_> = (1..=3)
        .map(|partition| PublishH1Supply {
            partition,
            returnable: true,
            blocked: false,
        })
        .collect();
    ops.extend([
        PublishDemand {
            partition: 0,
            requirement: Requirement::H1Compatible,
        },
        PrepareH1Match,
        H1ProbeReply {
            slot: 0,
            reply: ProbeReply::Busy,
        },
        H1ProbeReply {
            slot: 0,
            reply: ProbeReply::Expired,
        },
        H1ReservationReply {
            slot: 0,
            reply: ReservationReply::Candidate,
        },
    ]);
    assert_eq!(
        1,
        driver::run_before_quiesce(Profile::SharedGroup, &ops).h1_borrows
    );
}

#[test]
fn replaced_h2_generation_survives_a_late_reclaim() {
    use Operation::*;
    for observed_before_replacement in [false, true] {
        let accepting = PublishH2Supply {
            partition: 1,
            fresh_generation: true,
            idle: true,
        };
        let mut ops = vec![
            TakePermit,
            TakePermit,
            accepting.clone(),
            PublishDemand {
                partition: 0,
                requirement: Requirement::H1Required,
            },
            PrepareH2Reclaim,
        ];
        if observed_before_replacement {
            // The old generation was busy. Its reply arrives after the newer idle report.
            ops.push(ObserveH2Reclaim { closed: false });
        }
        ops.extend([
            accepting,
            SettleH2Reclaim { closed: true },
            PrepareCapacityDelivery,
            PrepareH2Reclaim,
            SettleH2Reclaim { closed: true },
            PrepareCapacityDelivery,
        ]);
        let report = driver::run_before_quiesce(Profile::SharedGroup, &ops);
        assert_eq!(report.h2_reclaims, 2);
        assert_eq!(report.capacity_deliveries, 1);
    }
}

#[test]
fn a_stale_route_withdraws_only_its_exact_h2_generation() {
    use Operation::*;
    for replace in [false, true] {
        let report = driver::run_before_quiesce(
            Profile::SharedGroup,
            &[
                TakePermit,
                TakePermit,
                PublishH2Supply {
                    partition: 1,
                    fresh_generation: true,
                    idle: false,
                },
                PublishDemand {
                    partition: 0,
                    requirement: Requirement::H2Required,
                },
                PrepareH2Route,
                PublishH2Supply {
                    partition: 1,
                    fresh_generation: replace,
                    idle: false,
                },
                SettleAssignment {
                    slot: 0,
                    outcome: Outcome::Retry,
                    successor: Successor::None,
                    stale_route: true,
                },
                PrepareH2Route,
            ],
        );
        assert_eq!(report.h2_routes, if replace { 2 } else { 1 });
    }
}
