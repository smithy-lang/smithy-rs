#!/usr/bin/env python3
#  Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
#  SPDX-License-Identifier: Apache-2.0

"""Run the smithy-rs ops/CPU-sec benchmark on a bare-metal EC2 host through SSM and S3.

The host installs a Rust toolchain and pins the CPU governor.
It builds each source bundle, runs interleaved baseline and current samples, and uploads the results.
Each sample uses a new process.
With --dial9, the host records one traced pass of the current side and uploads the traces.
Traced numbers are never results.

  run (default)  Create or use bundles. Create the host. Run, download results, and terminate.
  setup-infra    Create the S3 bucket, IAM role, and instance profile one time per account.
  cleanup        Terminate the instance in the state file or specified by --instance-id.

The script retains the instance when you use --keep-instance or when result files are missing.
The host terminates after --max-hours.
The host needs internet egress for rustup and crates.io."""

import argparse
import json
import math
import os
import re
import shlex
import signal
import subprocess
import sys
import time
from typing import Dict, List, Optional, Tuple

try:
    import boto3
    from botocore.exceptions import ClientError
except ImportError:  # pragma: no cover
    boto3 = None
    ClientError = Exception

SCRIPTS_DIR = os.path.dirname(os.path.abspath(__file__))
BENCHMARK_DIR = os.path.dirname(SCRIPTS_DIR)
REPO_ROOT = os.path.dirname(os.path.dirname(BENCHMARK_DIR))
BUNDLE_DIR = os.path.join(BENCHMARK_DIR, "build", "bundles")
MAKE_BUNDLE = os.path.join(SCRIPTS_DIR, "make-bundle.py")

DEFAULT_REGION = "us-east-1"
DEFAULT_INSTANCE_TYPE = "m7i.metal-24xl"
DEFAULT_INSTANCE_PROFILE = "SmithyRsBenchmarkHost"
DEFAULT_PREFIX = "ops-cpusec/smithy-rs"
DEFAULT_OUTDIR = os.path.join(BENCHMARK_DIR, "build", "metal-runs")
DEFAULT_RUST_TOOLCHAIN = "1.94.1"
HOST_WORK_DIR = "/opt/smithy-rs-benchmark"
STATE_FILE = "metal-run-state.json"
TAG_MANAGED_BY = "smithy-rs-run-metal-benchmarks"
SSM_MANAGED_POLICY = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
AMI_PARAMETERS = {
    "x86_64": "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-x86_64",
    "arm64": "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64",
}
HOURLY_COST = {"m7i.metal-24xl": 4.84, "m7g.metal": 2.61}
SSM_ONLINE_TIMEOUT_SECONDS = 25 * 60
MODES = ("stub", "https")
# These options select benchmarks and are valid in --bench-args and --dial9-args.
SELECTION_ARGS = ("--protocol", "--filter", "--all-model-cases")
# These measurement options require --allow-nonconforming-host.
MEASUREMENT_ARGS = ("--warmup-iterations", "--min-iterations", "--min-cpu-seconds", "--min-measure-cpu-seconds",
                    "--runtime", "--worker-threads", "--dial9-max-disk-mb")

