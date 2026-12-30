/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Measure complete client calls per process CPU-second.
//!
//! See `README.md` next to this crate's parent directory.

mod cases;
mod environment;
mod measure;
mod report;
mod target;
mod telemetry;
mod tls;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_credential_types::provider::SharedCredentialsProvider;
use aws_credential_types::Credentials;
use aws_smithy_runtime_api::client::behavior_version::BehaviorVersion;
use aws_types::region::Region;
use aws_types::SdkConfig;
use clap::{Parser, ValueEnum};
use serde_json::{json, Value};

use crate::cases::{CaseMeta, Clients, Protocol, RunContext};
use crate::measure::Settings;
use crate::target::{FixtureServer, Target, SERVER_PROGRAM};
use crate::telemetry::{BenchRuntime, Flavor, RuntimeOptions};

/// Use jemalloc for all harness allocations.
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

const REGION: &str = "us-east-1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum Mode {
    /// Use an in-process HTTP client. This mode uses no sockets.
    Stub,
    /// Send calls through the default HTTPS client to the loopback fixture server.
    Https,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum RuntimeFlavor {
    /// Use one Tokio worker per CPU with work stealing.
    MultiThread,
    /// Run calls and I/O on one thread.
    CurrentThread,
}

/// Measure complete AWS SDK for Rust client calls in operations per process CPU-second.
///
/// Each call includes serialization, endpoint resolution, SigV4 signing, retries, interceptors, and deserialization.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Options {
    /// Select the request transport.
    #[arg(long, value_enum, default_value = "stub")]
    mode: Mode,

    /// Select protocols. Use a comma-separated list: awsJson1_0, rpcv2Cbor, awsQuery, restJson1, restXml. Default: all.
    #[arg(long, value_delimiter = ',', value_parser = Protocol::parse)]
    protocol: Vec<Protocol>,

    /// Select benchmark IDs by comma-separated, case-insensitive substrings.
    #[arg(long, value_delimiter = ',')]
    filter: Vec<String>,

    /// Also run tagged model cases outside the 71 cross-SDK cases.
    #[arg(long)]
    all_model_cases: bool,

    /// List the selected benchmark ids and exit.
    #[arg(long)]
    list: bool,

    /// Set the results file. Default: ocs-<mode>-<unix time>.json in the current directory.
    #[arg(long)]
    output: Option<PathBuf>,

    /// Set the instance type in the results. Default: query IMDSv2.
    #[arg(long)]
    instance_type: Option<String>,

    /// Record free text in the results.
    #[arg(long)]
    notes: Option<String>,

    /// Set the calls to discard before each measurement.
    #[arg(long, default_value_t = 1_000)]
    warmup_iterations: u64,

    /// Stop a measurement after this many calls.
    #[arg(long, default_value_t = 50_000)]
    min_iterations: u64,

    /// Also stop after this many CPU seconds, whichever condition occurs first. Use 0 to disable this stop.
    #[arg(long, default_value_t = 5.0)]
    min_cpu_seconds: f64,

    /// Require at least this many CPU seconds before a measurement stops.
    #[arg(long, default_value_t = 1.0)]
    min_measure_cpu_seconds: f64,

    /// Select the Tokio runtime for the calls.
    #[arg(long, value_enum, default_value = "multi-thread")]
    runtime: RuntimeFlavor,

    /// Set worker threads for the multi-thread runtime. Default: one per CPU.
    #[arg(long)]
    worker_threads: Option<usize>,

    /// In https mode, start this fixture server. Default: ocs-fixture-server next to this binary.
    #[arg(long, conflicts_with_all = ["fixture_server", "fixture_control"])]
    fixture_server_bin: Option<PathBuf>,

    /// In https mode, use this running fixture server. Example: 127.0.0.1:18443.
    #[arg(long, requires = "fixture_control")]
    fixture_server: Option<SocketAddr>,

    /// In https mode, use this fixture server control address. Example: 127.0.0.1:18080.
    #[arg(long, requires = "fixture_server")]
    fixture_control: Option<SocketAddr>,

    /// Record a dial9 trace in this directory. The build must use `--features dial9`.
    ///
    /// Trace recording adds CPU cost, so traced numbers are diagnostic only.
    #[arg(long)]
    dial9_trace_dir: Option<PathBuf>,

    /// Set the maximum dial9 trace size on disk, in MiB.
    #[arg(long, default_value_t = 4096)]
    dial9_max_disk_mb: u64,
}

