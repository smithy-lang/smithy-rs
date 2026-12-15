/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Exercise each transition from a constructed residence. Counts are sampled
//! before teardown, so draining outstanding work cannot satisfy an assertion.

use super::super::test_util::operation_sequence::{
    CutoffSelector,
    DemandSelector::*,
    Lane,
    Operation::{self, *},
    Requirement, SLOTS,
};
use super::super::test_util::queue_harness::{run_before_quiesce, SequenceReport};
use proptest::prelude::*;

fn exercise(lane: Lane, slot: u8, other: u8) -> SequenceReport {
    let register = Register {
        slot,
        requirement: Requirement::H1Compatible,
    };
    let reserve = ReserveDelivery { demand: Current };
    let capacity = CommitCapacity { crossing: 0 };
    let borrowed = CommitBorrowedH1 { crossing: 0 };
    let poll = Poll { slot };
    let cancel = Cancel { slot };
    let start = StartEstablishment { slot };
    let finish = CommitEstablishment { slot };
    let h2 = OfferH2Activation {
        cutoff: CutoffSelector::None,
    };
    let mut total = SequenceReport::default();
    let mut run = |setup: &[Operation], events: &[Operation]| {
        let mut ops = setup.to_vec();
        ops.extend_from_slice(events);
        total.absorb(&run_before_quiesce(lane, &ops));
    };
    run(&[], &[OfferReturnedH1, h2.clone()]);
    let mut admitted = vec![register.clone()];
    if lane.is_bounded() {
        let waiting = admitted.clone();
        let reserved = [register.clone(), poll.clone(), reserve.clone()];
        run(
            &waiting,
            &[
                Register {
                    slot: other,
                    requirement: Requirement::H2Required,
                },
                Cancel { slot: other },
                cancel.clone(),
            ],
        );
        run(
            &waiting,
            &[
                ReserveDelivery { demand: Stale },
                SupersedeDemand { demand: Stale },
                SupersedeDemand { demand: Current },
            ],
        );
        for offer in [OfferReturnedH1, h2.clone()] {
            run(&waiting, &[offer.clone()]);
            for commit in [capacity.clone(), borrowed.clone()] {
                run(&reserved, &[offer.clone(), commit.clone(), poll.clone()]);
                run(
                    &reserved,
                    &[offer.clone(), cancel.clone(), cancel.clone(), commit],
                );
            }
        }
        run(&reserved, &[borrowed, poll.clone()]);
        admitted.extend([reserve, capacity]);
    }
    run(&admitted, &[cancel.clone()]);
    for offer in [OfferReturnedH1, h2] {
        run(&admitted, &[offer.clone(), cancel.clone()]);
        run(
            &admitted,
            &[poll.clone(), poll.clone(), offer, poll.clone()],
        );
    }
    run(
        &admitted,
        &[
            poll.clone(),
            cancel.clone(),
            cancel,
            start.clone(),
            finish.clone(),
        ],
    );
    run(&admitted, &[poll.clone(), finish.clone(), poll.clone()]);
    run(&admitted, &[poll.clone(), start, finish, poll]);
    total
}

