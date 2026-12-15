/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Generated operation sequences against the production acquisition queue.
//!
//! Each generated sequence is applied by the harness, which audits after
//! every operation and quiesces at the end; see [`driver`] for what
//! those checks cover. The deterministic tests below pin harness behavior
//! that the generated tests rely on.

use operations::{sequence, CutoffSelector, DemandSelector, Lane, Operation, Requirement};
mod coverage;
mod driver;
mod model;
mod operations;

use driver::run_sequence;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 512,
        ..ProptestConfig::default()
    })]

    #[test]
    fn bounded_sequences_preserve_invariants(operations in sequence(Lane::Bounded)) {
        run_sequence(Lane::Bounded, &operations);
    }

    #[test]
    fn unbounded_sequences_preserve_invariants(operations in sequence(Lane::Unbounded)) {
        run_sequence(Lane::Unbounded, &operations);
    }
}

// Longer soak for local runs; not part of the default suite.
proptest! {
    #![proptest_config(ProptestConfig {
        cases: 10_000,
        ..ProptestConfig::default()
    })]
    #[test]
    #[ignore = "long soak; run explicitly"]
    fn soak_bounded_sequences(operations in sequence(Lane::Bounded)) {
        run_sequence(Lane::Bounded, &operations);
    }
}

// Deterministic sequences that pin the harness's own behavior so a broken
// harness cannot pass the generated tests vacuously.

#[test]
fn empty_sequence_is_quiescent_in_every_lane() {
    for lane in Lane::ALL {
        let report = run_sequence(lane, &[]);
        assert_eq!(0, report.operations);
        assert_eq!(0, report.registrations);
        assert_eq!(1, report.quiesce_runs);
        assert_eq!(0, report.quiesce_steps);
    }
}

#[test]
fn bounded_delivery_reaches_establishment() {
    let report = run_sequence(
        Lane::Bounded,
        &[
            Operation::Register {
                slot: 0,
                requirement: Requirement::H1Compatible,
            },
            Operation::Poll { slot: 0 },
            Operation::ReserveDelivery {
                demand: DemandSelector::Current,
            },
            Operation::CommitCapacity { crossing: 0 },
            Operation::Poll { slot: 0 },
            Operation::StartEstablishment { slot: 0 },
            Operation::CommitEstablishment { slot: 0 },
            Operation::Poll { slot: 0 },
        ],
    );
    assert_eq!(1, report.reservations);
    assert_eq!(1, report.capacity_committed);
    assert_eq!(1, report.polls_pending);
    assert_eq!(1, report.polls_start);
    assert_eq!(1, report.start_true);
    assert_eq!(1, report.establish_committed_started);
    assert_eq!(1, report.polls_resolved);
    // The pending poll was woken once, by the capacity commit.
    assert_eq!(1, report.wakes);
    assert_eq!(0, report.quiesce_steps);
}

#[test]
fn local_h1_return_beats_crossing_capacity() {
    let report = run_sequence(
        Lane::Bounded,
        &[
            Operation::Register {
                slot: 0,
                requirement: Requirement::H1Compatible,
            },
            Operation::Poll { slot: 0 },
            Operation::ReserveDelivery {
                demand: DemandSelector::Current,
            },
            Operation::OfferReturnedH1,
            Operation::CommitCapacity { crossing: 0 },
            Operation::Poll { slot: 0 },
        ],
    );
    assert_eq!(1, report.h1_to_reserved);
    assert_eq!(1, report.capacity_refused_pending);
    assert_eq!(1, report.wakes);
    assert_eq!(1, report.polls_resolved);
}

#[test]
fn cancel_during_crossing_returns_both_payloads() {
    let report = run_sequence(
        Lane::Bounded,
        &[
            Operation::Register {
                slot: 0,
                requirement: Requirement::H1Compatible,
            },
            Operation::Poll { slot: 0 },
            Operation::ReserveDelivery {
                demand: DemandSelector::Current,
            },
            Operation::OfferReturnedH1,
            Operation::Cancel { slot: 0 },
            Operation::Cancel { slot: 0 },
            Operation::CommitBorrowedH1 { crossing: 0 },
        ],
    );
    assert_eq!(1, report.cancel_reserved);
    assert_eq!(1, report.cancel_repeated);
    assert_eq!(1, report.borrowed_refused_cancelled);
    // Cancellation releases the polled attempt's waker unwoken; the later
    // commit returns the payloads without it.
    assert_eq!(1, report.released_wakers);
    assert_eq!(0, report.wakes);
}

