/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use futures_util::future::{FutureExt, Shared, WeakShared};
use std::any::Any;
use std::fmt;
use std::future::Future;
use std::panic::{self, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

/// Expiry-aware cache
///
/// [`ExpiringCache`] implements two important features:
/// 1. Respect expiry of contents
/// 2. Deduplicate load requests to prevent thundering herds when no value is present.
///
/// Deduplication needs a loader that owns its inputs. See
/// [`get_or_load_coalesced`](ExpiringCache::get_or_load_coalesced).
///
/// # Liveness
///
/// `get_or_load_coalesced` never makes a caller wait for another caller's future to be polled.
/// Every caller waiting for a coalesced load polls the same shared future, so the load finishes as
/// long as any of them is polled. Applications can stop polling a future without dropping it, for
/// example a request buffered in `buffer_unordered` while the consumer awaits another request on
/// the same client. The legacy `get_or_load` method retains its caller-owned load for
/// compatibility with published generated SDKs; new code should use `get_or_load_coalesced` or the
/// non-blocking borrowed-loader fallback.
pub struct ExpiringCache<T, E> {
    /// Amount of time before the actual expiration time
    /// when the value is considered expired.
    buffer_time: Duration,
    /// Held only for short, synchronous reads and updates. Code holding this lock must not
    /// await, poll a future, call a loader, or drop an in-flight load (that can drop the
    /// loader's future).
    state: Arc<Mutex<State<T, E>>>,
}

struct State<T, E> {
    value: Option<(T, SystemTime)>,
    /// A weak handle does not keep an abandoned load alive. Any caller waiting for the load owns
    /// a strong [`LoadDriver`], so an upgrade only fails if the load has been cancelled and can't
    /// finish.
    load: Option<WeakLoadDriver<T, E>>,
    /// Created only when published code calls the legacy `get_or_load` API. New code uses the
    /// cooperative or independent-load paths and pays no allocation or clone cost for this gate.
    legacy_load: Option<Arc<tokio::sync::Mutex<()>>>,
}

/// The shared future that runs a coalesced load.
///
/// `Shared` requires a `Clone` output, and loader errors usually aren't `Clone`. Returning an
/// `Arc<Attempt>` makes the output cloneable while the attempt's mutex permits `T` and `E` to be
/// `Send` without also requiring them to be `Sync`.
type LoadFuture<T, E> = Pin<Box<dyn Future<Output = Arc<Attempt<T, E>>> + Send + 'static>>;
type LoadDriver<T, E> = Shared<LoadFuture<T, E>>;
type WeakLoadDriver<T, E> = WeakShared<LoadFuture<T, E>>;

/// The result of one coalesced load.
struct Attempt<T, E> {
    outcome: Mutex<Option<Outcome<T, E>>>,
}

enum Outcome<T, E> {
    Loaded(T),
    /// The caller that started the load takes the error. Other callers start another load.
    Failed(Option<E>),
    /// The first caller to see the panic resumes it. Other callers start another load, except the
    /// one that started this load, which panics with a message instead.
    Panicked(Option<Box<dyn Any + Send + 'static>>),
}

/// What a `get_or_load_coalesced` call does after the load it waited for finishes.
enum Settled<T, E> {
    Value(T),
    Error(E),
    Panic(Box<dyn Any + Send + 'static>),
    PanickedElsewhere,
    Retry,
}

impl<T, E> Clone for ExpiringCache<T, E> {
    fn clone(&self) -> Self {
        Self {
            buffer_time: self.buffer_time,
            state: self.state.clone(),
        }
    }
}

impl<T, E> fmt::Debug for ExpiringCache<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (expiration, driver) = {
            let state = lock(&self.state);
            (
                state.value.as_ref().map(|(_, expiration)| *expiration),
                state.load.as_ref().and_then(WeakShared::upgrade),
            )
        };
        let load_in_progress = driver.is_some();
        // A temporary strong handle could become the final handle if the last waiter is dropped
        // concurrently, so drop it outside the state lock.
        drop(driver);
        f.debug_struct("ExpiringCache")
            .field("buffer_time", &self.buffer_time)
            .field("expiration", &expiration)
            .field("load_in_progress", &load_in_progress)
            .finish()
    }
}

impl<T, E> ExpiringCache<T, E>
where
    T: Clone,
{
    /// Creates `ExpiringCache` with the given `buffer_time`.
    pub fn new(buffer_time: Duration) -> Self {
        ExpiringCache {
            buffer_time,
            state: Arc::new(Mutex::new(State {
                value: None,
                load: None,
                legacy_load: None,
            })),
        }
    }

    #[cfg(test)]
    fn get(&self) -> Option<T> {
        lock(&self.state).cached()
    }

    /// Returns the cached value, or serializes concurrent loads and runs one of them.
    ///
    /// This method retains its original behavior for compatibility with published generated SDKs.
    /// The selected loader belongs to one caller, so another caller can wait for a request future
    /// that has stopped being polled. New code with an owned loader should use
    /// [`get_or_load_coalesced`](ExpiringCache::get_or_load_coalesced), which any waiter can drive.
    pub async fn get_or_load<F, Fut>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(T, SystemTime), E>>,
    {
        let legacy_load = {
            let mut state = lock(&self.state);
            if let Some(value) = state.cached() {
                return Ok(value);
            }
            state
                .legacy_load
                .get_or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };

        let _load = legacy_load.lock().await;
        if let Some(value) = lock(&self.state).cached() {
            return Ok(value);
        }

        let (value, expiration) = f().await?;
        Ok(lock(&self.state).commit(value, expiration))
    }

    /// Returns the cached value, or independently runs the borrowed loader.
    ///
    /// Concurrent calls can each run their loader. The first value to finish loading is cached,
    /// and every successful caller returns that value. No caller waits for another caller's load.
    #[cfg(any(test, all(feature = "client", feature = "http-auth")))]
    pub(crate) async fn get_or_load_uncoalesced<F, Fut>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(T, SystemTime), E>>,
    {
        if let Some(value) = lock(&self.state).cached() {
            return Ok(value);
        }
        let (value, expiration) = f().await?;
        Ok(lock(&self.state).commit(value, expiration))
    }

    /// Returns the cached value, or loads one, sharing the load between concurrent callers.
    ///
    /// When there is no value and no load in progress, this starts a load with the future that
    /// `loader` returns. Other callers that find no value wait for that load instead of calling
    /// their own `loader`. Any of them can drive the load: each one polls the same shared future,
    /// so it finishes even if the caller that started it is no longer polled.
    ///
    /// - When the load succeeds, every waiting caller returns the loaded value.
    /// - When it fails, the caller that started it returns the error. Each other caller starts
    ///   a new load with its own `loader` or waits for one that another caller started.
    /// - When every waiting caller is dropped before the load finishes, the load is cancelled
    ///   and its future dropped. The next caller starts a new load.
    /// - When the loader or caching its value panics, the first caller to see the panic resumes
    ///   it, and the cache stays usable.
    ///
    /// `loader` is called only if this call starts a load, and it is called when the load is
    /// first polled.
    pub async fn get_or_load_coalesced<F, Fut>(&self, loader: F) -> Result<T, E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(T, SystemTime), E>> + Send + 'static,
        T: Send + 'static,
        E: Send + 'static,
    {
        let mut loader = Some(loader);
        loop {
            let (driver, started) = {
                let mut state = lock(&self.state);
                if let Some(value) = state.cached() {
                    return Ok(value);
                }
                match state.load.as_ref().and_then(WeakShared::upgrade) {
                    Some(driver) => (driver, false),
                    None => {
                        // A call that started a load returns once that load finishes, so a call
                        // that gets here still has its loader.
                        let loader = loader.take().expect("loader is only used once");
                        (self.start_load(&mut state, loader), true)
                    }
                }
            };

            let attempt = driver.await;
            match attempt.settle(started) {
                Settled::Value(value) => return Ok(value),
                Settled::Error(err) => return Err(err),
                Settled::Panic(payload) => panic::resume_unwind(payload),
                Settled::PanickedElsewhere => {
                    panic!("a load started by this call panicked while another call polled it")
                }
                Settled::Retry => {}
            }
        }
    }

    fn start_load<F, Fut>(&self, state: &mut State<T, E>, loader: F) -> LoadDriver<T, E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(T, SystemTime), E>> + Send + 'static,
        T: Send + 'static,
        E: Send + 'static,
    {
        // State stores only a weak driver, so the driver can own the state without forming a
        // reference cycle. Dropping the final waiting caller drops the driver and cancels the
        // loader. A later caller then finds that the weak handle can't be upgraded.
        let driver_state = self.state.clone();
        let driver: LoadFuture<T, E> = Box::pin(async move {
            // Catch a loader panic so that the shared future still completes and wakes every
            // waiter. `finish_load` also catches panics from finalization such as `T::clone`.
            let result = AssertUnwindSafe(async move { loader().await })
                .catch_unwind()
                .await;
            Arc::new(Attempt {
                outcome: Mutex::new(Some(finish_load(&driver_state, result))),
            })
        });
        let driver = driver.shared();

        state.load = driver.downgrade();
        driver
    }

    /// If the value is expired, clears the cache. Otherwise, yields the current value.
    pub async fn yield_or_clear_if_expired(&self, now: SystemTime) -> Option<T> {
        let expired_value = {
            let mut state = lock(&self.state);
            match &state.value {
                Some((value, expiration)) => {
                    if !expired(*expiration, self.buffer_time, now) {
                        return Some(value.clone());
                    }
                    state.value.take()
                }
                None => None,
            }
        };
        if let Some((_value, expiration)) = expired_value {
            tracing::debug!(expiry = ?expiration, delta = ?now.duration_since(expiration), "An item existed but it expired.");
        }
        None
    }
}

impl<T: Clone, E> State<T, E> {
    fn cached(&self) -> Option<T> {
        self.value.as_ref().map(|(value, _)| value.clone())
    }

    /// Stores `value` unless the cache already has one, and returns the cached value.
    ///
    /// The first value to finish loading wins, so concurrent loads agree on one value.
    fn commit(&mut self, value: T, expiration: SystemTime) -> T {
        match &self.value {
            Some((existing, _)) => existing.clone(),
            None => {
                self.value = Some((value.clone(), expiration));
                value
            }
        }
    }
}

fn finish_load<T: Clone, E>(
    state: &Mutex<State<T, E>>,
    result: std::thread::Result<Result<(T, SystemTime), E>>,
) -> Outcome<T, E> {
    let mut state = lock(state);
    // Clear the weak handle before publishing any result. A completed failure must not be joined
    // again, and a completed success must not be reused after the cached value expires.
    state.load.take();

    // `Shared` poisons itself without waking every waiter if its future unwinds. Catch panics from
    // finalization, including a panicking `T::clone` in `commit`, while the state lock is still
    // held and the old load is cleared. This prevents cleanup from racing with a newer load.
    panic::catch_unwind(AssertUnwindSafe(|| match result {
        Ok(Ok((value, expiration))) => Outcome::Loaded(state.commit(value, expiration)),
        Ok(Err(err)) => Outcome::Failed(Some(err)),
        Err(payload) => Outcome::Panicked(Some(payload)),
    }))
    .unwrap_or_else(|payload| Outcome::Panicked(Some(payload)))
}

impl<T: Clone, E> Attempt<T, E> {
    fn settle(&self, started: bool) -> Settled<T, E> {
        let mut outcome = lock(&self.outcome);
        match outcome
            .as_mut()
            .expect("a load records its outcome before it completes")
        {
            Outcome::Loaded(value) => Settled::Value(value.clone()),
            Outcome::Failed(err) if started => {
                Settled::Error(err.take().expect("only the starting call takes the error"))
            }
            Outcome::Failed(_) => Settled::Retry,
            Outcome::Panicked(payload) => match payload.take() {
                Some(payload) => Settled::Panic(payload),
                None if started => Settled::PanickedElsewhere,
                None => Settled::Retry,
            },
        }
    }
}

/// Locks a mutex, ignoring poisoning.
///
/// The cache's critical sections only move and clone values, so the state is consistent even if
/// one of them panicked (for example in `T::clone`).
fn lock<S>(mutex: &Mutex<S>) -> MutexGuard<'_, S> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn expired(expiration: SystemTime, buffer_time: Duration, now: SystemTime) -> bool {
    now >= (expiration - buffer_time)
}