HOST_SCRIPT = r"""#!/bin/bash
set -u
WORK=__WORK__
RESULTS=$WORK/results
TRACES=$WORK/traces
mkdir -p $WORK/stage $WORK/src $WORK/bin $WORK/logs $RESULTS
exec >> $WORK/progress.log 2>&1
log() { echo "[$(date -u +%H:%M:%S)] $*"; }
fatal() { log "FATAL $*"; aws s3 cp --recursive --no-progress $WORK/logs __RESULTS_URI__/logs/ > /dev/null 2>&1; aws s3 cp --no-progress $WORK/progress.log __RESULTS_URI__/progress.log > /dev/null 2>&1; echo 0 > $WORK/RESULT_COUNT; echo 1 > $WORK/DONE; exit 1; }
# SSM runs this script as root without a login environment.
export HOME=${HOME:-/root}
export RUSTUP_HOME=$WORK/rustup CARGO_HOME=$WORK/cargo
export PATH=$WORK/cargo/bin:$PATH
# Remove AWS settings that can change client behavior.
unset $(env | grep -o '^AWS_[A-Z0-9_]*' | grep -v -e '^AWS_DEFAULT_REGION$' -e '^AWS_REGION$') 2>/dev/null

log "installing build tools"
dnf install -y gcc gcc-c++ make cmake perl tar gzip > $WORK/logs/dnf.log 2>&1 || fatal "dnf install failed (see logs/dnf.log)"

log "installing Rust __RUST_TOOLCHAIN__"
curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o $WORK/rustup-init.sh \
    && sh $WORK/rustup-init.sh -y --profile minimal --default-toolchain __RUST_TOOLCHAIN__ --no-modify-path > $WORK/logs/rustup.log 2>&1 \
    || fatal "rustup failed (see logs/rustup.log); the host needs internet egress"
rustc --version | sed 's/^/    /'

log "pinning the CPU governor"
for g in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do echo performance > "$g" 2>/dev/null; done
[ -e /sys/devices/system/cpu/intel_pstate/no_turbo ] && echo 1 > /sys/devices/system/cpu/intel_pstate/no_turbo
log "governor=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo absent) no_turbo=$(cat /sys/devices/system/cpu/intel_pstate/no_turbo 2>/dev/null || echo absent) nproc=$(nproc)"
# Graviton has no governor or turbo controls. Other hosts must accept the requested settings.
unpinned=$(cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor 2>/dev/null | grep -v -x performance | sort | uniq -c | tr '\n' ' ')
turbo=$(cat /sys/devices/system/cpu/intel_pstate/no_turbo 2>/dev/null || echo 1)
if [ -n "$unpinned" ] || [ "$turbo" != "1" ]; then
    if [ "__ALLOW_NONCONFORMING__" = "yes" ]; then
        log "WARN the CPU is not pinned (governors: ${unpinned:-performance}, no_turbo=$turbo); these results are not reportable"
    else
        fatal "the CPU is not pinned (governors: ${unpinned:-performance}, no_turbo=$turbo); --allow-nonconforming-host runs anyway"
    fi
fi

log "downloading from __STAGE__/"
aws s3 cp --recursive --no-progress --exclude host.sh __STAGE__/ $WORK/stage/ | sed 's/^/    /'
for side in __SIDES__; do [ -s $WORK/stage/bundles/$side.tar.gz ] || fatal "the $side bundle did not arrive from S3"; done

for side in __SIDES__; do
    log "building $side"
    mkdir -p $WORK/src/$side
    tar -xzf $WORK/stage/bundles/$side.tar.gz -C $WORK/src/$side || fatal "cannot extract the $side bundle"
    # The bundle contains the resolved lockfile, so --locked builds the same crates.
    (cd $WORK/src/$side/aws/ocs-benchmark/harness && CARGO_TARGET_DIR=$WORK/target/$side cargo build --release --locked) \
        > $WORK/logs/build-$side.log 2>&1 || { tail -n 30 $WORK/logs/build-$side.log | sed 's/^/    /'; fatal "building $side failed"; }
    cp $WORK/target/$side/release/ocs-benchmark $WORK/bin/ocs-benchmark-$side
done
# Use the current side's fixture server for both sides to exclude the server from the comparison.
cp $WORK/target/current/release/ocs-fixture-server $WORK/bin/ocs-fixture-server
if [ "__DIAL9__" = "yes" ]; then
    log "building current with dial9 (tokio_unstable, frame pointers)"
    (cd $WORK/src/current/aws/ocs-benchmark/harness \
        && RUSTFLAGS="--cfg tokio_unstable -C force-frame-pointers=yes" CARGO_TARGET_DIR=$WORK/target/current-dial9 \
           cargo build --release --locked --features dial9) \
        > $WORK/logs/build-current-dial9.log 2>&1 || { tail -n 30 $WORK/logs/build-current-dial9.log | sed 's/^/    /'; fatal "building the dial9 binary failed"; }
    cp $WORK/target/current-dial9/release/ocs-benchmark $WORK/bin/ocs-benchmark-current-dial9
fi

failures=0
for sample in $(seq 1 __SAMPLES__); do
    # Alternate the first side in each sample.
    sides="__SIDES__"
    [ $((sample % 2)) -eq 0 ] && sides=$(echo $sides | tr ' ' '\n' | tac | tr '\n' ' ')
    for mode in __MODES__; do
        for side in $sides; do
            out=$RESULTS/$mode/$side/sample$sample.json
            name=$mode-$side-sample$sample
            mkdir -p "$(dirname "$out")"
            transport=""
            [ "$mode" = "https" ] && transport="--fixture-server-bin $WORK/bin/ocs-fixture-server"
            log "$mode $side sample $sample"
            if env -u AWS_REGION -u AWS_DEFAULT_REGION $WORK/bin/ocs-benchmark-$side --mode $mode $transport __BENCH_ARGS__ \
                   --instance-type __INSTANCE_TYPE__ --notes "metal run __RUN_ID__, $mode $side sample $sample" \
                   --output "$out" > $WORK/logs/$name.log 2>&1 && [ -s "$out" ]; then
                grep -E "Overall|CPU/wall" $WORK/logs/$name.log | sed 's/^/    /'
            else
                log "FAIL $name (see logs/$name.log)"
                tail -n 20 $WORK/logs/$name.log | sed 's/^/    /'
                failures=$((failures + 1))
            fi
        done
    done
done

if [ "__DIAL9__" = "yes" ]; then
    # Enable perf events only after all measured samples finish.
    sysctl -w kernel.perf_event_paranoid=1 > /dev/null 2>&1
    for mode in __MODES__; do
        # AL2023 uses tmpfs for /tmp. Store traces on disk to avoid benchmark memory contention.
        dir=$TRACES/$mode
        mkdir -p $dir
        transport=""
        [ "$mode" = "https" ] && transport="--fixture-server-bin $WORK/bin/ocs-fixture-server"
        log "dial9 traced pass, $mode (not a measurement)"
        if env -u AWS_REGION -u AWS_DEFAULT_REGION $WORK/bin/ocs-benchmark-current-dial9 --mode $mode $transport __BENCH_ARGS__ __DIAL9_ARGS__ --instance-type __INSTANCE_TYPE__ \
               --notes "metal run __RUN_ID__, dial9 traced $mode pass" --dial9-trace-dir $dir --output $dir/traced-run.json \
               > $WORK/logs/dial9-$mode.log 2>&1; then
            log "    $(du -sh $dir | cut -f1) of traces"
        else
            log "FAIL dial9 $mode (see logs/dial9-$mode.log)"
            tail -n 20 $WORK/logs/dial9-$mode.log | sed 's/^/    /'
            failures=$((failures + 1))
        fi
    done
    log "uploading traces to __RESULTS_URI__/traces/"
    aws s3 cp --recursive --no-progress $TRACES __RESULTS_URI__/traces/ > $WORK/logs/upload-traces.log 2>&1 \
        || { log "FAIL uploading traces"; failures=$((failures + 1)); }
fi

expected=$(find $RESULTS -type f | wc -l | tr -d ' ')
echo $expected > $WORK/RESULT_COUNT
log "uploading $expected result file(s) to __RESULTS_URI__/results/"
if ! aws s3 cp --recursive --no-progress $RESULTS __RESULTS_URI__/results/ > $WORK/logs/upload.log 2>&1; then
    log "FAIL uploading results"
    tail -n 20 $WORK/logs/upload.log | sed 's/^/    /'
    failures=$((failures + 1))
fi
uploaded=$(aws s3 ls --recursive __RESULTS_URI__/results/ 2>/dev/null | wc -l | tr -d ' ')
if [ "$uploaded" != "$expected" ]; then
    log "FAIL only $uploaded of $expected result file(s) are in S3; they remain under $RESULTS on this host"
    failures=$((failures + 1))
fi
aws s3 cp --recursive --no-progress $WORK/logs __RESULTS_URI__/logs/ > /dev/null 2>&1 || log "WARN could not upload logs"
aws s3 cp --no-progress $WORK/progress.log __RESULTS_URI__/progress.log > /dev/null 2>&1 || true
log "done, failures=$failures"
echo $failures > $WORK/DONE
"""