impl Options {
    fn settings(&self) -> Result<Settings, String> {
        for (flag, value) in [
            ("--min-cpu-seconds", self.min_cpu_seconds),
            ("--min-measure-cpu-seconds", self.min_measure_cpu_seconds),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("{flag} must be finite and not negative"));
            }
        }
        if self.min_iterations == 0 {
            return Err("--min-iterations must be positive".into());
        }
        Ok(Settings {
            warmup_iterations: self.warmup_iterations,
            min_iterations: self.min_iterations,
            min_cpu: Duration::from_secs_f64(self.min_cpu_seconds),
            min_measure_cpu: Duration::from_secs_f64(self.min_measure_cpu_seconds),
            check_interval: 100,
        })
    }

    fn target(&self) -> Result<Target, BoxError> {
        match self.mode {
            Mode::Stub => Ok(Target::stub()),
            Mode::Https => match (self.fixture_server, self.fixture_control) {
                (Some(data), Some(control)) => {
                    Target::https(FixtureServer::Running { data, control })
                }
                _ => {
                    let program = match &self.fixture_server_bin {
                        Some(program) => program.clone(),
                        None => std::env::current_exe()?.with_file_name(SERVER_PROGRAM),
                    };
                    Target::https(FixtureServer::Spawn { program: &program })
                }
            },
        }
    }
}

fn main() -> ExitCode {
    let options = Options::parse();
    match run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(options: Options) -> Result<(), BoxError> {
    let settings = options.settings()?;
    let selected = cases::select(
        cases::all_cases()?,
        options.all_model_cases,
        &options.protocol,
        &options.filter,
    );
    if options.list {
        selected.iter().for_each(|case| println!("{}", case.id));
        println!("{} benchmark(s)", selected.len());
        return Ok(());
    }
    if selected.is_empty() {
        return Err("no benchmarks match the given --protocol / --filter".into());
    }
    if cfg!(debug_assertions) {
        eprintln!("warning: this is a debug build; build with --release to measure");
    }
    let aws_variables = environment::aws_environment_variables();
    if !aws_variables.is_empty() {
        eprintln!(
            "warning: AWS environment variables are set and may change what the clients do: {}",
            aws_variables.join(", ")
        );
    }

    let started = SystemTime::now();
    let started_at = Instant::now();
    let instance = environment::instance_type(options.instance_type.as_deref());
    let target = options.target()?;
    eprintln!("transport: {}", target.description());

    let flavor = match options.runtime {
        RuntimeFlavor::MultiThread => Flavor::MultiThread,
        RuntimeFlavor::CurrentThread => Flavor::CurrentThread,
    };
    let runtime = BenchRuntime::build(&RuntimeOptions {
        flavor,
        worker_threads: options.worker_threads,
        dial9_trace_dir: options.dial9_trace_dir.clone(),
        dial9_max_disk_mb: options.dial9_max_disk_mb,
        trace_metadata: vec![
            ("service".to_owned(), "ocs-benchmark".to_owned()),
            ("ocs.mode".to_owned(), target.mode().to_owned()),
            ("ocs.commit".to_owned(), env!("OCS_COMMIT").to_owned()),
            ("ocs.instance".to_owned(), instance.clone()),
        ],
    })?;

    let mode = target.mode();
    let transport = target.description();
    let http_mock = target.http_mock();
    let endpoint = target
        .endpoint()
        .unwrap_or("resolved on every call from the service's endpoint rules and the region")
        .to_owned();
    let context = RunContext {
        target,
        settings,
        telemetry: runtime.telemetry(),
    };

    let total = selected.len();
    let outcome = runtime.run(async move {
        // Build one client per protocol on the measured runtime.
        let mut config = SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new(REGION))
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "AKIDEXAMPLE",
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
                None,
                None,
                "ocs-benchmark",
            )))
            .http_client(context.target.http_client());
        if let Some(endpoint) = context.target.endpoint() {
            config = config.endpoint_url(endpoint);
        }
        let clients = Clients::new(&config.build());

        let server_cpu_before = context.target.server_cpu_seconds();
        let mut benchmarks = Vec::with_capacity(total);
        for (index, case) in selected.iter().enumerate() {
            eprint!("[{}/{}] {} ... ", index + 1, total, case.id);
            match clients.run(&context, case).await {
                Ok(m) => {
                    eprintln!(
                        "{} ops/CPU-sec  ({} iterations, {:.2} s CPU, cpu/wall {:.2}, warmup {} in {:.1} s)",
                        report::thousands(m.ops_per_cpu_sec()),
                        report::thousands(m.iterations as f64),
                        m.cpu.as_secs_f64(),
                        m.cpu_wall_ratio(),
                        report::thousands(m.warmup_iterations as f64),
                        m.warmup_wall.as_secs_f64(),
                    );
                    benchmarks.push(report::benchmark(case, &m));
                }
                Err(err) => {
                    eprintln!("FAILED");
                    return Err(failure(case, err));
                }
            }
        }
        let server_cpu = match (server_cpu_before, context.target.server_cpu_seconds()) {
            (Some(before), Some(after)) => Some(Duration::from_secs_f64((after - before).max(0.0))),
            _ => None,
        };
        // Drop clients before the target because they can hold target connections.
        drop(clients);
        drop(context);
        Ok((benchmarks, server_cpu))
    });
    let (benchmarks, server_cpu) = match outcome {
        Ok(measured) => measured,
        Err(err) => {
            // Keep the complete trace when a run fails.
            runtime.shutdown();
            return Err(err);
        }
    };

    let finished = SystemTime::now();
    let telemetry = runtime.telemetry_metadata();
    let environment = environment::capture(
        &instance,
        runtime.flavor().label(),
        runtime.worker_threads(),
        server_cpu,
    );
    runtime.shutdown();

    let mut metadata = json!({
        "lang": "Rust",
        "sdk": "aws-sdk-rust (smithy-rs)",
        "client": "async, awaited one call at a time",
        "metric": report::METRIC,
        "measurement": report::MEASUREMENT,
        "stop_condition": settings.stop_condition(),
        "min_iterations": settings.min_iterations,
        "min_cpu_seconds": settings.min_cpu.as_secs_f64(),
        "min_measure_cpu_seconds": settings.min_measure_cpu.as_secs_f64(),
        "check_interval": settings.check_interval,
        "warmup_iterations": settings.warmup_iterations,
        "mode": mode,
        "transport": transport,
        "http_mock": http_mock,
        "endpoint": endpoint,
        "region": REGION,
        "behavior_version": format!("{:?}", BehaviorVersion::latest()),
        "instance": instance,
        "commit": env!("OCS_COMMIT"),
        "branch": env!("OCS_BRANCH"),
        "software": software(),
        "os": environment["os"],
    });
    let fields = metadata.as_object_mut().expect("an object");
    if let Some(notes) = &options.notes {
        fields.insert("notes".into(), json!(notes));
    }
    if let Some(telemetry) = telemetry {
        fields.insert("telemetry".into(), telemetry);
    }
    fields.insert("run_started_utc".into(), json!(utc(started)));
    fields.insert("run_finished_utc".into(), json!(utc(finished)));
    fields.insert(
        "run_duration_seconds".into(),
        json!(report::round(started_at.elapsed().as_secs_f64(), 3)),
    );
    fields.insert("benchmark_count".into(), json!(benchmarks.len()));
    fields.insert("environment".into(), environment);

    let summary = report::summary(&benchmarks);
    let report = json!({ "schema": report::SCHEMA, "metadata": metadata, "benchmarks": benchmarks, "summary": summary });
    let output = options.output.clone().unwrap_or_else(|| {
        let seconds = started
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_secs())
            .unwrap_or(0);
        PathBuf::from(format!("ocs-{mode}-{seconds}.json"))
    });
    report::write(&report, &output)
        .map_err(|err| format!("could not write {}: {err}", output.display()))?;
    report::print_summary(&report, &output);
    Ok(())
}

