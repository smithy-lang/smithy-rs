/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Warm up each case, apply the stop rule, and calculate calls per process CPU-second.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use crate::BoxError;

/// Cross-SDK stop settings and the minimum CPU measurement time.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// Calls to discard before the measurement.
    pub warmup_iterations: u64,
    /// Stop after this many measured calls.
    pub min_iterations: u64,
    /// Also stop after this much CPU time. Zero disables this stop.
    pub min_cpu: Duration,
    /// Minimum CPU time before the measurement can stop.
    pub min_measure_cpu: Duration,
    /// Calls per clock-reading interval. The harness builds this many inputs together.
    pub check_interval: usize,
}

impl Settings {
    pub fn stop_condition(&self) -> String {
        let mut text = if self.min_cpu.is_zero() {
            format!(
                "fixed {} iterations for every benchmark",
                self.min_iterations
            )
        } else {
            format!(
                "min {} iterations OR {} seconds CPU time (first met wins)",
                self.min_iterations,
                seconds(self.min_cpu)
            )
        };
        if !self.min_measure_cpu.is_zero() {
            text.push_str(&format!(
                " and at least {} second(s) of CPU time",
                seconds(self.min_measure_cpu)
            ));
        }
        text
    }
}

fn seconds(duration: Duration) -> String {
    let secs = duration.as_secs_f64();
    if secs == secs.trunc() {
        format!("{}", secs as u64)
    } else {
        format!("{secs}")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Measurement {
    pub iterations: u64,
    pub cpu: Duration,
    pub wall: Duration,
    pub warmup_iterations: u64,
    pub warmup_wall: Duration,
}

impl Measurement {
    pub fn ops_per_cpu_sec(&self) -> f64 {
        self.iterations as f64 / self.cpu.as_secs_f64()
    }

    pub fn ops_per_wall_sec(&self) -> f64 {
        self.iterations as f64 / self.wall.as_secs_f64()
    }

    pub fn cpu_wall_ratio(&self) -> f64 {
        self.cpu.as_secs_f64() / self.wall.as_secs_f64()
    }
}

/// Return user and system CPU time for all process threads.
///
/// This value equals `getrusage(RUSAGE_SELF)` fields `ru_utime + ru_stime`.
/// `clock_gettime` supplies the nanosecond resolution that short measurements need.
pub fn process_cpu_time() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid timespec and the clock id is a constant every supported platform has.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_PROCESS_CPUTIME_ID) failed");
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// Run one case. `prepare` returns a call that has not started.
///
/// Build each interval's inputs before the clock starts. Measure only the calls.
/// Box each call before the clock starts so the measured loop does not move it.
///
/// Call `warmed_up` once between the warmup and the first measured batch.
pub async fn run<F, Fut>(
    settings: &Settings,
    mut prepare: F,
    warmed_up: impl FnOnce(),
) -> Result<Measurement, BoxError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), BoxError>> + Send + 'static,
{
    let mut batch: Vec<Pin<Box<Fut>>> = Vec::with_capacity(settings.check_interval);

    let warmup_start = Instant::now();
    let mut warmed = 0u64;
    while warmed < settings.warmup_iterations {
        let n = (settings.warmup_iterations - warmed).min(settings.check_interval as u64);
        batch.extend((0..n).map(|_| Box::pin(prepare())));
        for call in batch.drain(..) {
            call.await?;
        }
        warmed += n;
    }
    let warmup_wall = warmup_start.elapsed();
    warmed_up();

    let mut iterations = 0u64;
    let mut cpu = Duration::ZERO;
    let mut wall = Duration::ZERO;
    loop {
        batch.extend((0..settings.check_interval).map(|_| Box::pin(prepare())));

        let wall_before = Instant::now();
        let cpu_before = process_cpu_time();
        for call in batch.iter_mut() {
            call.as_mut().await?;
        }
        cpu += process_cpu_time() - cpu_before;
        wall += wall_before.elapsed();
        // Exclude box deallocation from the measured window, as with allocation.
        batch.clear();
        iterations += settings.check_interval as u64;

        let reached = iterations >= settings.min_iterations
            || (!settings.min_cpu.is_zero() && cpu >= settings.min_cpu);
        if reached && cpu >= settings.min_measure_cpu {
            break;
        }
    }

    Ok(Measurement {
        iterations,
        cpu,
        wall,
        warmup_iterations: warmed,
        warmup_wall,
    })
}

