/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Construct saturation and demand explicitly so every generated example
//! must reach the named transition before the driver drains outstanding work.

use super::driver::run_before_quiesce;
use super::operations::{Path, Profile};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]
    #[test]
    fn admission_paths(requester in 0u8..4, idle in any::<bool>()) {
        for profile in Profile::ALL {
            let reuses = matches!(profile, Profile::TwoGroups | Profile::SharedGroup);
            for path in Path::ALL {
                let report = run_before_quiesce(profile, &path.prefix(profile, requester, idle));
                match path {
                    Path::Capacity => prop_assert_eq!(report.capacity_deliveries, 1),
                    Path::H1Reuse => prop_assert_eq!(report.h1_borrows, usize::from(reuses)),
                    Path::H1Reclaim => prop_assert_eq!(report.h1_reclaims, 1),
                    Path::H2Route => prop_assert_eq!(report.h2_routes, usize::from(reuses)),
                    Path::H2Reclaim => prop_assert_eq!(report.h2_reclaims, 1),
                }
            }
        }
    }
}
