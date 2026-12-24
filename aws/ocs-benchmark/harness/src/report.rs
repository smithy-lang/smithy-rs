/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Write the run JSON file and print its summary.
//!
//! The cross-SDK format contains `metadata`, `benchmarks`, and `summary`.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::cases::{CaseMeta, Protocol};
use crate::measure::{geometric_mean, Measurement};

pub const SCHEMA: &str = "smithy-rs/e2e-ops-cpusec/1";
pub const METRIC: &str = "ops_per_cpu_second";
pub const MEASUREMENT: &str = "clock_gettime(CLOCK_PROCESS_CPUTIME_ID): user + system CPU time of all threads, the \
     quantity getrusage(RUSAGE_SELF) reports, read around each batch of calls; inputs are built between batches";

pub fn benchmark(case: &CaseMeta, m: &Measurement) -> Value {
    json!({
        "id": case.id,
        "protocol": case.protocol.summary_name(),
        "operation": case.operation,
        "source": case.source.label(),
        "workload_fingerprint": case.fingerprint,
        "iterations": m.iterations,
        "ops_per_cpu_sec": round(m.ops_per_cpu_sec(), 2),
        "ops_per_wall_sec": round(m.ops_per_wall_sec(), 2),
        "cpu_seconds": round(m.cpu.as_secs_f64(), 6),
        "wall_seconds": round(m.wall.as_secs_f64(), 6),
        "cpu_wall_ratio": round(m.cpu_wall_ratio(), 4),
        "warmup": {
            "iterations": m.warmup_iterations,
            "wall_seconds": round(m.warmup_wall.as_secs_f64(), 3),
        },
        "response_body_bytes": case.response_body.len(),
    })
}

pub fn summary(benchmarks: &[Value]) -> Value {
    let ops = |benchmark: &Value| benchmark["ops_per_cpu_sec"].as_f64().unwrap_or(0.0);
    let mut protocols = Map::new();
    for protocol in Protocol::ALL {
        let values: Vec<f64> = benchmarks
            .iter()
            .filter(|benchmark| benchmark["protocol"] == protocol.summary_name())
            .map(ops)
            .collect();
        if !values.is_empty() {
            protocols.insert(
                protocol.summary_name().to_owned(),
                json!({ "ops_per_cpu_sec": round(geometric_mean(&values), 2), "benchmark_count": values.len() }),
            );
        }
    }
    let all: Vec<f64> = benchmarks.iter().map(ops).collect();
    let ratios: Vec<f64> = benchmarks
        .iter()
        .map(|benchmark| benchmark["cpu_wall_ratio"].as_f64().unwrap_or(0.0))
        .collect();
    let count = ratios.len().max(1) as f64;
    json!({
        "protocols": protocols,
        "overall": {
            "ops_per_cpu_sec": round(geometric_mean(&all), 2),
            "benchmark_count": all.len(),
            "aggregation": "geometric_mean",
        },
        "cpu_wall_ratio": {
            "min": round(ratios.iter().copied().fold(f64::INFINITY, f64::min).min(f64::MAX), 4),
            "max": round(ratios.iter().copied().fold(0.0, f64::max), 4),
            "mean": round(ratios.iter().sum::<f64>() / count, 4),
        },
    })
}

pub fn write(report: &Value, path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(report).expect("a JSON value serializes");
    text.push('\n');
    std::fs::write(path, text)
}