/// Convert a case failure into a run failure. The harness does not write partial reports.
fn failure(case: &CaseMeta, err: BoxError) -> BoxError {
    format!(
        "benchmark {} failed, and a benchmark that fails fails the run: {err}",
        case.id
    )
    .into()
}

fn software() -> Value {
    let mut software = vec![
        json!(["rustc", env!("OCS_RUSTC_VERSION")]),
        json!(["smithy-rs", env!("OCS_COMMIT")]),
    ];
    software.extend(
        env!("OCS_CRATE_VERSIONS")
            .split(',')
            .filter_map(|entry| entry.split_once(' '))
            .map(|(name, version)| json!([name, version])),
    );
    Value::Array(software)
}

/// `2026-12-24T01:02:03Z`, without a date library.
fn utc(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0) as i64;
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formats_known_instants() {
        assert_eq!(utc(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(1_798_074_123)),
            "2026-12-24T01:02:03Z"
        );
    }

    #[test]
    fn options_are_well_formed() {
        use clap::CommandFactory;
        Options::command().debug_assert();
    }

    #[test]
    fn https_needs_a_fixture_server() {
        let options = Options::parse_from([
            "ocs-benchmark",
            "--mode",
            "https",
            "--fixture-server-bin",
            "/nonexistent/ocs-fixture-server",
        ]);
        let err = options.target().err().expect("there is no such program");
        assert!(err
            .to_string()
            .contains("could not start the fixture server"));
        assert!(
            Options::try_parse_from(["ocs-benchmark", "--fixture-server", "127.0.0.1:1"]).is_err()
        );
    }

    #[test]
    fn settings_default_to_the_cross_sdk_rule() {
        let settings = Options::parse_from(["ocs-benchmark"]).settings().unwrap();
        assert_eq!(settings.min_iterations, 50_000);
        assert_eq!(settings.min_cpu, Duration::from_secs(5));
        assert_eq!(settings.check_interval, 100);
        assert!(
            Options::parse_from(["ocs-benchmark", "--min-cpu-seconds=-1"])
                .settings()
                .is_err()
        );
    }
}
