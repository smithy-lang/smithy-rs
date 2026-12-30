#!/usr/bin/env python3
#  Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
#  SPDX-License-Identifier: Apache-2.0

"""Test the benchmark scripts without launches or AWS credentials.

    python3 -m unittest discover -s aws/ocs-benchmark/scripts/tests
"""

import contextlib
import importlib.util
import io
import json
import math
import os
import subprocess
import tempfile
import unittest

SCRIPTS = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load(name: str):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), os.path.join(SCRIPTS, name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


compare_ocs = load("compare-ocs")
metal = load("run-metal-benchmarks")
make_bundle = load("make-bundle")


def run_file(directory: str, name: str, values: dict, mode: str = "stub", commit: str = "abc", **metadata) -> str:
    """Write a harness run file with one benchmark for each ID in `values`."""
    run = {
        "schema": compare_ocs.SCHEMA,
        "metadata": dict({
            "mode": mode, "commit": commit, "branch": "main", "sdk": "aws-sdk-rust (smithy-rs)", "instance": "m7i.metal-24xl",
            "stop_condition": "x", "warmup_iterations": 1000, "os": "x86_64-linux Amazon Linux 2023",
            "run_started_utc": "2026-12-24T00:00:00Z",
            "environment": {"rustc": "rustc 1.94.1", "cpu_model": "cpu", "crates": [["tokio", "1.55.0"]],
                            "build": {"profile": "release", "dirty": "false", "commit_date": "2026-02-01"}},
        }, **metadata),
        "benchmarks": [{"id": i, "ops_per_cpu_sec": v, "workload_fingerprint": "f-" + i, "cpu_wall_ratio": 1.0}
                       for i, v in values.items()],
    }
    path = os.path.join(directory, name)
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(run, handle)
    return path


class CompareTest(unittest.TestCase):

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)

    def files(self, prefix: str, samples: list, **kwargs) -> list:
        return [run_file(self.dir.name, "%s%d.json" % (prefix, n), values, **kwargs) for n, values in enumerate(samples)]

    def test_medians_geomeans_and_improvement(self):
        baseline = self.files("b", [{"awsJson1_0_A": 100, "restXml_B": 400}, {"awsJson1_0_A": 300, "restXml_B": 400},
                                    {"awsJson1_0_A": 200, "restXml_B": 400}])
        current = self.files("c", [{"awsJson1_0_A": 400, "restXml_B": 400}] * 3, commit="def")
        ids = ["awsJson1_0_A", "restXml_B"]
        result = compare_ocs.compare(compare_ocs.Side("baseline", baseline, canonical=ids),
                                     compare_ocs.Side("current", current, canonical=ids))
        self.assertFalse(result["metadata"]["partial"])
        self.assertEqual(result["benchmarks"][0], {"id": "awsJson1_0_A", "baseline": 200, "current": 400, "improvement_pct": 100.0})
        self.assertEqual(result["summary"]["protocols"]["AwsJson10"]["benchmark_count"], 1)
        self.assertEqual(list(result["summary"]["protocols"]), ["AwsJson10", "RestXml"])
        overall = result["summary"]["overall"]
        self.assertEqual(overall["baseline"], round(math.sqrt(200 * 400)))
        self.assertEqual(overall["current"], 400)
        self.assertEqual(overall["aggregation"], "geometric_mean")
        metadata = result["metadata"]
        self.assertEqual(metadata["lang"], "Rust (stub)")
        self.assertEqual(metadata["baseline_date"], "2026-02-01")
        self.assertEqual(metadata["baseline_commit"], "abc")
        self.assertEqual(metadata["current_commit"], "def")
        self.assertIn(["smithy-rs (baseline)", "abc"], metadata["software"])
        self.assertEqual(metadata["comparability_warnings"], [])
        self.assertIn("Overall Geometric Mean (2 benchmarks)", compare_ocs.report(result))

    def test_report_lists_the_largest_changes_in_each_direction(self):
        ids = ["awsQuery_Slower", "awsQuery_Noise", "awsQuery_Faster"]
        baseline = self.files("b", [{"awsQuery_Slower": 1000, "awsQuery_Noise": 500, "awsQuery_Faster": 100}] * 3)
        current = self.files("c", [{"awsQuery_Slower": 250, "awsQuery_Noise": 490, "awsQuery_Faster": 400}] * 3)
        result = compare_ocs.compare(compare_ocs.Side("baseline", baseline, canonical=ids),
                                     compare_ocs.Side("current", current, canonical=ids))
        self.assertLess(abs(result["summary"]["overall"]["improvement_pct"]), 1)
        lines = compare_ocs.report(result).splitlines()
        start = lines.index("Largest Per-Benchmark Changes (counts versus baseline: at least 5% slower = 1, at least 5% faster = 1):")
        self.assertEqual([line.split()[0] for line in lines[start + 1:start + 3]], ["awsQuery_Slower", "awsQuery_Faster"])
        self.assertNotIn("awsQuery_Noise", "\n".join(lines[start:]))

    def test_serde_and_endpoint_resolver_are_reported(self):
        def environment(serde, resolver):
            return {"rustc": "rustc 1.94.1", "cpu_model": "cpu", "crates": [["tokio", "1.55.0"]],
                    "build": {"profile": "release", "dirty": "false", "commit_date": "2026-02-01",
                              "serde": serde, "endpoint_resolver": resolver}}
        ids = ["awsJson1_0_A"]
        baseline = self.files("b", [{"awsJson1_0_A": 100}] * 3, environment=environment("legacy", "rule-tree"))
        current = self.files("c", [{"awsJson1_0_A": 100}] * 3,
                             environment=environment("mixed (schema schema legacy schema legacy)", "bdd"))
        result = compare_ocs.compare(compare_ocs.Side("baseline", baseline, canonical=ids),
                                     compare_ocs.Side("current", current, canonical=ids))
        text = compare_ocs.report(result)
        self.assertIn("Endpoints:    rule-tree (baseline) vs bdd (current)", text)
        self.assertTrue(any("Current clients have mixed or unknown serde implementations" in w
                            for w in result["metadata"]["comparability_warnings"]))

    def test_https_label_and_warnings(self):
        baseline = self.files("b", [{"rpcv2Cbor_A": 100}], mode="https")
        current = self.files("c", [{"rpcv2Cbor_A": 110, "rpcv2Cbor_B": 5}], mode="https", instance="m7g.metal")
        result = compare_ocs.compare(compare_ocs.Side("baseline", baseline), compare_ocs.Side("current", current))
        self.assertEqual(result["metadata"]["lang"], "Rust (real https)")
        warnings = "\n".join(result["metadata"]["comparability_warnings"])
        self.assertIn("Different instance types", warnings)
        self.assertIn("1 sample(s) per benchmark", warnings)
        self.assertIn("Benchmark sets differ", warnings)
        self.assertEqual([b["id"] for b in result["benchmarks"]], ["rpcv2Cbor_A"])

    def test_incomplete_runs_are_refused_unless_partial(self):
        ids = ["awsQuery_A", "awsQuery_B"]
        complete = self.files("b", [{"awsQuery_A": 100, "awsQuery_B": 100}] * 3)
        subset = self.files("c", [{"awsQuery_A": 100}] * 3)
        extra = self.files("d", [{"awsQuery_A": 100, "awsQuery_B": 100, "awsQuery_C": 1}] * 3)
        compare_ocs.Side("baseline", complete, canonical=ids)
        for paths in (subset, extra):
            with self.assertRaises(SystemExit):
                compare_ocs.Side("current", paths, canonical=ids)
        result = compare_ocs.compare(compare_ocs.Side("baseline", subset), compare_ocs.Side("current", subset))
        self.assertTrue(result["metadata"]["partial"])
        self.assertTrue(any("Partial comparison" in w for w in result["metadata"]["comparability_warnings"]))

    def test_duplicate_ids_are_refused(self):
        path = run_file(self.dir.name, "dup.json", {"awsQuery_A": 100})
        with open(path, encoding="utf-8") as handle:
            run = json.load(handle)
        run["benchmarks"] *= 2
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(run, handle)
        with self.assertRaises(SystemExit):
            compare_ocs.Side("baseline", [path])

    def test_the_canonical_list_is_the_harness_list(self):
        ids = compare_ocs.canonical_ids()
        self.assertEqual(len(ids), 71)
        self.assertEqual(len(set(ids)), 71)

    def test_host_and_build_differences_are_warned_about(self):
        def environment(**changes):
            base = {"rustc": "rustc 1.94.1", "cpu_model": "cpu", "crates": [["tokio", "1.55.0"], ["rustls", "0.23.49"]],
                    "build": {"profile": "release", "dirty": "false", "commit_date": "2026-02-01", "rustflags": ""}}
            base.update(changes)
            return base
        baseline = self.files("b", [{"awsQuery_A": 100}] * 3, environment=environment(
            cpu_governor="powersave", intel_no_turbo="0", crates=[["tokio", "1.40.0"], ["rustls", "0.23.49"]]))
        current = self.files("c", [{"awsQuery_A": 100}] * 3, instance="c5.4xlarge", environment=environment(
            cpu_governor="powersave", intel_no_turbo="0", aws_environment_variables=["AWS_PROFILE"],
            build={"profile": "release", "dirty": "false", "rustflags": "--cfg tokio_unstable", "tokio_unstable": True}))
        result = compare_ocs.compare(compare_ocs.Side("baseline", baseline), compare_ocs.Side("current", current))
        warnings = "\n".join(result["metadata"]["comparability_warnings"])
        for expected in ("Baseline ran with CPU governor 'powersave'", "Current ran with turbo enabled",
                         "Different compiler flags", "Different tokio versions: baseline 1.40.0, current 1.55.0",
                         "built for dial9 tracing", "AWS environment variables set: AWS_PROFILE",
                         "Current ran on c5.4xlarge"):
            self.assertIn(expected, warnings)
        self.assertNotIn("Different rustls versions", warnings)

    def test_departures_from_the_measurement_rule_are_warned_about(self):
        settings = dict(min_iterations=1, min_cpu_seconds=0.0, min_measure_cpu_seconds=0.0, check_interval=100,
                        warmup_iterations=0)
        environment = {"rustc": "r", "cpu_model": "c", "available_processors": 96,
                       "tokio_runtime": {"flavor": "current-thread", "worker_threads": 1},
                       "build": {"profile": "release", "dirty": "false", "harness_dirty": "true", "harness_hash": "abc"}}
        both = [self.files(p, [{"awsQuery_A": 100}] * 3, environment=environment, **settings) for p in "bc"]
        result = compare_ocs.compare(compare_ocs.Side("baseline", both[0]), compare_ocs.Side("current", both[1]))
        warnings = "\n".join(result["metadata"]["comparability_warnings"])
        for expected in ("min_iterations = 1; the rule is 50000", "min_cpu_seconds = 0.0", "0 warmup iterations",
                         "not the default one", "benchmark that has uncommitted changes (sources abc)"):
            self.assertIn(expected, warnings)

        conforming = dict(min_iterations=50000, min_cpu_seconds=5.0, min_measure_cpu_seconds=1.0, check_interval=100)
        environment = {"rustc": "r", "cpu_model": "c", "available_processors": 96,
                       "tokio_runtime": {"flavor": "multi-thread", "worker_threads": 96},
                       "build": {"profile": "release", "dirty": "false", "harness_dirty": "false", "harness_hash": "abc"}}
        ids = ["awsQuery_A"]
        both = [self.files(p + "ok", [{"awsQuery_A": 100}] * 3, environment=environment, **conforming) for p in "bc"]
        result = compare_ocs.compare(compare_ocs.Side("baseline", both[0], canonical=ids),
                                     compare_ocs.Side("current", both[1], canonical=ids))
        self.assertEqual(result["metadata"]["comparability_warnings"], [])

    def test_samples_of_one_side_must_agree(self):
        paths = self.files("c", [{"awsQuery_A": 100}] * 3)
        with open(paths[1], encoding="utf-8") as handle:
            run = json.load(handle)
        run["metadata"]["environment"]["rustc"] = "rustc 1.80.0"
        with open(paths[1], "w", encoding="utf-8") as handle:
            json.dump(run, handle)
        side = compare_ocs.Side("current", paths)
        self.assertTrue(any("samples differ in rustc" in w for w in side.warnings), side.warnings)

        run["benchmarks"][0]["workload_fingerprint"] = "other"
        with open(paths[1], "w", encoding="utf-8") as handle:
            json.dump(run, handle)
        with self.assertRaises(SystemExit):
            compare_ocs.Side("current", paths)

    def test_modes_are_never_mixed(self):
        stub = self.files("b", [{"awsQuery_A": 100}])
        https = self.files("c", [{"awsQuery_A": 100}], mode="https")
        with self.assertRaises(SystemExit):
            compare_ocs.compare(compare_ocs.Side("baseline", stub), compare_ocs.Side("current", https))
        with self.assertRaises(SystemExit):
            compare_ocs.Side("baseline", stub + https)

    def test_traced_runs_are_refused(self):
        traced = self.files("t", [{"awsQuery_A": 100}], telemetry={"tool": "dial9"})
        with self.assertRaises(SystemExit):
            compare_ocs.Side("current", traced)
        side = compare_ocs.Side("current", traced, allow_traced=True)
        self.assertTrue(any("dial9" in w for w in side.warnings))

    def test_main_writes_the_results_file(self):
        baseline = self.files("b", [{"restJson1_A": 100}] * 3)
        current = self.files("c", [{"restJson1_A": 150}] * 3)
        out = os.path.join(self.dir.name, "nested", "stub_m7imetal24xl_ocs_results")
        with self.assertRaises(SystemExit), contextlib.redirect_stdout(io.StringIO()):
            compare_ocs.main(["--baseline"] + baseline + ["--current"] + current + ["--out", out])
        with contextlib.redirect_stdout(io.StringIO()):
            code = compare_ocs.main(["--baseline"] + baseline + ["--current"] + current +
                                    ["--out", out, "--baseline-date", "2026-01-31", "--allow-partial"])
        self.assertEqual(code, 0)
        with open(out + ".json", encoding="utf-8") as handle:
            written = json.load(handle)
        self.assertEqual(sorted(written), ["benchmarks", "metadata", "summary"])
        self.assertEqual(written["metadata"]["baseline_date"], "2026-01-31")
        self.assertEqual(written["summary"]["overall"]["improvement_pct"], 50.0)

    def test_rejects_files_without_benchmarks(self):
        path = os.path.join(self.dir.name, "empty.json")
        with open(path, "w", encoding="utf-8") as handle:
            json.dump({"benchmarks": []}, handle)
        with self.assertRaises(SystemExit):
            compare_ocs.Side("baseline", [path])


