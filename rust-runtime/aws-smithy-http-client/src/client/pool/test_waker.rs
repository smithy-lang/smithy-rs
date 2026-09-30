/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Test wakers whose callbacks run caller code.
//!
//! The pool must never clone, drop, or wake a waker while it holds a pool
//! lock, because an executor's waker callbacks may re-enter the pool. A waker
//! built from [`std::task::Wake`] can run code on wake and drop, but not on
//! clone: cloning it only increments an `Arc` count. The clone hook therefore
//! builds its waker from a raw vtable.

use std::sync::Arc;
use std::task::{RawWaker, RawWakerVTable, Wake, Waker};

/// The hook a [`waker_with_wake_hook`] waker runs on every wake.
struct WakeHook(Box<dyn Fn() + Send + Sync>);

impl Wake for WakeHook {
    fn wake(self: Arc<Self>) {
        (self.0)();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        (self.0)();
    }
}

/// Returns a waker that runs `hook` each time it is woken.
///
/// Cloning and dropping the waker do not run the hook.
pub(super) fn waker_with_wake_hook(hook: impl Fn() + Send + Sync + 'static) -> Waker {
    Waker::from(Arc::new(WakeHook(Box::new(hook))))
}

/// The hook a [`waker_with_clone_hook`] waker runs on every clone.
struct CloneHook(Box<dyn Fn() + Send + Sync>);

static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop_waker);

/// Returns a waker that runs `hook` each time it is cloned.
///
/// Waking and dropping the waker do not run the hook.
pub(super) fn waker_with_clone_hook(hook: impl Fn() + Send + Sync + 'static) -> Waker {
    let data = Arc::into_raw(Arc::new(CloneHook(Box::new(hook)))).cast::<()>();
    // SAFETY: `data` owns one strong reference to a `CloneHook`, and every
    // `VTABLE` callback preserves that ownership contract.
    unsafe { Waker::from_raw(RawWaker::new(data, &VTABLE)) }
}

/// Runs the hook, then takes a strong reference for the new waker.
///
/// # Safety
///
/// `data` must come from [`waker_with_clone_hook`] and still own a reference.
unsafe fn clone(data: *const ()) -> RawWaker {
    let hook = data.cast::<CloneHook>();
    // SAFETY: the waker being cloned owns a strong reference, so `hook` is live.
    unsafe {
        ((*hook).0)();
        Arc::increment_strong_count(hook);
    }
    RawWaker::new(data, &VTABLE)
}

/// Consumes the waker's strong reference.
///
/// # Safety
///
/// As for [`clone`]; the waker is consumed.
unsafe fn wake(data: *const ()) {
    // SAFETY: waking by value transfers the waker's reference to this call.
    drop(unsafe { Arc::from_raw(data.cast::<CloneHook>()) });
}

/// Does nothing; waking by reference keeps the waker's reference.
unsafe fn wake_by_ref(_data: *const ()) {}

/// Releases the waker's strong reference.
///
/// # Safety
///
/// As for [`clone`]; the waker is dropped.
unsafe fn drop_waker(data: *const ()) {
    // SAFETY: dropping the waker releases the reference it owns.
    drop(unsafe { Arc::from_raw(data.cast::<CloneHook>()) });
}