def log(message: str) -> None:
    print("[%s] %s" % (time.strftime("%H:%M:%S"), message), flush=True)


def fail(message: str) -> None:
    raise SystemExit("error: " + message)


def compact(instance_type: str) -> str:
    return re.sub(r"[^a-z0-9]", "", instance_type.lower())


def default_rust_toolchain() -> str:
    """Return the toolchain from rust-toolchain.toml."""
    try:
        with open(os.path.join(REPO_ROOT, "rust-toolchain.toml"), encoding="utf-8") as handle:
            match = re.search(r'^channel\s*=\s*"([^"]+)"', handle.read(), re.MULTILINE)
            return match.group(1) if match else DEFAULT_RUST_TOOLCHAIN
    except OSError:
        return DEFAULT_RUST_TOOLCHAIN


def parse_args(argv: List[str]) -> argparse.Namespace:
    argv = list(argv)
    command = "run"
    if argv and argv[0] in ("run", "setup-infra", "cleanup"):
        command = argv.pop(0)

    parser = argparse.ArgumentParser(
        prog="run-metal-benchmarks.py [run|setup-infra|cleanup]",
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter)
    aws = parser.add_argument_group("AWS")
    aws.add_argument("--region", default=DEFAULT_REGION, help="create the host in this Region (default: %(default)s)")
    aws.add_argument("--profile", default=None, help="use this AWS credentials profile (default: environment)")
    aws.add_argument("--bucket", default=None, help="use this S3 bucket for staging and results (default: perf-comparison-temp-<account-id>)")
    aws.add_argument("--prefix", default=DEFAULT_PREFIX, help="use this S3 key prefix and append <arch>/<run-id>/ (default: %(default)s)")
    aws.add_argument("--instance-profile", default=DEFAULT_INSTANCE_PROFILE,
                     help="use this IAM instance profile with SSM core and bucket access (default: %(default)s)")

    host = parser.add_argument_group("host")
    host.add_argument("--instance-type", default=DEFAULT_INSTANCE_TYPE, help="use m7i.metal-24xl (x86) or m7g.metal (Graviton) (default: %(default)s)")
    host.add_argument("--subnet-id", default=None, help="create the host in this subnet instead of the default VPC")
    host.add_argument("--no-public-ip", action="store_true",
                      help="do not use a public IP. The subnet needs NAT for rustup and crates.io, plus SSM and S3 access")
    host.add_argument("--rust-toolchain", default=default_rust_toolchain(),
                      help="build both sides with this toolchain (default: %(default)s from rust-toolchain.toml)")
    host.add_argument("--max-hours", type=float, default=6.0,
                      help="terminate the host after this many hours (default: %(default)s)")

    bench = parser.add_argument_group("benchmark")
    bench.add_argument("--current-bundle", default=None, help="measure this source bundle (default: create it from the working tree)")
    bench.add_argument("--baseline-bundle", default=None, help="measure this baseline bundle interleaved with current")
    bench.add_argument("--baseline-ref", default=None, help="create the baseline bundle from this commit, for example 3913f6112")
    bench.add_argument("--skip-build", action="store_true", help="use bundles in aws/ocs-benchmark/build/bundles")
    bench.add_argument("--skip-verify", action="store_true",
                       help="do not build and test each bundle locally before upload")
    bench.add_argument("--modes", default="stub,https", help="run these comma-separated modes: stub, https (default: %(default)s)")
    bench.add_argument("--samples", type=int, default=3, help="run this many interleaved process invocations per side and mode (default: %(default)s)")
    bench.add_argument("--bench-args", default="", help="pass these extra arguments to each run, for example \"--protocol rpcv2Cbor\"")
    bench.add_argument("--dial9", action="store_true",
                       help="after measurement, record and upload one dial9 trace of current for each mode")
    bench.add_argument("--dial9-args", default="", help="pass these extra arguments only to the traced pass, for example \"--filter PutItem\"")

    flow = parser.add_argument_group("flow")
    flow.add_argument("--outdir", default=DEFAULT_OUTDIR, help="store local results and state here (default: %(default)s)")
    flow.add_argument("--run-id", default=None, help="set the run ID instead of generating one")
    flow.add_argument("--poll-seconds", type=int, default=60, help="poll the host at this interval in seconds (default: %(default)s)")
    flow.add_argument("--keep-instance", action="store_true", help="do not terminate the instance")
    flow.add_argument("--instance-id", default=None, help="for cleanup, terminate this instance instead of the instance in the state file")
    flow.add_argument("--allow-nonconforming-host", action="store_true",
                      help="permit a nonmetal or unpinned host for script tests. Never report its results")
    flow.add_argument("--dry-run", action="store_true", help="print the plan without building or creating a host")

    args = parser.parse_args(argv)
    args.command = command
    if args.samples < 1:
        parser.error("--samples must be at least 1")
    if not math.isfinite(args.max_hours) or args.max_hours <= 0:
        parser.error("--max-hours must be finite and positive")
    if args.poll_seconds < 1:
        parser.error("--poll-seconds must be at least 1")
    if not re.fullmatch(r"[A-Za-z0-9._-]+", args.rust_toolchain):
        parser.error("--rust-toolchain must be a toolchain name such as 1.94.1")
    if args.run_id is not None and not re.fullmatch(r"[A-Za-z0-9._-]+", args.run_id):
        parser.error("--run-id may only hold letters, digits, dots, dashes and underscores")
    # The root host script receives both values.
    if not re.fullmatch(r"[A-Za-z0-9._/-]+", args.prefix) or ".." in args.prefix:
        parser.error("--prefix may only hold letters, digits, dots, dashes, underscores and slashes")
    if args.bucket is not None and not re.fullmatch(r"[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]", args.bucket):
        parser.error("--bucket is not a valid S3 bucket name")
    if args.baseline_bundle and args.baseline_ref:
        parser.error("--baseline-bundle and --baseline-ref are two ways to say the same thing; give one")
    args.mode_list = [m.strip() for m in args.modes.split(",") if m.strip()]
    if not args.mode_list or any(m not in MODES for m in args.mode_list) or len(set(args.mode_list)) != len(args.mode_list):
        parser.error("--modes takes stub, https or stub,https")
    args.bench_arg_list = shlex.split(args.bench_args) if args.bench_args else []
    args.dial9_arg_list = shlex.split(args.dial9_args) if args.dial9_args else []
    allowed = SELECTION_ARGS + (MEASUREMENT_ARGS if args.allow_nonconforming_host else ())
    for given in args.bench_arg_list + args.dial9_arg_list:
        if given.startswith("-") and given.split("=", 1)[0] not in allowed:
            parser.error("%s is not allowed in --bench-args or --dial9-args; they take %s%s"
                         % (given, ", ".join(SELECTION_ARGS),
                            "" if args.allow_nonconforming_host else
                            " (measurement options need --allow-nonconforming-host)"))
    if args.dial9_arg_list and not args.dial9:
        parser.error("--dial9-args needs --dial9")
    return args