fn check_bounded(total: SequenceReport) {
    // Admission crossings, including both ways a commit can lose.
    assert!(total.reservations > 0, "{total:?}");
    assert!(total.reservations_rejected > 0, "{total:?}");
    assert!(total.capacity_committed > 0, "{total:?}");
    assert!(total.capacity_refused_pending > 0, "{total:?}");
    assert!(total.capacity_refused_cancelled > 0, "{total:?}");
    assert!(total.borrowed_committed > 0, "{total:?}");
    assert!(total.borrowed_refused_pending > 0, "{total:?}");
    assert!(total.borrowed_refused_cancelled > 0, "{total:?}");
    assert!(total.supersede_true > 0, "{total:?}");
    assert!(total.supersede_false > 0, "{total:?}");

    // Protocol offers landing in every residence that accepts them.
    assert!(total.h1_to_waiting > 0, "{total:?}");
    assert!(total.h1_to_reserved > 0, "{total:?}");
    assert!(total.h1_to_admitted > 0, "{total:?}");
    assert!(total.h1_to_launching > 0, "{total:?}");
    assert!(total.h1_refused > 0, "{total:?}");
    assert!(total.h2_to_waiting > 0, "{total:?}");
    assert!(total.h2_to_reserved > 0, "{total:?}");
    assert!(total.h2_to_admitted > 0, "{total:?}");
    assert!(total.h2_to_launching > 0, "{total:?}");
    assert!(total.h2_none > 0, "{total:?}");

    // Establishment racing a result, and reporting after removal.
    assert!(total.start_true > 0, "{total:?}");
    assert!(total.start_false > 0, "{total:?}");
    assert!(total.establish_committed_submitted > 0, "{total:?}");
    assert!(total.establish_committed_started > 0, "{total:?}");
    assert!(total.establish_refused > 0, "{total:?}");

    // Cancellation from every residence.
    assert!(total.cancel_waiting_head > 0, "{total:?}");
    assert!(total.cancel_waiting_other > 0, "{total:?}");
    assert!(total.cancel_reserved > 0, "{total:?}");
    assert!(total.cancel_admitted > 0, "{total:?}");
    assert!(total.cancel_ready > 0, "{total:?}");
    assert!(total.cancel_launching > 0, "{total:?}");
    assert!(total.cancel_repeated > 0, "{total:?}");

    // Wakers came back for outstanding polls, by transition and by cancel.
    assert!(total.wakes > 0, "{total:?}");
    assert!(total.released_wakers > 0, "{total:?}");
    assert!(total.polls_pending > 0, "{total:?}");
    assert!(total.polls_resolved > 0, "{total:?}");
}

fn check_unbounded(total: SequenceReport) {
    // Reached.
    assert!(total.registrations > 0, "{total:?}");
    assert!(total.polls_start > 0, "{total:?}");
    assert!(total.start_true > 0, "{total:?}");
    assert!(total.start_false > 0, "{total:?}");
    assert!(total.establish_committed_submitted > 0, "{total:?}");
    assert!(total.establish_committed_started > 0, "{total:?}");
    assert!(total.establish_refused > 0, "{total:?}");
    assert!(total.h1_to_admitted > 0, "{total:?}");
    assert!(total.h1_to_launching > 0, "{total:?}");
    assert!(total.h1_refused > 0, "{total:?}");
    assert!(total.h2_to_admitted > 0, "{total:?}");
    assert!(total.h2_to_launching > 0, "{total:?}");
    assert!(total.cancel_admitted > 0, "{total:?}");
    assert!(total.cancel_ready > 0, "{total:?}");
    assert!(total.cancel_launching > 0, "{total:?}");
    assert!(total.cancel_repeated > 0, "{total:?}");
    assert!(total.wakes > 0, "{total:?}");

    // Forbidden: no FIFO, no demand, no crossings.
    assert_eq!(0, total.reservations, "{total:?}");
    assert_eq!(0, total.reservations_rejected, "{total:?}");
    assert_eq!(0, total.capacity_committed, "{total:?}");
    assert_eq!(0, total.borrowed_committed, "{total:?}");
    assert_eq!(0, total.supersede_true, "{total:?}");
    assert_eq!(0, total.supersede_false, "{total:?}");
    assert_eq!(0, total.h1_to_waiting, "{total:?}");
    assert_eq!(0, total.h1_to_reserved, "{total:?}");
    assert_eq!(0, total.h2_to_waiting, "{total:?}");
    assert_eq!(0, total.h2_to_reserved, "{total:?}");
    assert_eq!(0, total.cancel_waiting_head, "{total:?}");
    assert_eq!(0, total.cancel_waiting_other, "{total:?}");
    assert_eq!(0, total.cancel_reserved, "{total:?}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]
    #[test]
    fn queue_paths(slot in 0..SLOTS, offset in 1..SLOTS) {
        let other = (slot + offset) % SLOTS;
        check_bounded(exercise(Lane::Bounded, slot, other));
        check_unbounded(exercise(Lane::Unbounded, slot, other));
    }
}