/// `exp(mean(ln x))`. Zero for no values.
pub fn geometric_mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    (values.iter().map(|value| value.ln()).sum::<f64>() / values.len() as f64).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(min_iterations: u64, min_cpu: Duration, floor: Duration) -> Settings {
        Settings {
            warmup_iterations: 250,
            min_iterations,
            min_cpu,
            min_measure_cpu: floor,
            check_interval: 100,
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// Serialize tests that read the process-wide CPU clock.
    static CLOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn alone() -> std::sync::MutexGuard<'static, ()> {
        CLOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn stops_at_the_iteration_count_and_counts_every_call() {
        let _alone = alone();
        let prepared = std::cell::Cell::new(0u64);
        let prepared_in_warmup = std::cell::Cell::new(0u64);
        let m = block_on(run(
            &settings(1_000, Duration::from_secs(5), Duration::ZERO),
            || {
                prepared.set(prepared.get() + 1);
                async { Ok(()) }
            },
            || prepared_in_warmup.set(prepared.get()),
        ))
        .unwrap();
        assert_eq!(m.iterations, 1_000);
        assert_eq!(m.warmup_iterations, 250);
        assert_eq!(prepared.get(), 1_250);
        assert_eq!(prepared_in_warmup.get(), 250);
    }

    #[test]
    fn stops_at_the_cpu_time_when_calls_are_slow() {
        let _alone = alone();
        let m = block_on(run(
            &settings(u64::MAX, Duration::from_millis(50), Duration::ZERO),
            || async {
                let start = process_cpu_time();
                while process_cpu_time() - start < Duration::from_micros(200) {}
                Ok(())
            },
            || {},
        ))
        .unwrap();
        assert!(m.cpu >= Duration::from_millis(50));
        assert!(m.iterations < 1_000, "{}", m.iterations);
        assert!(
            (0.8..=1.2).contains(&m.cpu_wall_ratio()),
            "{}",
            m.cpu_wall_ratio()
        );
    }

    #[test]
    fn the_floor_keeps_a_fast_case_running() {
        let _alone = alone();
        let m = block_on(run(
            &settings(100, Duration::from_secs(5), Duration::from_millis(20)),
            || async { Ok(()) },
            || {},
        ))
        .unwrap();
        assert!(m.iterations > 100);
        assert!(m.cpu >= Duration::from_millis(20));
    }

    #[test]
    fn building_the_input_is_not_measured() {
        let _alone = alone();
        let m = block_on(run(
            &settings(200, Duration::ZERO, Duration::ZERO),
            || {
                let start = process_cpu_time();
                while process_cpu_time() - start < Duration::from_micros(100) {}
                async { Ok(()) }
            },
            || {},
        ))
        .unwrap();
        assert_eq!(m.iterations, 200);
        assert!(m.cpu < Duration::from_millis(10), "{:?}", m.cpu);
    }

    #[test]
    fn a_failing_call_fails_the_case() {
        let _alone = alone();
        let result = block_on(run(
            &settings(100, Duration::ZERO, Duration::ZERO),
            || async { Err(BoxError::from("boom")) },
            || {},
        ));
        assert_eq!(result.unwrap_err().to_string(), "boom");
    }

    #[test]
    fn geometric_mean_is_computed_in_log_space() {
        assert_eq!(geometric_mean(&[]), 0.0);
        assert!((geometric_mean(&[15_000.0, 150.0]) - 1_500.0).abs() < 1e-6);
        assert!((geometric_mean(&[1e300, 1e300]) - 1e300).abs() / 1e300 < 1e-12);
    }

    #[test]
    fn stop_condition_reads_like_the_other_sdks() {
        assert_eq!(
            settings(50_000, Duration::from_secs(5), Duration::from_secs(1)).stop_condition(),
            "min 50000 iterations OR 5 seconds CPU time (first met wins) and at least 1 second(s) of CPU time"
        );
    }
}