def has_baseline(args: argparse.Namespace) -> bool:
    return bool(args.baseline_bundle or args.baseline_ref)


def host_script(args: argparse.Namespace, run_id: str, stage_uri: str, results_uri: str, sides: List[str]) -> str:
    replacements = {
        "__WORK__": HOST_WORK_DIR,
        "__RUST_TOOLCHAIN__": args.rust_toolchain,
        "__STAGE__": stage_uri,
        "__RESULTS_URI__": results_uri,
        "__SAMPLES__": str(args.samples),
        "__SIDES__": " ".join(sides),
        "__MODES__": " ".join(args.mode_list),
        "__DIAL9_ARGS__": shlex.join(args.dial9_arg_list),
        "__DIAL9__": "yes" if args.dial9 else "no",
        "__ALLOW_NONCONFORMING__": "yes" if args.allow_nonconforming_host else "no",
        "__BENCH_ARGS__": shlex.join(args.bench_arg_list),
        "__INSTANCE_TYPE__": shlex.quote(args.instance_type),
        "__RUN_ID__": run_id,
    }
    script = HOST_SCRIPT
    for key, value in replacements.items():
        script = script.replace(key, value)
    return script


class MetalRun:

    def __init__(self, args: argparse.Namespace):
        if boto3 is None:
            fail("boto3 is required: pip install boto3")
        self.args = args
        self.session = boto3.Session(profile_name=args.profile, region_name=args.region)
        self.ec2 = self.session.client("ec2")
        self.ssm = self.session.client("ssm")
        self.s3 = self.session.client("s3")
        self.sts = self.session.client("sts")
        self.iam = self.session.client("iam")
        self.arch: Optional[str] = None
        self.ami: Optional[str] = None
        self.bucket: Optional[str] = args.bucket
        self.instance_id: Optional[str] = None
        self.run_id = args.run_id or "%s-%s" % (time.strftime("%Y%m%d-%H%M%S", time.gmtime()), compact(args.instance_type))
        self.bundles: Dict[str, str] = {}
        self.outdir = os.path.join(args.outdir, self.run_id)
        self.state_path = os.path.join(args.outdir, STATE_FILE)
        self.terminated = False
        self.launched_at: Optional[float] = None
        self.host_result_count: Optional[int] = None
        self.launch_requested = False

    @property
    def s3_prefix(self) -> str:
        return "%s/%s/%s" % (self.args.prefix.strip("/"), self.arch, self.run_id)

    @property
    def s3_uri(self) -> str:
        return "s3://%s/%s" % (self.bucket, self.s3_prefix)

    @property
    def sides(self) -> List[str]:
        return ["baseline", "current"] if has_baseline(self.args) else ["current"]

    def ssm_run(self, commands: List[str], comment: str, timeout_seconds: int = 3600) -> Tuple[str, str]:
        sent = None
        for attempt in range(12):
            try:
                sent = self.ssm.send_command(
                    InstanceIds=[self.instance_id],
                    DocumentName="AWS-RunShellScript",
                    Comment=comment[:100],
                    Parameters={"commands": commands, "executionTimeout": [str(timeout_seconds)]},
                    TimeoutSeconds=120)
                break
            except ClientError as error:
                if error.response["Error"]["Code"] == "InvalidInstanceId" and attempt < 11:
                    time.sleep(10)
                    continue
                raise
        command_id = sent["Command"]["CommandId"]
        while True:
            time.sleep(3)
            try:
                invocation = self.ssm.get_command_invocation(CommandId=command_id, InstanceId=self.instance_id)
            except ClientError as error:
                if error.response["Error"]["Code"] == "InvocationDoesNotExist":
                    continue
                raise
            if invocation["Status"] not in ("Pending", "InProgress", "Delayed"):
                return invocation["Status"], invocation.get("StandardOutputContent", "") + invocation.get("StandardErrorContent", "")

    def instance_state(self) -> str:
        try:
            reservations = self.ec2.describe_instances(InstanceIds=[self.instance_id])["Reservations"]
            return reservations[0]["Instances"][0]["State"]["Name"]
        except (ClientError, IndexError, KeyError):
            return "unknown"

    def write_state(self, phase: str) -> None:
        os.makedirs(self.args.outdir, exist_ok=True)
        state = {"instance_id": self.instance_id, "region": self.args.region, "profile": self.args.profile,
                 "run_id": self.run_id, "bucket": self.bucket, "s3_uri": self.s3_uri, "outdir": self.outdir,
                 "phase": phase, "launched_at": self.launched_at}
        with open(self.state_path, "w", encoding="utf-8") as handle:
            json.dump(state, handle, indent=2)

    def clear_state(self) -> None:
        """Remove state unless it identifies a different instance."""
        recorded = load_state(self.args.outdir)
        if recorded and recorded.get("instance_id") not in (None, self.instance_id):
            log("  state file %s records %s, not %s; keeping it" % (self.state_path, recorded.get("instance_id"), self.instance_id))
            return
        try:
            os.remove(self.state_path)
        except OSError:
            pass

    def preflight(self) -> None:
        log("preflight")
        account = self.sts.get_caller_identity()["Account"]
        self.bucket = self.bucket or "perf-comparison-temp-%s" % account
        try:
            self.s3.head_bucket(Bucket=self.bucket)
        except ClientError as error:
            fail("S3 bucket %s is not accessible (%s). Run `setup-infra` or pass --bucket."
                 % (self.bucket, error.response["Error"]["Code"]))
        try:
            self.iam.get_instance_profile(InstanceProfileName=self.args.instance_profile)
        except ClientError as error:
            if error.response["Error"]["Code"] == "NoSuchEntity":
                fail("instance profile %s does not exist. Run `setup-infra` or pass --instance-profile." % self.args.instance_profile)
            log("  warning: cannot read instance profile %s (%s); continuing" % (self.args.instance_profile, error.response["Error"]["Code"]))
        types = self.ec2.describe_instance_types(InstanceTypes=[self.args.instance_type])["InstanceTypes"]
        if not types:
            fail("unknown instance type %s" % self.args.instance_type)
        self.arch = "arm64" if "arm64" in types[0]["ProcessorInfo"]["SupportedArchitectures"] else "x86_64"
        if not types[0].get("BareMetal", False):
            if not self.args.allow_nonconforming_host:
                fail("%s is not a bare-metal instance type, so its results are not comparable; "
                     "--allow-nonconforming-host runs anyway" % self.args.instance_type)
            log("  warning: %s is not a bare-metal instance type; these results are not reportable" % self.args.instance_type)
        if not self.ec2.describe_instance_type_offerings(
                Filters=[{"Name": "instance-type", "Values": [self.args.instance_type]}])["InstanceTypeOfferings"]:
            fail("%s is not offered in %s" % (self.args.instance_type, self.args.region))
        self.ami = self.ssm.get_parameter(Name=AMI_PARAMETERS[self.arch])["Parameter"]["Value"]
        if not self.args.subnet_id and not self.ec2.describe_vpcs(Filters=[{"Name": "isDefault", "Values": ["true"]}])["Vpcs"]:
            fail("no default VPC in %s; pass --subnet-id" % self.args.region)
        # Reject a run ID that can mix this run with existing results.
        for kind in ("results", "traces"):
            if self.s3.list_objects_v2(Bucket=self.bucket, Prefix="%s/%s/" % (self.s3_prefix, kind),
                                       MaxKeys=1).get("KeyCount", 0):
                fail("%s/%s/ already holds objects; choose another --run-id" % (self.s3_uri, kind))
        if os.path.exists(os.path.join(self.outdir, "results")):
            fail("%s already holds results; choose another --run-id" % self.outdir)
        log("  account %s, region %s, %s (%s), AMI %s" % (account, self.args.region, self.args.instance_type, self.arch, self.ami))
        log("  bucket s3://%s, prefix %s" % (self.bucket, self.s3_prefix))
        log("  modes %s, samples %d, baseline %s, dial9 %s, rust %s, bench args %s"
            % (",".join(self.args.mode_list), self.args.samples, "yes" if has_baseline(self.args) else "no",
               "yes" if self.args.dial9 else "no", self.args.rust_toolchain, shlex.join(self.args.bench_arg_list) or "(none)"))
        cost = HOURLY_COST.get(self.args.instance_type)
        if cost:
            log("  cost about $%.2f/hour; dead-man shutdown after %.1f hours" % (cost, self.args.max_hours))

    def make_bundle(self, name: str, ref: Optional[str]) -> str:
        path = os.path.join(BUNDLE_DIR, name + ".tar.gz")
        if not self.args.skip_build:
            command = [sys.executable, MAKE_BUNDLE, "--name", name, "--out", path]
            if ref:
                command += ["--ref", ref]
            if not self.args.skip_verify:
                command += ["--verify"]
            log("making the %s bundle%s" % (name, " from %s" % ref if ref else ""))
            subprocess.run(command, check=True)
        return path

    def build(self) -> None:
        self.bundles["current"] = self.args.current_bundle or self.make_bundle("current", None)
        if has_baseline(self.args):
            self.bundles["baseline"] = self.args.baseline_bundle or self.make_bundle("baseline", self.args.baseline_ref)
        for side, path in self.bundles.items():
            if not os.path.isfile(path):
                fail("%s bundle not found at %s" % (side, path))
            log("  %s bundle: %s (%.1f MB)" % (side, path, os.path.getsize(path) / 1e6))
        if "baseline" in self.bundles and os.path.samefile(self.bundles["baseline"], self.bundles["current"]):
            fail("the baseline bundle is the same file as the current bundle")

    def stage(self) -> None:
        log("staging to %s/stage/" % self.s3_uri)
        for side, path in self.bundles.items():
            self.s3.upload_file(path, self.bucket, "%s/stage/bundles/%s.tar.gz" % (self.s3_prefix, side))
        script = host_script(self.args, self.run_id, "%s/stage" % self.s3_uri, self.s3_uri, self.sides)
        self.s3.put_object(Bucket=self.bucket, Key="%s/stage/host.sh" % self.s3_prefix, Body=script.encode("utf-8"))
        os.makedirs(self.outdir, exist_ok=True)
        with open(os.path.join(self.outdir, "host.sh"), "w", encoding="utf-8") as handle:
            handle.write(script)

    def launch(self) -> None:
        root_device = self.ec2.describe_images(ImageIds=[self.ami])["Images"][0]["RootDeviceName"]
        minutes = max(1, int(self.args.max_hours * 60))
        params = dict(
            ImageId=self.ami, InstanceType=self.args.instance_type, MinCount=1, MaxCount=1,
            IamInstanceProfile={"Name": self.args.instance_profile},
            InstanceInitiatedShutdownBehavior="terminate",
            UserData="#!/bin/bash\nshutdown -h +%d 'smithy-rs benchmark dead-man switch'\n" % minutes,
            MetadataOptions={"HttpTokens": "required", "HttpEndpoint": "enabled"},
            BlockDeviceMappings=[{"DeviceName": root_device,
                                  "Ebs": {"VolumeSize": 100, "VolumeType": "gp3", "DeleteOnTermination": True}}],
            TagSpecifications=[{"ResourceType": "instance", "Tags": [
                {"Key": "Name", "Value": "smithy-rs-benchmark-%s" % self.run_id},
                {"Key": "ManagedBy", "Value": TAG_MANAGED_BY},
                {"Key": "RunId", "Value": self.run_id}]}],
        )
        if self.args.subnet_id or self.args.no_public_ip:
            interface = {"DeviceIndex": 0, "AssociatePublicIpAddress": not self.args.no_public_ip}
            if self.args.subnet_id:
                interface["SubnetId"] = self.args.subnet_id
            params["NetworkInterfaces"] = [interface]
        log("launching %s (no key pair, SSM only)" % self.args.instance_type)
        self.launch_requested = True
        try:
            self.instance_id = self.ec2.run_instances(**params)["Instances"][0]["InstanceId"]
        except ClientError as error:
            fail("could not launch %s: %s" % (self.args.instance_type, error))
        self.launched_at = time.time()
        self.write_state("launched")
        log("  %s launched; state file %s" % (self.instance_id, self.state_path))

    def wait_for_ssm(self) -> None:
        log("waiting for the instance to boot and the SSM agent to come online (metal takes a while)")
        self.ec2.get_waiter("instance_running").wait(InstanceIds=[self.instance_id], WaiterConfig={"Delay": 15, "MaxAttempts": 80})
        deadline = time.time() + SSM_ONLINE_TIMEOUT_SECONDS
        while time.time() < deadline:
            info = self.ssm.describe_instance_information(
                Filters=[{"Key": "InstanceIds", "Values": [self.instance_id]}])["InstanceInformationList"]
            if info and info[0].get("PingStatus") == "Online":
                log("  SSM online after %d s" % (time.time() - self.launched_at))
                return
            state = self.instance_state()
            if state in ("shutting-down", "terminated", "stopped"):
                fail("instance %s is %s before SSM came online" % (self.instance_id, state))
            time.sleep(15)
        fail("SSM agent did not come online within %d minutes; check the instance profile and network egress"
             % (SSM_ONLINE_TIMEOUT_SECONDS // 60))

    def start_run(self) -> None:
        log("starting the host script (detached; progress is polled every %d s)" % self.args.poll_seconds)
        status, output = self.ssm_run([
            "set -e",
            "mkdir -p %s" % HOST_WORK_DIR,
            "aws s3 cp %s/stage/host.sh %s/host.sh" % (self.s3_uri, HOST_WORK_DIR),
            "chmod +x %s/host.sh" % HOST_WORK_DIR,
            "rm -f %s/DONE" % HOST_WORK_DIR,
            "nohup setsid %s/host.sh > %s/host.out 2>&1 < /dev/null &" % (HOST_WORK_DIR, HOST_WORK_DIR),
            "sleep 2",
            "pgrep -f '%s/host.sh' > /dev/null && echo 'host script started' || (cat %s/host.out; exit 1)"
            % (HOST_WORK_DIR, HOST_WORK_DIR),
        ], "smithy-rs benchmark run", timeout_seconds=120)
        if status != "Success":
            fail("could not start the host script: %s" % output.strip())
        self.write_state("running")

    def poll(self) -> Tuple[str, str]:
        # Check the process before DONE to avoid reporting a normal exit as an incomplete run.
        return self.ssm_run([
            "pgrep -f '%s/host.sh' > /dev/null && echo running || echo stopped" % HOST_WORK_DIR,
            "echo ---DONE---",
            "cat %s/DONE 2>/dev/null || true" % HOST_WORK_DIR,
            "echo ---COUNT---",
            "cat %s/RESULT_COUNT 2>/dev/null || true" % HOST_WORK_DIR,
            "echo ---PROGRESS---",
            # SSM truncates long output. Poll the tail and upload the complete log at the end.
            "wc -l < %s/progress.log 2>/dev/null || echo 0" % HOST_WORK_DIR,
            "tail -n 60 %s/progress.log 2>/dev/null || true" % HOST_WORK_DIR,
        ], "smithy-rs benchmark poll", timeout_seconds=60)

    def await_run(self) -> int:
        printed = 0
        errors = 0
        while True:
            try:
                status, output = self.poll()
                errors = 0
            except Exception as error:  # Throttling or a dropped connection does not stop the host.
                errors += 1
                if errors > 10:
                    raise
                log("  poll failed (%s); retrying" % error)
                time.sleep(self.args.poll_seconds)
                continue
            if status != "Success":
                state = self.instance_state()
                if state != "running":
                    fail("instance is %s; the dead-man switch (--max-hours) may have fired" % state)
                log("  poll returned %s; retrying" % status)
                time.sleep(self.args.poll_seconds)
                continue
            process, sentinel, count, progress = split_poll(output)
            printed = print_new_progress(progress, printed)
            if sentinel:
                failures = int(sentinel)
                self.host_result_count = int(count) if count.isdigit() else None
                log("host run complete, %d failure(s)" % failures)
                return failures
            if "stopped" in process:
                _, diagnostics = self.ssm_run(["tail -n 40 %s/host.out 2>/dev/null" % HOST_WORK_DIR],
                                              "smithy-rs benchmark diagnostics", timeout_seconds=60)
                fail("the host script died before writing DONE; host output:\n%s" % diagnostics)
            time.sleep(self.args.poll_seconds)

    @property
    def expected_results(self) -> int:
        """Return the number of result files to retrieve."""
        planned = self.args.samples * len(self.sides) * len(self.args.mode_list)
        return planned if self.host_result_count is None else min(planned, self.host_result_count)

    def download(self, what: str) -> Tuple[str, int]:
        """Download <run>/<what>/ and return the local directory and file count."""
        target = os.path.join(self.outdir, what)
        prefix = "%s/%s/" % (self.s3_prefix, what)
        count = 0
        for page in self.s3.get_paginator("list_objects_v2").paginate(Bucket=self.bucket, Prefix=prefix):
            for obj in page.get("Contents", []):
                relative = obj["Key"][len(prefix):]
                if not relative or relative.endswith("/"):
                    continue
                local = os.path.join(target, relative)
                os.makedirs(os.path.dirname(local), exist_ok=True)
                self.s3.download_file(self.bucket, obj["Key"], local)
                count += 1
        return target, count

    def retrieve(self) -> Tuple[str, int]:
        log("retrieving %s/results/" % self.s3_uri)
        target, count = self.download("results")
        log("  %d of %d expected result file(s) in %s; logs stay under %s/logs/" % (count, self.expected_results, target, self.s3_uri))
        return target, count

    def retrieve_all(self) -> str:
        """Retrieve results and retry the host upload one time."""
        target, count = self.retrieve()
        if count < self.expected_results:
            log("re-uploading from the host and retrying")
            self.ssm_run(["aws s3 cp --recursive --no-progress %s/results %s/results/" % (HOST_WORK_DIR, self.s3_uri)],
                         "smithy-rs benchmark re-upload", timeout_seconds=600)
            target, count = self.retrieve()
        if count < self.expected_results:
            self.args.keep_instance = True
            fail("retrieved %d of %d result files. The instance is KEPT so the rest can be fetched from %s/results "
                 "on the host (SSM session); terminate it afterwards with `cleanup`. The dead-man switch still fires "
                 "after %.1f hours." % (count, self.expected_results, HOST_WORK_DIR, self.args.max_hours))
        return target

    def find_launched_instance(self) -> Optional[str]:
        """Find this run's instance after an interrupted launch."""
        try:
            reservations = self.ec2.describe_instances(Filters=[
                {"Name": "tag:RunId", "Values": [self.run_id]},
                {"Name": "tag:ManagedBy", "Values": [TAG_MANAGED_BY]},
                {"Name": "instance-state-name", "Values": ["pending", "running"]}])["Reservations"]
        except ClientError:
            return None
        ids = [instance["InstanceId"] for reservation in reservations for instance in reservation["Instances"]]
        return ids[0] if ids else None

    def terminate(self) -> None:
        if not self.instance_id and self.launch_requested and not self.terminated:
            time.sleep(5)  # An interrupted launch can take time to appear.
            self.instance_id = self.find_launched_instance()
        if self.terminated or not self.instance_id:
            return
        if self.args.keep_instance:
            log("KEEPING instance %s as requested. It costs money until you terminate it: "
                "python3 aws/ocs-benchmark/scripts/run-metal-benchmarks.py cleanup --instance-id %s --region %s"
                % (self.instance_id, self.instance_id, self.args.region))
            return
        log("terminating %s" % self.instance_id)
        try:
            self.ec2.terminate_instances(InstanceIds=[self.instance_id])
        except ClientError as error:
            if error.response["Error"]["Code"] != "InvalidInstanceID.NotFound":
                fail("termination of %s failed: %s; retained state at %s for `cleanup`"
                     % (self.instance_id, error, self.state_path))
            self.terminated = True
            self.clear_state()
            return
        for _ in range(12):
            if self.instance_state() in ("shutting-down", "terminated"):
                break
            time.sleep(5)
        state = self.instance_state()
        log("  %s is %s" % (self.instance_id, state))
        if state not in ("shutting-down", "terminated"):
            fail("termination of %s was not confirmed; retained state at %s for `cleanup`"
                 % (self.instance_id, self.state_path))
        self.terminated = True
        self.clear_state()

    def execute(self) -> int:
        self.install_signal_handlers()
        try:
            self.preflight()
            if self.args.dry_run:
                log("dry run: nothing built or launched. The host would run:")
                print(host_script(self.args, self.run_id, "%s/stage" % self.s3_uri, self.s3_uri, self.sides))
                return 0
            self.build()
            self.stage()
            self.launch()
            self.wait_for_ssm()
            self.start_run()
            failures = self.await_run()
            results = self.retrieve_all()
            log("results: %s (also %s/)" % (results, self.s3_uri))
            if failures:
                log("%d sample(s) or step(s) FAILED on the host; this run is incomplete, do not compare it. "
                    "See %s/logs/ and %s/progress.log" % (failures, self.s3_uri, self.s3_uri))
            if self.args.dial9:
                traces, count = self.download("traces")
                log("dial9 traces: %d file(s) in %s (also %s/traces/)" % (count, traces, self.s3_uri))
                log("  view: cargo install --locked dial9 --features cli && dial9 serve --local-dir %s/<mode>" % traces)
            if has_baseline(self.args) and not failures:
                for mode in self.args.mode_list:
                    log("compare: python3 aws/ocs-benchmark/scripts/compare-ocs.py --baseline %s/%s/baseline/*.json "
                        "--current %s/%s/current/*.json --out results/smithy-rs/%s_%s_ocs_results"
                        % (results, mode, results, mode, mode, compact(self.args.instance_type)))
            return 1 if failures else 0
        finally:
            self.terminate()

    def install_signal_handlers(self) -> None:
        def handler(signum, _frame):
            raise SystemExit("interrupted by signal %d" % signum)
        # Handle SIGHUP so a dropped SSH session does not leave the instance running.
        for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(signum, handler)


def split_poll(output: str) -> Tuple[str, str, str, str]:
    """Split poll output into process state, DONE, result count, and progress."""
    process, _, rest = output.partition("---DONE---")
    sentinel, _, rest = rest.partition("---COUNT---")
    count, _, progress = rest.partition("---PROGRESS---")
    return process.strip(), sentinel.strip(), count.strip(), progress


def print_new_progress(progress: str, printed: int) -> int:
    """Log new progress lines from `<total line count>\\n<last lines>` and return the total."""
    lines = progress.strip().splitlines()
    if not lines:
        return printed
    try:
        total = int(lines[0].strip())
    except ValueError:
        return printed
    tail = lines[1:]
    new = min(max(total - printed, 0), len(tail))
    if total - printed > len(tail):
        log("  host ... (%d earlier line(s) are in progress.log)" % (total - printed - len(tail)))
    for line in tail[len(tail) - new:] if new else []:
        log("  host " + line)
    return max(total, printed)


def load_state(outdir: str) -> Optional[dict]:
    path = os.path.join(outdir, STATE_FILE)
    if not os.path.isfile(path):
        return None
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def setup_infra(args: argparse.Namespace) -> int:
    if boto3 is None:
        fail("boto3 is required: pip install boto3")
    session = boto3.Session(profile_name=args.profile, region_name=args.region)
    account = session.client("sts").get_caller_identity()["Account"]
    bucket = args.bucket or "perf-comparison-temp-%s" % account
    s3 = session.client("s3")
    iam = session.client("iam")
    role = args.instance_profile

    log("S3 bucket %s" % bucket)
    try:
        create = {"Bucket": bucket}
        if args.region != "us-east-1":
            create["CreateBucketConfiguration"] = {"LocationConstraint": args.region}
        s3.create_bucket(**create)
        log("  created")
    except ClientError as error:
        if error.response["Error"]["Code"] not in ("BucketAlreadyOwnedByYou", "BucketAlreadyExists"):
            raise
        log("  exists")
    s3.put_public_access_block(Bucket=bucket, PublicAccessBlockConfiguration={
        "BlockPublicAcls": True, "IgnorePublicAcls": True, "BlockPublicPolicy": True, "RestrictPublicBuckets": True})

    log("IAM role %s (EC2 trust, SSM core, read/write under s3://%s/%s/)" % (role, bucket, args.prefix.strip("/")))
    trust = {"Version": "2012-10-17", "Statement": [{
        "Effect": "Allow", "Principal": {"Service": "ec2.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
    try:
        iam.create_role(RoleName=role, AssumeRolePolicyDocument=json.dumps(trust),
                        Description="smithy-rs benchmark host: SSM + results bucket",
                        Tags=[{"Key": "ManagedBy", "Value": TAG_MANAGED_BY}])
        log("  created")
    except ClientError as error:
        if error.response["Error"]["Code"] != "EntityAlreadyExists":
            raise
        log("  exists")
    iam.attach_role_policy(RoleName=role, PolicyArn=SSM_MANAGED_POLICY)
    # Limit access to this prefix because other benchmarks can share the bucket.
    prefix = args.prefix.strip("/")
    bucket_policy = {"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Action": ["s3:GetObject", "s3:PutObject"], "Resource": "arn:aws:s3:::%s/%s/*" % (bucket, prefix)},
        {"Effect": "Allow", "Action": ["s3:ListBucket"], "Resource": "arn:aws:s3:::%s" % bucket,
         "Condition": {"StringLike": {"s3:prefix": ["%s/*" % prefix]}}},
        {"Effect": "Allow", "Action": ["s3:GetBucketLocation"], "Resource": "arn:aws:s3:::%s" % bucket},
    ]}
    iam.put_role_policy(RoleName=role, PolicyName="SmithyRsBenchmarkBucketAccess", PolicyDocument=json.dumps(bucket_policy))

    log("instance profile %s" % role)
    try:
        iam.create_instance_profile(InstanceProfileName=role, Tags=[{"Key": "ManagedBy", "Value": TAG_MANAGED_BY}])
        log("  created")
    except ClientError as error:
        if error.response["Error"]["Code"] != "EntityAlreadyExists":
            raise
        log("  exists")
    try:
        iam.add_role_to_instance_profile(InstanceProfileName=role, RoleName=role)
    except ClientError as error:
        if error.response["Error"]["Code"] != "LimitExceeded":
            raise
    log("done. IAM changes take about ten seconds to propagate before the first launch.")
    log("run: python3 aws/ocs-benchmark/scripts/run-metal-benchmarks.py --bucket %s --instance-profile %s --dry-run" % (bucket, role))
    return 0


def main(argv: List[str]) -> int:
    args = parse_args(argv)
    if args.command == "setup-infra":
        return setup_infra(args)
    if args.command == "cleanup":
        state = load_state(args.outdir)
        instance_id = args.instance_id or (state or {}).get("instance_id")
        if not instance_id:
            fail("no --instance-id and no state file at %s" % os.path.join(args.outdir, STATE_FILE))
        if state and not args.instance_id:
            args.region = state.get("region", args.region)
            args.profile = state.get("profile", args.profile)
        run = MetalRun(args)
        run.instance_id = instance_id
        run.args.keep_instance = False
        run.terminate()
        return 0
    existing = load_state(args.outdir)
    if existing and not args.dry_run:
        fail("a run is already recorded in %s (instance %s, results at %s). Run `cleanup` to terminate it first."
             % (os.path.join(args.outdir, STATE_FILE), existing.get("instance_id"), existing.get("s3_uri")))
    return MetalRun(args).execute()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
