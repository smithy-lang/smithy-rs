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
use operations::{sequence, Operation, Outcome, Profile, Requirement};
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
                successor: false,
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