#[test]
fn returned_h1_prefers_older_launching_attempt_over_waiting_head() {
    let report = run_sequence(
        Lane::Bounded,
        &[
            Operation::Register {
                slot: 0,
                requirement: Requirement::H1Compatible,
            },
            Operation::ReserveDelivery {
                demand: DemandSelector::Current,
            },
            Operation::CommitCapacity { crossing: 0 },
            Operation::Poll { slot: 0 },
            Operation::Register {
                slot: 1,
                requirement: Requirement::H1Compatible,
            },
            Operation::OfferReturnedH1,
        ],
    );
    assert_eq!(1, report.h1_to_launching);
    assert_eq!(0, report.h1_to_waiting);
}

#[test]
fn h2_activation_through_a_cutoff_serves_only_prioritized_attempts() {
    let report = run_sequence(
        Lane::Unbounded,
        &[
            Operation::Register {
                slot: 0,
                requirement: Requirement::H2Required,
            },
            Operation::Register {
                slot: 1,
                requirement: Requirement::H2Required,
            },
            // Slot 0 is at the cutoff and is served.
            Operation::OfferH2Activation {
                cutoff: CutoffSelector::Slot(0),
            },
            // Only slot 1 remains and it is past the cutoff: production
            // would not offer through this cutoff, so the harness skips.
            Operation::OfferH2Activation {
                cutoff: CutoffSelector::Slot(0),
            },
            // The route cutoff recorded now covers slot 1.
            Operation::OfferH2Activation {
                cutoff: CutoffSelector::RouteCutoff,
            },
        ],
    );
    assert_eq!(2, report.h2_to_admitted);
    assert_eq!(1, report.skipped);
    assert_eq!(0, report.h2_none);
}

#[test]
fn retired_demand_is_rejected() {
    let report = run_sequence(
        Lane::Bounded,
        &[
            Operation::Register {
                slot: 0,
                requirement: Requirement::H2Required,
            },
            Operation::Register {
                slot: 1,
                requirement: Requirement::H1Compatible,
            },
            Operation::Cancel { slot: 0 },
            Operation::ReserveDelivery {
                demand: DemandSelector::Stale,
            },
            Operation::SupersedeDemand {
                demand: DemandSelector::Stale,
            },
            Operation::SupersedeDemand {
                demand: DemandSelector::Current,
            },
        ],
    );
    assert_eq!(1, report.cancel_waiting_head);
    assert_eq!(1, report.reservations_rejected);
    assert_eq!(1, report.supersede_false);
    assert_eq!(1, report.supersede_true);
}

#[test]
fn establishment_task_reports_after_cancellation() {
    let report = run_sequence(
        Lane::Unbounded,
        &[
            Operation::Register {
                slot: 0,
                requirement: Requirement::H1Compatible,
            },
            Operation::Poll { slot: 0 },
            Operation::Cancel { slot: 0 },
            Operation::StartEstablishment { slot: 0 },
            Operation::CommitEstablishment { slot: 0 },
        ],
    );
    assert_eq!(1, report.polls_start);
    assert_eq!(1, report.cancel_launching);
    assert_eq!(1, report.start_false);
    assert_eq!(1, report.establish_refused);
}

#[test]
fn ready_results_follow_their_waiter() {
    use Operation::*;
    let report = run_sequence(
        Lane::Unbounded,
        &[
            Register {
                slot: 0,
                requirement: Requirement::H1Compatible,
            },
            Register {
                slot: 1,
                requirement: Requirement::H1Compatible,
            },
            OfferH2Activation {
                cutoff: CutoffSelector::None,
            },
            OfferReturnedH1,
            Poll { slot: 1 },
            Cancel { slot: 0 },
        ],
    );
    assert_eq!(report.polls_resolved, 1);
    assert_eq!(report.cancel_ready, 1);
}

#[test]
fn repoll_replaces_the_waker_used_for_delivery_or_cancellation() {
    use Operation::*;
    for complete in [false, true] {
        let mut ops = vec![
            Register {
                slot: 0,
                requirement: Requirement::H1Compatible,
            },
            Poll { slot: 0 },
            Poll { slot: 0 },
            PollWithNewWaker { slot: 0 },
        ];
        ops.push(if complete {
            OfferReturnedH1
        } else {
            Cancel { slot: 0 }
        });
        let report = run_sequence(Lane::Bounded, &ops);
        assert_eq!(report.wakes, usize::from(complete));
        assert_eq!(report.released_wakers, usize::from(!complete));
    }
}