pub fn print_summary(report: &Value, output: &Path) {
    let metadata = &report["metadata"];
    let summary = &report["summary"];
    let text = |value: &Value| value.as_str().unwrap_or("unknown").to_owned();
    println!();
    println!(
        "smithy-rs e2e ops/CPU-sec: {} benchmarks, mode {}, on {}, {}, tokio {} runtime",
        metadata["benchmark_count"],
        text(&metadata["mode"]),
        text(&metadata["instance"]),
        text(&metadata["environment"]["rustc"]),
        text(&metadata["environment"]["tokio_runtime"]["flavor"]),
    );
    println!(
        "commit {}{}, stop: {}",
        text(&metadata["commit"]),
        if metadata["environment"]["build"]["dirty"] == "true" {
            " (with local changes)"
        } else {
            ""
        },
        text(&metadata["stop_condition"]),
    );
    if !metadata["telemetry"].is_null() {
        println!(
            "TRACED RUN (dial9): these numbers include the cost of recording; do not report them"
        );
    }
    println!();
    println!("{:<20} {:>14} {:>5}", "Protocol", "ops/CPU-sec", "n");
    for protocol in Protocol::ALL {
        let entry = &summary["protocols"][protocol.summary_name()];
        if !entry.is_null() {
            println!(
                "{:<20} {:>14} {:>5}",
                protocol.summary_name(),
                thousands(entry["ops_per_cpu_sec"].as_f64().unwrap_or(0.0)),
                entry["benchmark_count"]
            );
        }
    }
    println!(
        "{:<20} {:>14} {:>5}",
        "Overall (geomean)",
        thousands(
            summary["overall"]["ops_per_cpu_sec"]
                .as_f64()
                .unwrap_or(0.0)
        ),
        summary["overall"]["benchmark_count"]
    );
    let ratio = &summary["cpu_wall_ratio"];
    println!();
    println!(
        "CPU/wall ratio: mean {:.3} (min {:.3}, max {:.3}); expect 0.95-1.05 in stub mode on a quiet host; https mode waits on the server and runs lower",
        ratio["mean"].as_f64().unwrap_or(0.0),
        ratio["min"].as_f64().unwrap_or(0.0),
        ratio["max"].as_f64().unwrap_or(0.0)
    );
    println!(
        "Results: {}",
        std::path::absolute(output)
            .unwrap_or_else(|_| output.to_owned())
            .display()
    );
}

pub fn round(value: f64, decimals: i32) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let scale = 10f64.powi(decimals);
    (value * scale).round() / scale
}

/// Format a rounded value with thousands separators.
pub fn thousands(value: f64) -> String {
    let digits = format!("{}", value.round() as i64);
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 && digit != '-' && !out.ends_with('-') {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(protocol: &str, ops: f64, ratio: f64) -> Value {
        json!({ "protocol": protocol, "ops_per_cpu_sec": ops, "cpu_wall_ratio": ratio })
    }

    #[test]
    fn summary_takes_geometric_means_per_protocol_and_overall() {
        let summary = summary(&[
            entry("AwsJson10", 15_000.0, 1.0),
            entry("AwsJson10", 150.0, 1.2),
            entry("RestXml", 1_500.0, 0.9),
        ]);
        assert_eq!(summary["protocols"]["AwsJson10"]["ops_per_cpu_sec"], 1500.0);
        assert_eq!(summary["protocols"]["AwsJson10"]["benchmark_count"], 2);
        assert_eq!(summary["protocols"]["RestXml"]["ops_per_cpu_sec"], 1500.0);
        assert!(summary["protocols"]["AwsQuery"].is_null());
        assert_eq!(summary["overall"]["ops_per_cpu_sec"], 1500.0);
        assert_eq!(summary["overall"]["benchmark_count"], 3);
        assert_eq!(summary["cpu_wall_ratio"]["min"], 0.9);
        assert_eq!(summary["cpu_wall_ratio"]["max"], 1.2);
    }

    #[test]
    fn numbers_are_grouped_by_thousands() {
        assert_eq!(thousands(0.4), "0");
        assert_eq!(thousands(999.5), "1,000");
        assert_eq!(thousands(1_234_567.8), "1,234,568");
        assert_eq!(thousands(123_456.0), "123,456");
    }

    #[test]
    fn rounding_drops_what_is_not_a_number() {
        assert_eq!(round(1.23456, 2), 1.23);
        assert_eq!(round(f64::NAN, 2), 0.0);
        assert_eq!(round(f64::INFINITY, 2), 0.0);
    }
}
