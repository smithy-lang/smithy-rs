#!/usr/bin/env python3
#  Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
#  SPDX-License-Identifier: Apache-2.0

"""Compare baseline and current runs by using the median for each benchmark.

Each input file must contain a nonempty `benchmarks` list. Each benchmark needs `id` and `ops_per_cpu_sec`.
The report compares shared benchmark IDs. It records metadata and workload differences as warnings.
The script writes <out>.json with `metadata`, `benchmarks`, and `summary`. It also prints the summary.

    python3 aws/ocs-benchmark/scripts/compare-ocs.py \\
        --baseline runs/stub/baseline/*.json --current runs/stub/current/*.json \\
        --out results/smithy-rs/stub_m7imetal24xl_ocs_results

Do not mix stub and https runs. Compare each mode separately.
The script rejects runs recorded with dial9 tracing because trace recording uses CPU.
Each run must contain each canonical benchmark one time.
Use --allow-partial to compare a subset. This option marks the output as not a result.
"""

import argparse
import json
import math
import os
import statistics
import sys
from typing import Dict, List, Optional

SCHEMA = "smithy-rs/e2e-ops-cpusec/1"
PROTOCOL_ORDER = ["AwsJson10", "RpcV2Cbor", "AwsQuery", "RestJson1", "RestXml"]
# Use ID prefixes when a run file has no protocol labels.
ID_PREFIXES = {"awsJson1_0": "AwsJson10", "rpcv2Cbor": "RpcV2Cbor", "awsQuery": "AwsQuery",
               "restJson1": "RestJson1", "restXml": "RestXml"}
LANG_BY_MODE = {"stub": "Rust (stub)", "https": "Rust (real https)"}
COMPARED_METADATA = [
    ("transport", "transports"),
    ("stop_condition", "stop conditions"),
    ("measurement", "CPU time measurements"),
    ("min_iterations", "iteration floors"),
    ("check_interval", "check intervals"),
    ("warmup_iterations", "warmup iteration counts"),
    ("client", "client modes"),
    ("instance", "instance types"),
    ("sdk", "SDKs"),
]
COMPARED_BUILD = [
    ("rustflags", "compiler flags"),
    ("opt_level", "optimization levels"),
    ("lto", "LTO settings"),
    ("codegen_units", "codegen-units settings"),
    ("dial9_feature", "dial9 feature settings"),
    ("tokio_unstable", "tokio_unstable settings"),
    ("harness_commit", "harness commits"),
    ("harness_hash", "benchmark sources"),
]
# A run that differs from these settings is not a result, even when both sides differ in the same way.
REQUIRED_SETTINGS = [("min_iterations", 50000), ("min_cpu_seconds", 5.0), ("min_measure_cpu_seconds", 1.0),
                     ("check_interval", 100)]
MIN_WARMUP_ITERATIONS = 100
NOTABLE_CHANGE_PCT = 5
# All samples on one side must have these values.
SAME_WITHIN_SIDE_METADATA = ("commit", "stop_condition", "warmup_iterations", "instance", "sdk", "transport",
                             "behavior_version")
SAME_WITHIN_SIDE_ENVIRONMENT = ("rustc", "cpu_model", "crates", "tokio_runtime", "build", "cpu_governor",
                                "intel_no_turbo")
# Compare third-party crates on the measured path separately from SDK crates.
THIRD_PARTY_CRATES = ("tokio", "hyper", "hyper-util", "rustls", "aws-lc-rs")
SUPPORTED_INSTANCES = ("m7i.metal-24xl", "m7g.metal")
CANONICAL_IDS_FILE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                                  "harness", "canonical-benchmarks.txt")
COMPARED_ENVIRONMENT = [
    ("cpu_model", "CPUs"),
    ("rustc", "compilers"),
    ("tokio_runtime", "tokio runtimes"),
    ("allocator", "allocators"),
    ("cpu_governor", "CPU governors"),
    ("intel_no_turbo", "turbo settings"),
]


