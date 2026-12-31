/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Collect host, CPU, and build metadata.

use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

fn command(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Return the IMDSv2 instance type, or `unknown` outside EC2.
///
/// Use `curl` to keep another HTTP client out of the harness.
pub fn instance_type(given: Option<&str>) -> String {
    if let Some(given) = given {
        return given.to_owned();
    }
    let imds = "http://169.254.169.254/latest";
    let token = command(
        "curl",
        &[
            "-sf",
            "-m",
            "1",
            "-X",
            "PUT",
            "-H",
            "X-aws-ec2-metadata-token-ttl-seconds: 60",
            &format!("{imds}/api/token"),
        ],
    );
    token
        .and_then(|token| {
            command(
                "curl",
                &[
                    "-sf",
                    "-m",
                    "1",
                    "-H",
                    &format!("X-aws-ec2-metadata-token: {token}"),
                    &format!("{imds}/meta-data/instance-type"),
                ],
            )
        })
        .filter(|instance| !instance.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn cpu_model() -> Option<String> {
    let cpuinfo = read("/proc/cpuinfo")?;
    cpuinfo
        .lines()
        .find(|line| line.starts_with("model name") || line.starts_with("CPU part"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, value)| value.trim().to_owned())
}

fn os_name() -> Option<String> {
    let release = read("/etc/os-release")?;
    release
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|name| name.trim_matches('"').to_owned())
}

/// Return AWS environment variables that can change client behavior.
pub fn aws_environment_variables() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| name.starts_with("AWS_"))
        .collect();
    names.sort();
    names
}

pub fn capture(
    instance: &str,
    flavor: &str,
    worker_threads: usize,
    server_cpu: Option<Duration>,
) -> Value {
    let arch = std::env::consts::ARCH;
    let crates: Vec<Value> = env!("OCS_CRATE_VERSIONS")
        .split(',')
        .filter_map(|entry| entry.split_once(' '))
        .map(|(name, version)| json!([name, version]))
        .collect();
    json!({
        "instance": instance,
        "os": format!("{arch}-linux {}", os_name().unwrap_or_else(|| "unknown".into())),
        "arch": arch,
        "kernel": command("uname", &["-r"]),
        "cpu_model": cpu_model(),
        "available_processors": std::thread::available_parallelism().map(usize::from).unwrap_or(0),
        "cpu_governor": read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
        "intel_no_turbo": read("/sys/devices/system/cpu/intel_pstate/no_turbo"),
        "rustc": env!("OCS_RUSTC_VERSION"),
        "tokio_runtime": { "flavor": flavor, "worker_threads": worker_threads },
        "allocator": "jemalloc",
        "build": {
            "commit": env!("OCS_COMMIT"),
            "harness_commit": env!("OCS_HARNESS_COMMIT"),
            "harness_dirty": env!("OCS_HARNESS_DIRTY"),
            "harness_hash": env!("OCS_HARNESS_HASH"),
            "branch": env!("OCS_BRANCH"),
            "commit_date": env!("OCS_COMMIT_DATE"),
            "dirty": env!("OCS_DIRTY"),
            "profile": env!("OCS_PROFILE"),
            "opt_level": env!("OCS_OPT_LEVEL"),
            "lto": env!("OCS_LTO"),
            "codegen_units": env!("OCS_CODEGEN_UNITS"),
            "rustflags": env!("OCS_RUSTFLAGS"),
            "serde": env!("OCS_SERDE"),
            "endpoint_resolver": env!("OCS_ENDPOINT_RESOLVER"),
            "debug_assertions": cfg!(debug_assertions),
            "dial9_feature": cfg!(feature = "dial9"),
            "tokio_unstable": cfg!(tokio_unstable),
        },
        "crates": crates,
        "aws_environment_variables": aws_environment_variables(),
        "fixture_server_cpu_seconds": server_cpu.map(|cpu| cpu.as_secs_f64()),
    })
}
