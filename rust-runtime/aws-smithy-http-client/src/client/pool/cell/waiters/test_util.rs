/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Generated-sequence validation support for one cell's acquisition queue.
//!
//! The harness drives [`super::AcquisitionQueue`] directly and stands in for
//! the acquisition tasks, admission deliveries, returned senders, and
//! establishment tasks that would otherwise call it from behind the cell
//! lock. No cell exists and no lock is taken.

/// Lanes and the operation vocabulary that sequences are generated from.
pub(super) mod operation_sequence;
/// Plays every caller of the queue and compares its model with queue state.
pub(super) mod queue_harness;