class Side:
    """Load one comparison side and combine its benchmark samples."""

    def __init__(self, label: str, paths: List[str], allow_traced: bool = False,
                 canonical: Optional[List[str]] = None):
        """Require each canonical ID one time. Use `None` to accept a partial run."""
        self.label = label
        self.canonical = canonical
        self.paths = paths
        self.warnings: List[str] = []
        runs = [self.load(p) for p in paths]
        self.metadata: dict = runs[0].get("metadata", {})
        for path, run in zip(paths, runs):
            if run.get("metadata", {}).get("telemetry"):
                message = "%s was recorded with dial9 tracing, which costs CPU" % os.path.basename(path)
                if not allow_traced:
                    fail(message + "; traced runs are not comparable (--allow-traced overrides)")
                self.warnings.append(message)
        first = os.path.basename(paths[0])
        for path, run in zip(paths[1:], runs[1:]):
            name = os.path.basename(path)
            theirs = run.get("metadata", {})
            if self.metadata.get("mode") != theirs.get("mode"):
                fail("%s samples mix modes: %s is %r, %s is %r"
                     % (label, first, self.metadata.get("mode"), name, theirs.get("mode")))
            for key in SAME_WITHIN_SIDE_METADATA:
                if self.metadata.get(key) != theirs.get(key):
                    self.warnings.append("%s samples differ in %s: %s has %r, %s has %r"
                                         % (label, key, first, self.metadata.get(key), name, theirs.get(key)))
            for key in SAME_WITHIN_SIDE_ENVIRONMENT:
                if self.environment(key) != theirs.get("environment", {}).get(key):
                    self.warnings.append("%s samples differ in %s (%s and %s)" % (label, key, first, name))
        self.order: List[str] = []
        self.samples: Dict[str, List[float]] = {}
        self.protocol: Dict[str, Optional[str]] = {}
        self.fingerprint: Dict[str, Optional[str]] = {}
        self.cpu_wall_ratios: List[float] = []
        for run in runs:
            for b in run["benchmarks"]:
                benchmark_id = b["id"]
                if benchmark_id not in self.samples:
                    self.order.append(benchmark_id)
                self.samples.setdefault(benchmark_id, []).append(float(b["ops_per_cpu_sec"]))
                self.protocol[benchmark_id] = b.get("protocol")
                seen = self.fingerprint.setdefault(benchmark_id, b.get("workload_fingerprint"))
                if seen != b.get("workload_fingerprint"):
                    fail("%s samples of %s have different workload fingerprints, so they did not measure the same thing"
                         % (label, benchmark_id))
                if "cpu_wall_ratio" in b:
                    self.cpu_wall_ratios.append(float(b["cpu_wall_ratio"]))
        counts = sorted({len(v) for v in self.samples.values()})
        if len(counts) != 1:
            self.warnings.append("%s benchmarks have between %d and %d samples; not every run covered the same cases"
                                 % (label, counts[0], counts[-1]))
        self.samples_per_benchmark = counts[-1]
        if self.samples_per_benchmark < 3:
            self.warnings.append("%s has %d sample(s) per benchmark; at least 3 are expected"
                                 % (label.capitalize(), self.samples_per_benchmark))
        build = self.build()
        if build.get("profile") not in (None, "release") or build.get("debug_assertions"):
            self.warnings.append("%s was not built with the release profile" % label.capitalize())
        for key, required in REQUIRED_SETTINGS:
            if key in self.metadata and self.metadata[key] != required:
                self.warnings.append("%s was measured with %s = %r; the rule is %r"
                                     % (label.capitalize(), key, self.metadata[key], required))
        warmup = self.metadata.get("warmup_iterations")
        if isinstance(warmup, (int, float)) and warmup < MIN_WARMUP_ITERATIONS:
            self.warnings.append("%s was measured after %r warmup iterations; the rule is at least %d"
                                 % (label.capitalize(), warmup, MIN_WARMUP_ITERATIONS))
        runtime = self.environment("tokio_runtime") or {}
        if runtime and (runtime.get("flavor") != "multi-thread"
                        or runtime.get("worker_threads") != self.environment("available_processors")):
            self.warnings.append("%s ran on a tokio runtime that is not the default one: %r" % (label.capitalize(), runtime))
        if build.get("harness_dirty") == "true":
            self.warnings.append("%s was measured with a benchmark that has uncommitted changes (sources %s)"
                                 % (label.capitalize(), build.get("harness_hash")))
        if build.get("dial9_feature") or build.get("tokio_unstable"):
            self.warnings.append("%s was measured with a binary built for dial9 tracing" % label.capitalize())
        if self.environment("aws_environment_variables"):
            self.warnings.append("%s ran with AWS environment variables set: %s"
                                 % (label.capitalize(), ", ".join(self.environment("aws_environment_variables"))))
        if self.metadata.get("instance") not in SUPPORTED_INSTANCES:
            self.warnings.append("%s ran on %s, which is not one of the benchmark hosts (%s)"
                                 % (label.capitalize(), self.metadata.get("instance"), ", ".join(SUPPORTED_INSTANCES)))
        # Graviton has no governor or turbo control and records null. Other hosts must record pinned settings.
        if self.environment("cpu_governor") not in (None, "performance"):
            self.warnings.append("%s ran with CPU governor %r, not performance" % (label.capitalize(), self.environment("cpu_governor")))
        if self.environment("intel_no_turbo") not in (None, "1"):
            self.warnings.append("%s ran with turbo enabled" % label.capitalize())
        if build.get("dirty") == "true":
            self.warnings.append("%s was built from a tree with uncommitted changes to commit %s"
                                 % (label.capitalize(), self.metadata.get("commit")))

    def load(self, path: str) -> dict:
        with open(path, encoding="utf-8") as handle:
            run = json.load(handle)
        if not isinstance(run.get("benchmarks"), list) or not run["benchmarks"]:
            fail("%s has no benchmarks list" % path)
        for b in run["benchmarks"]:
            if "id" not in b or "ops_per_cpu_sec" not in b:
                fail("%s: every benchmark needs an id and ops_per_cpu_sec" % path)
            if not float(b["ops_per_cpu_sec"]) > 0:
                fail("%s: %s has no positive ops_per_cpu_sec" % (path, b["id"]))
        ids = [b["id"] for b in run["benchmarks"]]
        duplicates = sorted({i for i in ids if ids.count(i) > 1})
        if duplicates:
            fail("%s lists %s more than once" % (path, ", ".join(duplicates[:5])))
        if self.canonical is not None:
            missing = [i for i in self.canonical if i not in ids]
            extra = [i for i in ids if i not in self.canonical]
            if missing or extra:
                fail("%s is not a run of the %d canonical benchmarks: %d missing (%s), %d extra (%s). "
                     "--allow-partial compares it anyway; such a comparison is not a result"
                     % (path, len(self.canonical), len(missing), ", ".join(missing[:3]) or "-",
                        len(extra), ", ".join(extra[:3]) or "-"))
        if run.get("schema") != SCHEMA:
            self.warnings.append("%s is not a %s file (schema %r); metadata may be incomplete"
                                 % (os.path.basename(path), SCHEMA, run.get("schema")))
        return run

    def median(self, benchmark_id: str) -> float:
        return statistics.median(self.samples[benchmark_id])

    def environment(self, key: str):
        return self.metadata.get("environment", {}).get(key)

    def build(self) -> dict:
        return self.metadata.get("environment", {}).get("build", {}) or {}

    def run_date(self) -> str:
        return str(self.metadata.get("run_started_utc", ""))[:10]

    def code_date(self) -> str:
        """Return the measured code date, or the run date when the code date is unknown."""
        date = self.build().get("commit_date")
        return date if date and date != "unknown" else self.run_date()

    def cpu_wall_ratio(self) -> Optional[float]:
        return round(statistics.mean(self.cpu_wall_ratios), 3) if self.cpu_wall_ratios else None

    def describe(self) -> dict:
        return {
            "date": self.code_date(),
            "run_date": self.run_date(),
            "commit": self.metadata.get("commit"),
            "branch": self.metadata.get("branch"),
            "sdk": self.metadata.get("sdk"),
            "mode": self.metadata.get("mode"),
            "transport": self.metadata.get("transport"),
            "stop_condition": self.metadata.get("stop_condition"),
            "instance": self.metadata.get("instance"),
            "behavior_version": self.metadata.get("behavior_version"),
            "rustc": self.environment("rustc"),
            "serde": self.build().get("serde"),
            "endpoint_resolver": self.build().get("endpoint_resolver"),
            "cpu": self.environment("cpu_model"),
            "crates": self.environment("crates"),
            "samples": self.samples_per_benchmark,
            "cpu_wall_ratio": self.cpu_wall_ratio(),
            "files": [os.path.basename(p) for p in self.paths],
        }