class MetalTest(unittest.TestCase):

    def parse(self, *argv):
        with contextlib.redirect_stderr(io.StringIO()):
            return metal.parse_args(list(argv))

    def render(self, args, sides):
        return metal.host_script(args, "run-1", "s3://bucket/p/stage", "s3://bucket/p", sides)

    def test_defaults_measure_both_modes(self):
        args = self.parse()
        self.assertEqual(args.command, "run")
        self.assertEqual(args.mode_list, ["stub", "https"])
        self.assertEqual(args.samples, 3)
        script = self.render(args, ["current"])
        self.assertIn("for mode in stub https; do", script)
        self.assertIn("--fixture-server-bin $WORK/bin/ocs-fixture-server", script)
        self.assertNotIn("java", script.lower())
        self.assertNotIn("__", script.replace("__pycache__", ""))

    def test_baseline_dial9_and_extra_arguments(self):
        args = self.parse("--modes", "stub", "--baseline-ref", "3913f6112", "--dial9",
                          "--dial9-args", "--filter PutItem", "--bench-args", "--protocol rpcv2Cbor")
        self.assertEqual(args.mode_list, ["stub"])
        script = self.render(args, ["baseline", "current"])
        self.assertIn("for mode in stub; do", script)
        self.assertIn("for side in baseline current; do", script)
        self.assertIn("--protocol rpcv2Cbor --filter PutItem --instance-type m7i.metal-24xl", script)
        self.assertIn("--features dial9", script)

    def test_host_script_is_valid_bash(self):
        args = self.parse("--baseline-ref", "main", "--dial9",
                          "--bench-args", "--filter \"it's quoted\"")
        script = self.render(args, ["baseline", "current"])
        checked = subprocess.run(["bash", "-n"], input=script, text=True, capture_output=True)
        self.assertEqual(checked.returncode, 0, checked.stderr)

    def test_rejects_bad_arguments(self):
        for argv in (["--samples", "0"], ["--modes", "stub,stub"], ["--modes", "stub,tcp"], ["--max-hours", "nan"],
                     ["--bench-args", "--output x.json"], ["--bench-args", "--mode=https"], ["--dial9-args", "--filter x"],
                     ["--baseline-ref", "main", "--baseline-bundle", "b.tar.gz"], ["--rust-toolchain", "1.94; rm -rf /"],
                     ["--run-id", "a b"], ["--prefix", "my runs/x"], ["--prefix", "p;touch /tmp/x"], ["--prefix", "$(id)"],
                     ["--prefix", "a/../b"], ["--bucket", "Bad_Bucket;x"]):
            with self.assertRaises(SystemExit, msg=str(argv)):
                self.parse(*argv)

    def test_progress_is_printed_once(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            printed = metal.print_new_progress("2\nline one\nline two\n", 0)
            printed = metal.print_new_progress("3\nline one\nline two\nline three\n", printed)
            printed = metal.print_new_progress("3\nline one\nline two\nline three\n", printed)
            self.assertEqual(printed, 3)
            printed = metal.print_new_progress("10\nline nine\nline ten\n", printed)
        self.assertEqual(printed, 10)
        text = out.getvalue()
        self.assertEqual(text.count("line one"), 1)
        self.assertEqual(text.count("line three"), 1)
        self.assertIn("5 earlier line(s)", text)
        self.assertEqual(metal.print_new_progress("", 4), 4)

    def test_only_selection_arguments_reach_the_harness(self):
        for argv in (["--bench-args", "--min-iterations 1"], ["--bench-args", "--list"], ["--bench-args", "--help"],
                     ["--bench-args", "--runtime=current-thread"], ["--dial9", "--dial9-args", "--warmup-iterations 0"],
                     ["--bench-args", "--fixture-server-bin /x"], ["--allow-nonconforming-host", "--bench-args", "--list"]):
            with self.assertRaises(SystemExit, msg=str(argv)):
                self.parse(*argv)
        self.parse("--bench-args", "--protocol rpcv2Cbor --filter=PutItem --all-model-cases")
        args = self.parse("--allow-nonconforming-host", "--bench-args", "--min-cpu-seconds 0.5 --runtime current-thread")
        self.assertEqual(args.bench_arg_list, ["--min-cpu-seconds", "0.5", "--runtime", "current-thread"])

    def test_host_script_alternates_the_sides_and_requires_a_result_file(self):
        script = self.render(self.parse("--baseline-ref", "main"), ["baseline", "current"])
        self.assertIn('sides="baseline current"', script)
        self.assertIn("for side in $sides; do", script)
        self.assertIn('&& [ -s "$out" ]; then', script)
        order = subprocess.run(["bash", "-c", "for sample in 1 2 3; do sides='baseline current'; "
                                "[ $((sample % 2)) -eq 0 ] && sides=$(echo $sides | tr ' ' '\\n' | tac | tr '\\n' ' '); "
                                "echo $sides; done"], capture_output=True, text=True).stdout.split("\n")
        self.assertEqual([line.strip() for line in order[:3]], ["baseline current", "current baseline", "baseline current"])

    def test_host_script_pins_the_cpu_and_builds_locked(self):
        strict = self.render(self.parse(), ["current"])
        self.assertIn('if [ "no" = "yes" ]; then\n        log "WARN the CPU is not pinned', strict)
        self.assertIn("cargo build --release --locked)", strict)
        self.assertIn("echo 0 > $WORK/RESULT_COUNT; echo 1 > $WORK/DONE", strict)
        lenient = self.render(self.parse("--allow-nonconforming-host"), ["current"])
        self.assertIn('if [ "yes" = "yes" ]; then\n        log "WARN the CPU is not pinned', lenient)

    def test_poll_output_is_split(self):
        output = "running\n---DONE---\n\n---COUNT---\n\n---PROGRESS---\n2\na\nb\n"
        self.assertEqual(metal.split_poll(output), ("running", "", "", "\n2\na\nb\n"))
        output = "stopped\n---DONE---\n1\n---COUNT---\n11\n---PROGRESS---\n0\n"
        self.assertEqual(metal.split_poll(output)[:3], ("stopped", "1", "11"))

    def metal_run(self, *argv):
        run = metal.MetalRun.__new__(metal.MetalRun)
        run.args = self.parse(*argv)
        run.instance_id = "i-aaa"
        run.host_result_count = None
        run.state_path = os.path.join(run.args.outdir, metal.STATE_FILE)
        return run

    def test_a_failed_sample_is_not_waited_for(self):
        run = self.metal_run("--baseline-ref", "main")
        self.assertEqual(run.expected_results, 12)
        run.host_result_count = 11
        self.assertEqual(run.expected_results, 11)

    def test_cleanup_of_another_instance_keeps_the_state(self):
        with tempfile.TemporaryDirectory() as outdir:
            run = self.metal_run("--outdir", outdir)
            with open(run.state_path, "w", encoding="utf-8") as handle:
                json.dump({"instance_id": "i-other"}, handle)
            with contextlib.redirect_stdout(io.StringIO()):
                run.clear_state()
            self.assertTrue(os.path.exists(run.state_path))
            run.instance_id = "i-other"
            run.clear_state()
            self.assertFalse(os.path.exists(run.state_path))

    def test_compact_instance_type(self):
        self.assertEqual(metal.compact("m7i.metal-24xl"), "m7imetal24xl")


class BundleTest(unittest.TestCase):

    def test_benchmark_hash_follows_sources_and_ignores_build_outputs(self):
        with tempfile.TemporaryDirectory() as directory:
            os.makedirs(os.path.join(directory, "harness", "src"))
            os.makedirs(os.path.join(directory, "build"))
            source = os.path.join(directory, "harness", "src", "main.rs")
            with open(source, "w", encoding="utf-8") as handle:
                handle.write("fn main() {}")
            before = make_bundle.benchmark_hash(directory)
            with open(os.path.join(directory, "build", "output"), "w", encoding="utf-8") as handle:
                handle.write("generated")
            self.assertEqual(make_bundle.benchmark_hash(directory), before)
            with open(source, "a", encoding="utf-8") as handle:
                handle.write("// changed")
            self.assertNotEqual(make_bundle.benchmark_hash(directory), before)

    def test_manifest_paths_become_relative(self):
        manifest = ('[dependencies.aws-types]\npath = "/repo/aws/rust-runtime/aws-types"\nversion = "1"\n'
                    '[dependencies.aws-smithy-types]\npath = "/repo/rust-runtime/aws-smithy-types"\n')
        crate = "aws/ocs-benchmark/build/smithyprojections/ocs-benchmark/ocs-rest-xml/rust-client-codegen"
        relocated = make_bundle.relocate_manifest(manifest, "/repo", crate)
        up = "../../../../../../.."
        self.assertIn('path = "%s/aws/rust-runtime/aws-types"' % up, relocated)
        self.assertIn('path = "%s/rust-runtime/aws-smithy-types"' % up, relocated)
        self.assertEqual(os.path.normpath(os.path.join("/repo", crate, up, "rust-runtime")), "/repo/rust-runtime")

    def test_paths_outside_the_repository_are_refused(self):
        with self.assertRaises(SystemExit):
            make_bundle.relocate_manifest('path = "/elsewhere/crate"\n', "/repo", "a/b")


if __name__ == "__main__":
    unittest.main()