#[cfg(test)]
mod tests {
    use super::{expired, ExpiringCache, Shared, WeakShared};
    use futures_util::FutureExt;
    use std::future::Future;
    use std::pin::{pin, Pin};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};
    use std::time::{Duration, SystemTime};
    use tokio::sync::oneshot;
    use tracing_test::traced_test;

    type Cache = ExpiringCache<String, TestError>;
    type Loaded = Result<(String, SystemTime), TestError>;
    type LoadFuture = Pin<Box<dyn Future<Output = Loaded> + Send>>;

    /// A loader error that isn't `Clone`.
    #[derive(Debug)]
    struct TestError(&'static str);

    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for TestError {}

    #[derive(Debug)]
    struct PanicOnClone(Arc<AtomicBool>);

    impl Clone for PanicOnClone {
        fn clone(&self) -> Self {
            assert!(!self.0.load(Ordering::SeqCst), "value clone panicked");
            Self(self.0.clone())
        }
    }

    fn epoch_secs(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn value(name: &str, expiration_secs: u64) -> Loaded {
        Ok((name.to_string(), epoch_secs(expiration_secs)))
    }

    fn panicking() -> Loaded {
        panic!("loader panicked")
    }

    /// Polls a future once with a no-op waker.
    fn poll_once<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        future.poll_unpin(&mut Context::from_waker(Waker::noop()))
    }

    /// Counts loader calls, and how many loader futures are still alive.
    #[derive(Clone, Default)]
    struct Counters {
        calls: Arc<AtomicUsize>,
        alive: Arc<AtomicUsize>,
    }

    impl Counters {
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn alive(&self) -> usize {
            self.alive.load(Ordering::SeqCst)
        }

        /// A loader that resolves with `result` once `wait` completes.
        fn waiting_loader(
            &self,
            wait: impl Future<Output = ()> + Send + 'static,
            result: Loaded,
        ) -> impl FnOnce() -> LoadFuture + Send + 'static {
            let counters = self.clone();
            move || {
                counters.calls.fetch_add(1, Ordering::SeqCst);
                let alive = AliveGuard::new(counters.alive.clone());
                Box::pin(async move {
                    let _alive = alive;
                    wait.await;
                    result
                })
            }
        }

        /// A loader that resolves with `result` once `release` fires or is dropped.
        fn loader(
            &self,
            release: oneshot::Receiver<()>,
            result: Loaded,
        ) -> impl FnOnce() -> LoadFuture + Send + 'static {
            self.waiting_loader(
                async move {
                    let _ = release.await;
                },
                result,
            )
        }

        /// A loader that never resolves.
        fn pending_loader(&self, result: Loaded) -> impl FnOnce() -> LoadFuture + Send + 'static {
            self.waiting_loader(std::future::pending(), result)
        }

        /// A loader that resolves immediately.
        fn ready_loader(
            &self,
            result: Loaded,
        ) -> impl FnOnce() -> std::future::Ready<Loaded> + Send + 'static {
            let counters = self.clone();
            move || {
                counters.calls.fetch_add(1, Ordering::SeqCst);
                std::future::ready(result)
            }
        }
    }

    struct AliveGuard(Arc<AtomicUsize>);

    impl AliveGuard {
        fn new(alive: Arc<AtomicUsize>) -> Self {
            alive.fetch_add(1, Ordering::SeqCst);
            Self(alive)
        }
    }

    impl Drop for AliveGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn expired_check() {
        let ts = epoch_secs(100);
        assert!(expired(ts, Duration::from_secs(10), epoch_secs(1000)));
        assert!(expired(ts, Duration::from_secs(10), epoch_secs(90)));
        assert!(!expired(ts, Duration::from_secs(10), epoch_secs(10)));
    }

    #[traced_test]
    #[tokio::test]
    async fn cache_clears_if_expired_only() {
        let cache = Cache::new(Duration::from_secs(10));
        assert!(cache
            .yield_or_clear_if_expired(epoch_secs(100))
            .await
            .is_none());

        cache
            .get_or_load(|| async { value("a", 100) })
            .await
            .unwrap();
        assert_eq!(Some("a".to_string()), cache.get());

        // It should not clear the value if it's not expired
        assert_eq!(
            Some("a".to_string()),
            cache.yield_or_clear_if_expired(epoch_secs(10)).await
        );

        // It should clear the value if it's expired
        assert!(cache
            .yield_or_clear_if_expired(epoch_secs(500))
            .await
            .is_none());
        assert!(cache.get().is_none());
    }

    #[test]
    fn cache_and_futures_are_send_sync() {
        fn is_send_sync<T: Send + Sync>(_: &T) {}
        fn is_send<T: Send>(_: &T) {}

        let cache = Cache::new(Duration::from_secs(10));
        is_send_sync(&cache);
        let counters = Counters::default();
        is_send(&cache.get_or_load_coalesced(counters.ready_loader(value("a", 100))));
        is_send(&cache.get_or_load(|| async { value("a", 100) }));
        is_send(&cache.get_or_load_uncoalesced(|| async { value("a", 100) }));
        is_send(&cache.yield_or_clear_if_expired(epoch_secs(0)));
    }

    #[tokio::test]
    async fn borrowed_loaders_still_compile() {
        let cache = Cache::new(Duration::from_secs(10));
        let name = String::from("borrowed");
        let loaded = cache
            .get_or_load(|| async { Ok((name.clone(), epoch_secs(100))) })
            .await
            .unwrap();
        assert_eq!("borrowed", loaded);
    }

    #[tokio::test]
    async fn legacy_get_or_load_still_deduplicates() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        let tasks: Vec<_> = (0..32)
            .map(|i| {
                let cache = cache.clone();
                let loader = counters.waiting_loader(
                    tokio::time::sleep(Duration::from_millis(50)),
                    value(&format!("value{i}"), 100),
                );
                tokio::spawn(async move { cache.get_or_load(loader).await })
            })
            .collect();

        let mut values = Vec::new();
        for task in tasks {
            values.push(task.await.unwrap().unwrap());
        }
        assert!(values.windows(2).all(|w| w[0] == w[1]), "{values:?}");
        assert_eq!(1, counters.calls());
    }

    // The scenario from smithy-rs#5089: the call that started a load stops being polled, but
    // isn't dropped, while its task awaits another call on the same cache.
    #[tokio::test]
    async fn a_later_caller_drives_a_load_whose_starter_is_no_longer_polled() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        let (release, released) = oneshot::channel();

        let mut first =
            pin!(cache.get_or_load_coalesced(counters.loader(released, value("a", 100))));
        assert!(poll_once(&mut first).is_pending());
        assert_eq!(1, counters.calls());

        // `first` is retained but never polled again before `second` finishes.
        let second = cache.get_or_load_coalesced(counters.pending_loader(value("b", 100)));
        release.send(()).unwrap();
        let second = tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("the second call must not wait for the first one to be polled");
        assert_eq!("a", second.unwrap());

        assert_eq!("a", first.await.unwrap());
        assert_eq!(1, counters.calls());
    }

    #[tokio::test]
    async fn an_uncoalesced_borrowed_load_does_not_wait_for_a_retained_load() {
        let cache = Cache::new(Duration::from_secs(10));
        let (_release, released) = oneshot::channel::<()>();
        let mut first = pin!(cache.get_or_load_uncoalesced(|| async move {
            let _ = released.await;
            value("a", 100)
        }));
        assert!(poll_once(&mut first).is_pending());

        let second = tokio::time::timeout(
            Duration::from_secs(5),
            cache.get_or_load_uncoalesced(|| async { value("b", 100) }),
        )
        .await
        .expect("the second call must not wait for the first one");
        assert_eq!("b", second.unwrap());
    }

    #[test]
    fn contention_runs_one_loader() {
        for multi_thread in [false, true] {
            let mut builder = if multi_thread {
                let mut builder = tokio::runtime::Builder::new_multi_thread();
                builder.worker_threads(8);
                builder
            } else {
                tokio::runtime::Builder::new_current_thread()
            };
            let rt = builder.enable_all().build().unwrap();

            rt.block_on(async {
                let cache = Cache::new(Duration::from_secs(10));
                let counters = Counters::default();
                let tasks: Vec<_> = (0..256)
                    .map(|i| {
                        let cache = cache.clone();
                        let loader = counters.waiting_loader(
                            tokio::time::sleep(Duration::from_millis(50)),
                            value(&format!("value{i}"), 100),
                        );
                        tokio::spawn(async move { cache.get_or_load_coalesced(loader).await })
                    })
                    .collect();
                let mut values = Vec::new();
                for task in tasks {
                    values.push(task.await.unwrap().unwrap());
                }
                assert!(
                    values.windows(2).all(|w| w[0] == w[1]),
                    "multi_thread={multi_thread}: {values:?}"
                );
                assert_eq!(1, counters.calls(), "multi_thread={multi_thread}");
            });
        }
    }

    #[tokio::test]
    async fn a_failed_load_goes_to_its_starter_and_one_follower_retries() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        let (release, released) = oneshot::channel();

        let mut starter =
            pin!(cache.get_or_load_coalesced(counters.loader(released, Err(TestError("boom")))));
        assert!(poll_once(&mut starter).is_pending());
        let mut followers: Vec<_> =
            (0..3)
                .map(|i| {
                    Box::pin(cache.get_or_load_coalesced(
                        counters.ready_loader(value(&format!("retry{i}"), 100)),
                    ))
                })
                .collect();
        for follower in &mut followers {
            assert!(poll_once(follower).is_pending());
        }

        release.send(()).unwrap();
        let err = starter.await.expect_err("the starter gets its own error");
        assert_eq!("boom", err.0);

        let mut values = Vec::new();
        for follower in followers {
            values.push(follower.await.unwrap());
        }
        // Exactly one follower started the next load, and every follower got its value.
        assert_eq!(2, counters.calls());
        assert!(values.windows(2).all(|w| w[0] == w[1]), "{values:?}");
    }

    #[tokio::test]
    async fn dropping_the_last_waiter_cancels_the_load() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        let (_release, released) = oneshot::channel::<()>();

        let mut first =
            Box::pin(cache.get_or_load_coalesced(counters.loader(released, value("a", 100))));
        assert!(poll_once(&mut first).is_pending());
        let mut second =
            Box::pin(cache.get_or_load_coalesced(counters.ready_loader(value("b", 100))));
        assert!(poll_once(&mut second).is_pending());
        assert_eq!(1, counters.alive());

        drop(first);
        assert_eq!(
            1,
            counters.alive(),
            "another caller still waits for the load"
        );
        drop(second);
        assert_eq!(
            0,
            counters.alive(),
            "the load's future is dropped with its last waiter"
        );
        assert!(format!("{cache:?}").contains("load_in_progress: false"));

        // The next caller starts a new load.
        let third = cache
            .get_or_load_coalesced(counters.ready_loader(value("c", 100)))
            .await;
        assert_eq!("c", third.unwrap());
        assert_eq!(2, counters.calls());
    }

    #[tokio::test]
    async fn dropping_the_starter_does_not_cancel_a_load_awaited_elsewhere() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        let (release, released) = oneshot::channel();

        let mut starter =
            Box::pin(cache.get_or_load_coalesced(counters.loader(released, value("a", 100))));
        assert!(poll_once(&mut starter).is_pending());
        let mut follower =
            Box::pin(cache.get_or_load_coalesced(counters.ready_loader(value("b", 100))));
        assert!(poll_once(&mut follower).is_pending());

        drop(starter);
        release.send(()).unwrap();
        assert_eq!("a", follower.await.unwrap());
        assert_eq!(1, counters.calls());
    }

    #[tokio::test]
    async fn a_panicking_loader_does_not_wedge_the_cache() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();

        let panicking = cache.get_or_load_coalesced(|| async { panicking() });
        let panic = std::panic::AssertUnwindSafe(panicking)
            .catch_unwind()
            .await
            .expect_err("the panic reaches the polling caller");
        assert_eq!(Some(&"loader panicked"), panic.downcast_ref::<&str>());

        let loaded = cache
            .get_or_load_coalesced(counters.ready_loader(value("a", 100)))
            .await;
        assert_eq!("a", loaded.unwrap());
    }

    #[tokio::test]
    async fn a_panic_while_caching_the_value_wakes_every_waiter() {
        let cache = ExpiringCache::<PanicOnClone, TestError>::new(Duration::from_secs(10));
        let panic_on_clone = Arc::new(AtomicBool::new(true));
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release, released) = oneshot::channel::<()>();

        let starter_cache = cache.clone();
        let starter_value = panic_on_clone.clone();
        let starter = tokio::spawn(async move {
            starter_cache
                .get_or_load_coalesced(move || async move {
                    let _ = started_tx.send(());
                    let _ = released.await;
                    Ok((PanicOnClone(starter_value), epoch_secs(100)))
                })
                .await
        });
        started_rx.await.expect("the first load started");
        let follower_cache = cache.clone();
        let follower_value = panic_on_clone.clone();
        let follower = tokio::spawn(async move {
            follower_cache
                .get_or_load_coalesced(move || async move {
                    Ok((PanicOnClone(follower_value), epoch_secs(100)))
                })
                .await
        });

        // Wait until both callers hold a strong handle to the same load. The temporary handle
        // used for inspection is the third strong handle.
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let driver = {
                    let state = super::lock(&cache.state);
                    state.load.as_ref().and_then(WeakShared::upgrade)
                };
                if driver.as_ref().and_then(Shared::strong_count) == Some(3) {
                    break;
                }
                drop(driver);
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both callers joined the load");

        release.send(()).unwrap();
        for waiter in [starter, follower] {
            let error = tokio::time::timeout(Duration::from_secs(1), waiter)
                .await
                .expect("the waiter was woken")
                .expect_err("caching the value panics");
            assert!(error.is_panic());
        }

        panic_on_clone.store(false, Ordering::SeqCst);
        let retry_value = panic_on_clone.clone();
        cache
            .get_or_load_coalesced(move || async move {
                Ok((PanicOnClone(retry_value), epoch_secs(100)))
            })
            .await
            .expect("the cache remains usable");
    }

    #[tokio::test]
    async fn a_panic_resumes_in_the_first_caller_to_see_it_and_others_retry() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        let (release, released) = oneshot::channel::<()>();

        let mut starter = Box::pin(cache.get_or_load_coalesced(move || async move {
            let _ = released.await;
            panicking()
        }));
        assert!(poll_once(&mut starter).is_pending());
        let follower = cache.get_or_load_coalesced(counters.ready_loader(value("b", 100)));

        // The follower polls the load, sees the panic first, and resumes it.
        release.send(()).unwrap();
        let panic = std::panic::AssertUnwindSafe(follower)
            .catch_unwind()
            .await
            .expect_err("the follower resumes the panic");
        assert_eq!(Some(&"loader panicked"), panic.downcast_ref::<&str>());

        // The starter can't retry without its loader, so it panics too.
        let panic = std::panic::AssertUnwindSafe(starter)
            .catch_unwind()
            .await
            .expect_err("the starter panics");
        assert!(panic.downcast_ref::<&str>().unwrap().contains("panicked"));

        let loaded = cache
            .get_or_load_coalesced(counters.ready_loader(value("c", 100)))
            .await;
        assert_eq!("c", loaded.unwrap());
    }

    #[tokio::test]
    async fn expiration_starts_one_new_load() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        cache
            .get_or_load_coalesced(counters.ready_loader(value("a", 100)))
            .await
            .unwrap();
        assert!(cache
            .yield_or_clear_if_expired(epoch_secs(95))
            .await
            .is_none());

        let (release, released) = oneshot::channel();
        let mut first =
            Box::pin(cache.get_or_load_coalesced(counters.loader(released, value("b", 200))));
        assert!(poll_once(&mut first).is_pending());
        let second = cache.get_or_load_coalesced(counters.ready_loader(value("c", 200)));
        release.send(()).unwrap();
        assert_eq!("b", second.await.unwrap());
        assert_eq!("b", first.await.unwrap());
        assert_eq!(2, counters.calls());
    }

    #[tokio::test]
    async fn a_late_load_does_not_replace_the_winner() {
        let cache = Cache::new(Duration::from_secs(10));
        let (release, released) = oneshot::channel();
        let mut slow = Box::pin(cache.get_or_load_coalesced(move || async move {
            let _ = released.await;
            value("late", 100)
        }));
        assert!(poll_once(&mut slow).is_pending());

        // A borrowed load doesn't join the coalesced one, so it finishes first and wins.
        let fast = cache
            .get_or_load_uncoalesced(|| async { value("winner", 100) })
            .await;
        assert_eq!("winner", fast.unwrap());

        release.send(()).unwrap();
        assert_eq!("winner", slow.await.unwrap());
        assert_eq!(Some("winner".to_string()), cache.get());
    }

    #[tokio::test]
    async fn a_waiter_from_an_old_load_does_not_cancel_a_newer_load() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();

        // Two followers join a load that fails.
        let (release, released) = oneshot::channel();
        let mut starter = Box::pin(
            cache.get_or_load_coalesced(counters.loader(released, Err(TestError("boom")))),
        );
        assert!(poll_once(&mut starter).is_pending());
        let mut retrying =
            Box::pin(cache.get_or_load_coalesced(counters.pending_loader(value("b", 100))));
        assert!(poll_once(&mut retrying).is_pending());
        let stale = Box::pin(cache.get_or_load_coalesced(counters.pending_loader(value("c", 100))));
        let mut stale = stale;
        assert!(poll_once(&mut stale).is_pending());
        release.send(()).unwrap();
        assert!(starter.await.is_err());
        assert_eq!(0, counters.alive());

        // One follower starts the next load. The other still waits on the failed one.
        assert!(poll_once(&mut retrying).is_pending());
        assert_eq!(2, counters.calls());
        assert_eq!(1, counters.alive());

        // Dropping the stale follower must not count against the newer load.
        drop(stale);
        assert_eq!(1, counters.alive());
        drop(retrying);
        assert_eq!(0, counters.alive());
    }

    #[test]
    fn works_without_an_async_runtime() {
        let cache = Cache::new(Duration::from_secs(10));
        let counters = Counters::default();
        let loaded = cache
            .get_or_load_coalesced(counters.ready_loader(value("a", 100)))
            .now_or_never()
            .expect("a ready loader finishes on the first poll");
        assert_eq!("a", loaded.unwrap());
    }
}