def fail(message: str) -> None:
    raise SystemExit("error: " + message)


def canonical_ids(path: str = CANONICAL_IDS_FILE) -> List[str]:
    """Return the benchmark IDs that define a complete run."""
    with open(path, encoding="utf-8") as handle:
        ids = [line.strip() for line in handle if line.strip() and not line.startswith("#")]
    if not ids:
        fail("%s lists no benchmarks" % path)
    return ids


def protocol_of(benchmark_id: str, *labels: Optional[str]) -> str:
    """Return the first protocol label, the shared-model ID prefix, or the first ID token."""
    for label in labels:
        if label:
            return label
    for prefix, name in ID_PREFIXES.items():
        if benchmark_id.startswith(prefix + "_"):
            return name
    return benchmark_id.split("_", 1)[0]


def geomean(values: List[float]) -> float:
    return math.exp(sum(math.log(v) for v in values) / len(values))


def improvement_pct(baseline: float, current: float) -> float:
    return round((current / baseline - 1) * 100, 2)


def software(baseline: Side, current: Side) -> List[List[Optional[str]]]:
    """Return name and version pairs for the compiler, commits, and measured crates."""
    entries: List[List[Optional[str]]] = [["rustc", current.environment("rustc")]]
    b, c = baseline.metadata.get("commit"), current.metadata.get("commit")
    if b == c:
        entries.append(["smithy-rs", c])
    else:
        entries += [["smithy-rs (current)", c], ["smithy-rs (baseline)", b]]
    entries += [list(pair) for pair in current.environment("crates") or []]
    return entries


