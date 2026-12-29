/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Run benchmark calls on Tokio and optionally record a dial9 trace.
//!
//! With the `dial9` feature and `--dial9-trace-dir`, the trace records runtime events,
//! CPU samples, and case markers. Recording adds CPU cost, so traced results are diagnostic only.

use std::future::Future;
use std::path::PathBuf;

use serde_json::{json, Value};
use tokio::runtime::{Builder, Runtime};

use crate::BoxError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Flavor {
    MultiThread,
    CurrentThread,
}

impl Flavor {
    pub fn label(self) -> &'static str {
        match self {
            Flavor::MultiThread => "multi-thread",
            Flavor::CurrentThread => "current-thread",
        }
    }
}

pub struct RuntimeOptions {
    pub flavor: Flavor,
    /// Worker threads for a multi-thread runtime. `None` uses Tokio's one-per-CPU default.
    pub worker_threads: Option<usize>,
    /// Dial9 trace directory. `None` disables tracing.
    pub dial9_trace_dir: Option<PathBuf>,
    /// Maximum trace data to keep on disk.
    #[cfg_attr(not(feature = "dial9"), allow(dead_code))]
    pub dial9_max_disk_mb: u64,
    /// Metadata for each trace segment.
    #[cfg_attr(not(feature = "dial9"), allow(dead_code))]
    pub trace_metadata: Vec<(String, String)>,
}

/// Benchmark runtime and its optional recorder.
pub struct BenchRuntime {
    runtime: Runtime,
    flavor: Flavor,
    worker_threads: usize,
    #[cfg(feature = "dial9")]
    recorder: Option<dial9::Recorder>,
    trace_dir: Option<PathBuf>,
}

fn tokio_builder(options: &RuntimeOptions) -> Builder {
    let mut builder = match options.flavor {
        Flavor::MultiThread => Builder::new_multi_thread(),
        Flavor::CurrentThread => Builder::new_current_thread(),
    };
    builder.enable_all();
    if let (Flavor::MultiThread, Some(workers)) = (options.flavor, options.worker_threads) {
        builder.worker_threads(workers);
    }
    builder
}

impl BenchRuntime {
    pub fn build(options: &RuntimeOptions) -> Result<Self, BoxError> {
        let worker_threads = match options.flavor {
            Flavor::CurrentThread => 1,
            Flavor::MultiThread => options.worker_threads.unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(usize::from)
                    .unwrap_or(1)
            }),
        };
        #[cfg(feature = "dial9")]
        if let Some(dir) = &options.dial9_trace_dir {
            let (recorder, runtime) = traced::attach(options, dir)?;
            return Ok(Self {
                runtime,
                flavor: options.flavor,
                worker_threads,
                recorder: Some(recorder),
                trace_dir: Some(dir.clone()),
            });
        }
        #[cfg(not(feature = "dial9"))]
        if options.dial9_trace_dir.is_some() {
            return Err("--dial9-trace-dir needs a harness built with `--features dial9`".into());
        }
        Ok(Self {
            runtime: tokio_builder(options).build()?,
            flavor: options.flavor,
            worker_threads,
            #[cfg(feature = "dial9")]
            recorder: None,
            trace_dir: None,
        })
    }

    pub fn flavor(&self) -> Flavor {
        self.flavor
    }

    pub fn worker_threads(&self) -> usize {
        self.worker_threads
    }

    /// Return trace metadata, or `None` when tracing is disabled.
    pub fn telemetry_metadata(&self) -> Option<Value> {
        let dir = self.trace_dir.as_ref()?;
        Some(json!({
            "tool": "dial9",
            "trace_dir": dir.display().to_string(),
            "tokio_unstable": cfg!(tokio_unstable),
            "note": "traced run: recording costs CPU, so do not report or compare these numbers",
        }))
    }

    /// Return the handle that records case markers.
    pub fn telemetry(&self) -> Telemetry {
        Telemetry {
            #[cfg(feature = "dial9")]
            handle: self
                .recorder
                .as_ref()
                .map(|recorder| recorder.handle().clone()),
        }
    }

    /// Run `future` as a runtime task and wait for it.
    ///
    /// On a multi-thread runtime, calls and connection tasks share the scheduler.
    /// Dial9 cannot trace polls that occur outside a task.
    pub fn run<F>(&self, future: F) -> F::Output
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        #[cfg(feature = "dial9")]
        if self.recorder.is_some() {
            return dial9::block_on(&self.runtime, future);
        }
        let task = self.runtime.spawn(future);
        match self.runtime.block_on(task) {
            Ok(output) => output,
            Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
            Err(err) => panic!("the benchmark task was cancelled: {err}"),
        }
    }

    /// Stop the runtime, then flush the trace.
    pub fn shutdown(self) {
        drop(self.runtime);
        #[cfg(feature = "dial9")]
        if let Some(recorder) = self.recorder {
            recorder.graceful_shutdown(std::time::Duration::from_secs(30));
        }
    }
}