def compare(baseline: Side, current: Side, lang: Optional[str] = None) -> dict:
    b_mode, c_mode = baseline.metadata.get("mode"), current.metadata.get("mode")
    if b_mode != c_mode:
        fail("baseline is a %r run and current is a %r run; stub and https results are never mixed" % (b_mode, c_mode))
    warnings: List[str] = []
    for key, what in COMPARED_METADATA:
        b, c = baseline.metadata.get(key), current.metadata.get(key)
        if b != c:
            warnings.append("Different %s: baseline %r, current %r" % (what, b, c))
    for key, what in COMPARED_ENVIRONMENT:
        b, c = baseline.environment(key), current.environment(key)
        if b != c:
            warnings.append("Different %s: baseline %r, current %r" % (what, b, c))
    for key, what in COMPARED_BUILD:
        b, c = baseline.build().get(key), current.build().get(key)
        if key.startswith("harness_") and not (b and c):
            continue  # Builds outside a bundle do not record these values.
        if b != c:
            warnings.append("Different %s: baseline %r, current %r" % (what, b, c))
    b_crates, c_crates = dict(baseline.environment("crates") or []), dict(current.environment("crates") or [])
    for name in THIRD_PARTY_CRATES:
        if b_crates.get(name) != c_crates.get(name):
            warnings.append("Different %s versions: baseline %s, current %s" % (name, b_crates.get(name), c_crates.get(name)))
    for side in (baseline, current):
        for key, what in (("serde", "serde implementations"), ("endpoint_resolver", "endpoint resolvers")):
            value = side.build().get(key)
            if value and (value.startswith("mixed") or value == "unknown"):
                warnings.append("%s clients have mixed or unknown %s: %s" % (side.label.capitalize(), what, value))
    if baseline.canonical is None or current.canonical is None:
        warnings.append("Partial comparison (--allow-partial): not the canonical benchmark set, so not a result")
    warnings += baseline.warnings + current.warnings

    common = [i for i in current.order if i in baseline.samples]
    if not common:
        fail("the two sides have no benchmark ids in common")
    only_b = sorted(set(baseline.samples) - set(current.samples))
    only_c = sorted(set(current.samples) - set(baseline.samples))
    if only_b or only_c:
        warnings.append("Benchmark sets differ: %d only in baseline, %d only in current; compared the %d in common"
                        % (len(only_b), len(only_c), len(common)))
    changed = [i for i in common
               if baseline.fingerprint[i] and current.fingerprint[i] and baseline.fingerprint[i] != current.fingerprint[i]]
    if changed:
        warnings.append("Workload fingerprints differ for %d benchmark(s), so inputs or responses are not identical: %s"
                        % (len(changed), ", ".join(changed[:5]) + (", ..." if len(changed) > 5 else "")))

    benchmarks = []
    by_protocol: Dict[str, List[List[float]]] = {}
    for benchmark_id in common:
        b = baseline.median(benchmark_id)
        c = current.median(benchmark_id)
        benchmarks.append({"id": benchmark_id, "baseline": round(b), "current": round(c),
                           "improvement_pct": improvement_pct(b, c)})
        protocol = protocol_of(benchmark_id, current.protocol[benchmark_id], baseline.protocol[benchmark_id])
        pair = by_protocol.setdefault(protocol, [[], []])
        pair[0].append(b)
        pair[1].append(c)

    protocols = {}
    for name in PROTOCOL_ORDER + sorted(set(by_protocol) - set(PROTOCOL_ORDER)):
        if name not in by_protocol:
            continue
        b_values, c_values = by_protocol[name]
        protocols[name] = {"baseline": round(geomean(b_values)), "current": round(geomean(c_values)),
                           "improvement_pct": improvement_pct(geomean(b_values), geomean(c_values)),
                           "benchmark_count": len(b_values)}
    all_b = [baseline.median(i) for i in common]
    all_c = [current.median(i) for i in common]
    overall = {"baseline": round(geomean(all_b)), "current": round(geomean(all_c)),
               "improvement_pct": improvement_pct(geomean(all_b), geomean(all_c)),
               "benchmark_count": len(common), "aggregation": "geometric_mean"}

    meta = current.metadata
    metadata = {
        "lang": lang or LANG_BY_MODE.get(c_mode, "Rust (%s)" % c_mode),
        "instance": meta.get("instance"),
        "region": meta.get("region"),
        "metric": meta.get("metric", "ops_per_cpu_second"),
        "measurement": meta.get("measurement"),
        "stop_condition": meta.get("stop_condition"),
        "warmup_iterations": meta.get("warmup_iterations"),
        "http_mock": meta.get("http_mock"),
        "mode": c_mode,
        "partial": baseline.canonical is None or current.canonical is None,
        "software": software(baseline, current),
        "os": meta.get("os"),
        "cpu": current.environment("cpu_model"),
        "baseline_date": baseline.code_date(),
        "baseline_commit": baseline.metadata.get("commit"),
        "baseline_branch": baseline.metadata.get("branch"),
        "current_date": current.code_date(),
        "current_commit": meta.get("commit"),
        "current_branch": meta.get("branch"),
        "sides": {"baseline": baseline.describe(), "current": current.describe()},
        "comparability_warnings": warnings,
    }
    return {"metadata": metadata, "benchmarks": benchmarks, "summary": {"protocols": protocols, "overall": overall}}


def report(result: dict) -> str:
    meta = result["metadata"]
    sides = meta["sides"]
    overall = result["summary"]["overall"]
    lines = [
        "SDK:          %s" % meta["lang"],
        "Architecture: %s" % meta["os"],
        "Instance:     %s" % both(sides, "instance"),
        "Mode:         %s" % both(sides, "mode"),
        "Code:         %s (commit %s) vs %s (commit %s)" % (meta["baseline_date"], meta["baseline_commit"],
                                                            meta["current_date"], meta["current_commit"]),
        "Samples:      %d baseline, %d current (medians per benchmark)"
        % (sides["baseline"]["samples"], sides["current"]["samples"]),
    ]
    for key, title in (("serde", "Serde:"), ("endpoint_resolver", "Endpoints:")):
        if sides["baseline"].get(key) or sides["current"].get(key):
            lines.append("%-13s %s" % (title, both(sides, key)))
    lines += [
        "",
        "Per-Protocol Geometric Mean (ops/CPU-sec):",
        "  %-12s %10s %10s %10s" % ("Protocol", "Baseline", "Current", "Delta %"),
    ]
    for name, p in result["summary"]["protocols"].items():
        lines.append("  %-12s %10s %10s %10s" % (name, fmt(p["baseline"]), fmt(p["current"]), pct(p["improvement_pct"])))
    reduction = (1 - overall["baseline"] / overall["current"]) * 100
    lines += [
        "",
        "Overall Geometric Mean (%d benchmarks):" % overall["benchmark_count"],
        "  Baseline:     %s ops/CPU-sec" % fmt(overall["baseline"]),
        "  Current:      %s ops/CPU-sec" % fmt(overall["current"]),
        "  Delta:        %s" % pct(overall["improvement_pct"]),
        "",
        "CPU Time Reduction:",
        "  Formula:      1 - (baseline_ops_cpu_sec / current_ops_cpu_sec)",
        "  Result:       %.1f%% %s CPU time per operation" % (abs(reduction), "less" if reduction >= 0 else "more"),
        "",
        "CPU/Wall Ratio: baseline %s, current %s (expect 0.95-1.05 in stub mode)"
        % (ratio(sides["baseline"]["cpu_wall_ratio"]), ratio(sides["current"]["cpu_wall_ratio"])),
    ]
    lines += largest_changes(result["benchmarks"])
    if meta["comparability_warnings"]:
        lines.append("")
        lines.append("Comparability warnings:")
        lines += ["  - " + w for w in meta["comparability_warnings"]]
    return "\n".join(lines) + "\n"