/// Record case markers when tracing is enabled.
#[derive(Clone)]
pub struct Telemetry {
    #[cfg(feature = "dial9")]
    handle: Option<dial9::Dial9Handle>,
}

impl Telemetry {
    /// Mark the start of a case. Dropping the span marks its end.
    pub fn case(&self, id: &'static str) -> CaseSpan {
        #[cfg(feature = "dial9")]
        if let Some(handle) = &self.handle {
            handle.record_event(traced::CaseStarted {
                timestamp_ns: dial9::core::clock_monotonic_ns(),
                case: id.to_owned(),
            });
        }
        CaseSpan {
            #[cfg(feature = "dial9")]
            handle: self.handle.clone(),
            id,
        }
    }
}

pub struct CaseSpan {
    #[cfg(feature = "dial9")]
    handle: Option<dial9::Dial9Handle>,
    #[cfg_attr(not(feature = "dial9"), allow(dead_code))]
    id: &'static str,
}

impl CaseSpan {
    /// Mark the end of warmup and the start of measurement.
    pub fn measuring(&self) {
        #[cfg(feature = "dial9")]
        if let Some(handle) = &self.handle {
            handle.record_event(traced::MeasurementStarted {
                timestamp_ns: dial9::core::clock_monotonic_ns(),
                case: self.id.to_owned(),
            });
        }
    }
}

impl Drop for CaseSpan {
    fn drop(&mut self) {
        #[cfg(feature = "dial9")]
        if let Some(handle) = &self.handle {
            handle.record_event(traced::CaseFinished {
                timestamp_ns: dial9::core::clock_monotonic_ns(),
                case: self.id.to_owned(),
            });
        }
    }
}

#[cfg(feature = "dial9")]
mod traced {
    use std::path::Path;

    use dial9::cpu::{CpuProfilingConfig, SchedEventConfig};
    use dial9::format::TraceEvent;
    use dial9::{Dial9HandleTokioExt, DiskBuffer, Recorder, RecorderPerfExt, TokioAttachOptions};
    use tokio::runtime::Runtime;

    use super::{tokio_builder, RuntimeOptions};
    use crate::BoxError;

    /// A benchmark case started its warmup.
    #[derive(TraceEvent)]
    pub(super) struct CaseStarted {
        #[traceevent(timestamp)]
        pub(super) timestamp_ns: u64,
        pub(super) case: String,
    }

    /// A benchmark case started its measured phase.
    ///
    /// The trace includes input construction between batches. The benchmark CPU clock excludes it.
    #[derive(TraceEvent)]
    pub(super) struct MeasurementStarted {
        #[traceevent(timestamp)]
        pub(super) timestamp_ns: u64,
        pub(super) case: String,
    }

    /// A benchmark case finished.
    #[derive(TraceEvent)]
    pub(super) struct CaseFinished {
        #[traceevent(timestamp)]
        pub(super) timestamp_ns: u64,
        pub(super) case: String,
    }

    pub(super) fn attach(
        options: &RuntimeOptions,
        dir: &Path,
    ) -> Result<(Recorder, Runtime), BoxError> {
        std::fs::create_dir_all(dir)?;
        let writer = DiskBuffer::builder()
            .base_path(dir)
            .max_total_size(options.dial9_max_disk_mb * 1024 * 1024)
            .build()?;
        // Recover callers of leaf functions on 64-bit Arm. On x86-64, use `-C force-frame-pointers=yes`.
        let mut builder = dial9::recorder(writer)
            .segment_metadata(options.trace_metadata.iter().cloned())
            .with_cpu_profiling(CpuProfilingConfig::default().recover_leaf_callers(true));
        // Scheduler events require `perf_event_paranoid <= 1`.
        if perf_event_paranoid().is_some_and(|level| level <= 1) {
            builder =
                builder.with_sched_events(SchedEventConfig::default().recover_leaf_callers(true));
        } else {
            eprintln!(
                "dial9: kernel.perf_event_paranoid is above 1, so scheduler events are not recorded \
                 (sudo sysctl kernel.perf_event_paranoid=1)"
            );
        }
        let recorder = builder.build();
        let runtime = recorder.handle().attach_tokio_runtime(
            tokio_builder(options),
            TokioAttachOptions::builder()
                .runtime_name("ocs-benchmark")
                .task_tracking_enabled(true)
                .build(),
        )?;
        Ok((recorder, runtime))
    }

    fn perf_event_paranoid() -> Option<i32> {
        std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}