def largest_changes(benchmarks: List[dict], count: int = 5) -> List[str]:
    ordered = sorted(benchmarks, key=lambda row: row["improvement_pct"])
    slower = [row for row in ordered if row["improvement_pct"] <= -NOTABLE_CHANGE_PCT]
    faster = [row for row in reversed(ordered) if row["improvement_pct"] >= NOTABLE_CHANGE_PCT]
    lines = ["", "Largest Per-Benchmark Changes (counts versus baseline: at least %d%% slower = %d, at least %d%% faster = %d):"
             % (NOTABLE_CHANGE_PCT, len(slower), NOTABLE_CHANGE_PCT, len(faster))]
    for row in slower[:count] + faster[:count]:
        lines.append("  %-48s %10s %10s %10s" % (row["id"], fmt(row["baseline"]), fmt(row["current"]),
                                                 pct(row["improvement_pct"])))
    return lines


def both(sides: dict, key: str) -> str:
    b, c = sides["baseline"].get(key), sides["current"].get(key)
    return str(c) if b == c else "%s (baseline) vs %s (current)" % (b, c)


def ratio(value: Optional[float]) -> str:
    return "%.3f" % value if value is not None else "n/a"


def fmt(value: float) -> str:
    return "{:,}".format(round(value))


def pct(value: float) -> str:
    return ("+" if value >= 0 else "-") + ("%g" % abs(value)) + "%"


def main(argv: List[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--baseline", nargs="+", required=True, metavar="RUN.json", help="read these baseline run files")
    parser.add_argument("--current", nargs="+", required=True, metavar="RUN.json", help="read these current run files")
    parser.add_argument("--out", required=True, help="write the result to <out>.json")
    parser.add_argument("--lang", default=None,
                        help="set the SDK label (default: \"Rust (stub)\" or \"Rust (real https)\", based on mode)")
    parser.add_argument("--baseline-date", metavar="YYYY-MM-DD",
                        help="set the baseline date (default: baseline commit date)")
    parser.add_argument("--current-date", metavar="YYYY-MM-DD",
                        help="set the current date (default: current commit date)")
    parser.add_argument("--allow-traced", action="store_true",
                        help="compare runs recorded with dial9 tracing. Never report this comparison as a result")
    parser.add_argument("--allow-partial", action="store_true",
                        help="compare a --filter or --protocol subset. Mark the output as partial and not a result")
    args = parser.parse_args(argv)

    canonical = None if args.allow_partial else canonical_ids()
    result = compare(Side("baseline", args.baseline, args.allow_traced, canonical),
                     Side("current", args.current, args.allow_traced, canonical), args.lang)
    if args.baseline_date:
        result["metadata"]["baseline_date"] = args.baseline_date
    if args.current_date:
        result["metadata"]["current_date"] = args.current_date
    out = args.out[:-5] if args.out.endswith(".json") else args.out
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out + ".json", "w", encoding="utf-8") as handle:
        json.dump(result, handle, indent=4)
        handle.write("\n")
    sys.stdout.write(report(result))
    print("Wrote %s.json" % out)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
