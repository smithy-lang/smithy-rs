#!/usr/bin/env python3
#  Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
#  SPDX-License-Identifier: Apache-2.0

"""Create a source bundle for one side of the ops/CPU-sec benchmark.

The bundle contains the generated clients, their runtime crates, and the harness.
It preserves the repository layout. The benchmark host needs only a Rust toolchain.

    # current: the working tree
    python3 aws/ocs-benchmark/scripts/make-bundle.py --name current

    # baseline: another commit, with today's benchmark laid over it
    python3 aws/ocs-benchmark/scripts/make-bundle.py --name baseline --ref 3913f6112

With --ref, the script creates a Git worktree under aws/ocs-benchmark/build/worktrees.
It copies this directory over the worktree and generates the clients there.
The commit supplies the SDK code. Both sides use the current benchmark.
"""

import argparse
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from typing import List, Optional

# Gradle writes resolved paths into generated manifests.
BENCHMARK_DIR = os.path.dirname(os.path.dirname(os.path.realpath(__file__)))
REPO_ROOT = os.path.dirname(os.path.dirname(BENCHMARK_DIR))
BENCHMARK_PATH = "aws/ocs-benchmark"
GENERATED_PATH = BENCHMARK_PATH + "/build/smithyprojections/ocs-benchmark"
MODULES = ["ocs-aws-json-1-0", "ocs-rpc-v2-cbor", "ocs-aws-query", "ocs-rest-json-1", "ocs-rest-xml"]
GRADLE_TASK = ":aws:ocs-benchmark:assemble"
SETTINGS_LINES = """
// Added by aws/ocs-benchmark/scripts/make-bundle.py: the ops/CPU-sec benchmark laid over this commit.
include(":aws:ocs-benchmark")
include(":aws:ocs-benchmark-codegen")
project(":aws:ocs-benchmark-codegen").projectDir = file("aws/ocs-benchmark/codegen")
"""
# Exclude these names from all bundles.
EXCLUDED_NAMES = {"target", ".git", "__pycache__", "build-info.json", ".gradle", "node_modules"}
# Copy the benchmark over a --ref worktree without these outputs.
OVERLAY_EXCLUDED = {"build", "target", "__pycache__", "smithy-build.json", "build-info.json"}


def log(message: str) -> None:
    print("[make-bundle] " + message, flush=True)


def fail(message: str) -> None:
    raise SystemExit("error: " + message)


def git(root: str, *args: str) -> str:
    return subprocess.run(["git", "-C", root] + list(args), check=True, capture_output=True, text=True).stdout.strip()


def toolchain(root: str = REPO_ROOT) -> Optional[str]:
    """Return the channel from rust-toolchain.toml."""
    try:
        with open(os.path.join(root, "rust-toolchain.toml"), encoding="utf-8") as handle:
            match = re.search(r'^channel\s*=\s*"([^"]+)"', handle.read(), re.MULTILINE)
            return match.group(1) if match else None
    except OSError:
        return None


def relocate_manifest(manifest: str, root: str, crate_path: str) -> str:
    """Replace generated absolute runtime paths with crate-relative paths."""
    up = "/".join([".."] * len(crate_path.strip("/").split("/")))
    root = os.path.realpath(root).rstrip("/")
    relocated = re.sub(r'(path\s*=\s*")%s/' % re.escape(root), lambda m: m.group(1) + up + "/", manifest)
    leftover = re.search(r'path\s*=\s*"(/[^"]*)"', relocated)
    if leftover:
        fail("%s/Cargo.toml depends on %s, which is outside %s" % (crate_path, leftover.group(1), root))
    return relocated


def prepare_worktree(ref: str, keep_existing: bool) -> str:
    """Create a worktree for `ref` and copy the current benchmark over it."""
    commit = git(REPO_ROOT, "rev-parse", "--verify", ref + "^{commit}")
    worktree = os.path.join(BENCHMARK_DIR, "build", "worktrees", commit[:12])
    if os.path.isdir(worktree) and not keep_existing:
        subprocess.run(["git", "-C", REPO_ROOT, "worktree", "remove", "--force", worktree], check=False)
        shutil.rmtree(worktree, ignore_errors=True)
    if not os.path.isdir(worktree):
        os.makedirs(os.path.dirname(worktree), exist_ok=True)
        log("checking out %s into %s" % (commit[:12], worktree))
        subprocess.run(["git", "-C", REPO_ROOT, "worktree", "add", "--detach", "--force", worktree, commit], check=True)

    target = os.path.join(worktree, BENCHMARK_PATH)
    for name in os.listdir(BENCHMARK_DIR):
        if name in OVERLAY_EXCLUDED:
            continue
        source, destination = os.path.join(BENCHMARK_DIR, name), os.path.join(target, name)
        if os.path.isdir(source):
            shutil.rmtree(destination, ignore_errors=True)
            shutil.copytree(source, destination, ignore=shutil.ignore_patterns(*OVERLAY_EXCLUDED))
        else:
            os.makedirs(target, exist_ok=True)
            shutil.copy2(source, destination)
    settings = os.path.join(worktree, "settings.gradle.kts")
    with open(settings, encoding="utf-8") as handle:
        text = handle.read()
    if '":aws:ocs-benchmark"' not in text:
        with open(settings, "a", encoding="utf-8") as handle:
            handle.write(SETTINGS_LINES)
    return worktree


def generate(root: str) -> None:
    log("generating the benchmark clients: ./gradlew %s (in %s)" % (GRADLE_TASK, root))
    subprocess.run([os.path.join(root, "gradlew"), "-q", GRADLE_TASK], cwd=root, check=True)


def build_info(root: str, ref: Optional[str]) -> dict:
    """Return string metadata for the measured code."""
    info = {
        "commit": git(root, "rev-parse", "--short=9", "HEAD"),
        "commit_date": git(root, "log", "-1", "--format=%cs"),
        "harness_commit": git(REPO_ROOT, "rev-parse", "--short=9", "HEAD"),
    }
    info["branch"] = ref if ref else git(root, "rev-parse", "--abbrev-ref", "HEAD")
    # Benchmark changes do not make the SDK code dirty.
    changes = git(root, "status", "--porcelain", "--untracked-files=normal", "--", ".",
                  ":!settings.gradle.kts", ":!" + BENCHMARK_PATH)
    info["dirty"] = "true" if changes else "false"
    # Record whether the current benchmark is dirty and identify its exact sources.
    harness_changes = git(REPO_ROOT, "status", "--porcelain", "--untracked-files=normal", "--",
                          BENCHMARK_PATH, "settings.gradle.kts")
    info["harness_dirty"] = "true" if harness_changes else "false"
    info["harness_hash"] = benchmark_hash()
    return info


def benchmark_hash(directory: str = BENCHMARK_DIR) -> str:
    """Return SHA-256 over benchmark source names and contents."""
    digest = hashlib.sha256()
    for current, directories, files in os.walk(directory):
        directories[:] = sorted(d for d in directories if d not in OVERLAY_EXCLUDED)
        for name in sorted(files):
            if name in OVERLAY_EXCLUDED or name.endswith(".pyc"):
                continue
            path = os.path.join(current, name)
            digest.update(os.path.relpath(path, directory).encode() + b"\0")
            with open(path, "rb") as handle:
                digest.update(hashlib.sha256(handle.read()).digest())
    return digest.hexdigest()[:16]


def resolve_lockfile(root: str) -> None:
    """Resolve Cargo.lock against this side's runtime crates.

    Start with the checked-in lockfile. Cargo changes entries that conflict with this side.
    The benchmark host can then build with --locked.
    """
    env = dict(os.environ)
    if toolchain():
        env["RUSTUP_TOOLCHAIN"] = toolchain()
    harness = os.path.join(root, BENCHMARK_PATH, "harness")
    subprocess.run(["cargo", "metadata", "--format-version", "1"], cwd=harness, env=env, check=True,
                   stdout=subprocess.DEVNULL)


def add_tree(archive: tarfile.TarFile, root: str, path: str) -> None:
    """Add `root/path` with its relative name, stable ownership, and no build outputs."""
    def keep(entry: tarfile.TarInfo) -> Optional[tarfile.TarInfo]:
        if os.path.basename(entry.name) in EXCLUDED_NAMES:
            return None
        entry.uid = entry.gid = 0
        entry.uname = entry.gname = ""
        return entry
    full = os.path.join(root, path)
    if not os.path.exists(full):
        fail("%s does not exist" % full)
    archive.add(full, arcname=path, filter=keep)


def add_bytes(archive: tarfile.TarFile, name: str, data: bytes) -> None:
    entry = tarfile.TarInfo(name)
    entry.size = len(data)
    entry.mode = 0o644
    archive.addfile(entry, io.BytesIO(data))


def write_bundle(root: str, out: str, info: dict) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with tarfile.open(out, "w:gz") as archive:
        add_tree(archive, root, "rust-runtime")
        add_tree(archive, root, "aws/rust-runtime")
        add_tree(archive, root, BENCHMARK_PATH + "/harness")
        add_bytes(archive, BENCHMARK_PATH + "/harness/build-info.json", (json.dumps(info, indent=2) + "\n").encode())
        for module in MODULES:
            crate = "%s/%s/rust-client-codegen" % (GENERATED_PATH, module)
            manifest_path = os.path.join(root, crate, "Cargo.toml")
            if not os.path.isfile(manifest_path):
                fail("%s is missing; run ./gradlew %s or drop --skip-codegen" % (manifest_path, GRADLE_TASK))
            for name in sorted(os.listdir(os.path.join(root, crate))):
                if name not in ("Cargo.toml", "Cargo.lock", "target"):
                    add_tree(archive, root, crate + "/" + name)
            with open(manifest_path, encoding="utf-8") as handle:
                add_bytes(archive, crate + "/Cargo.toml", relocate_manifest(handle.read(), root, crate).encode())
    log("wrote %s (%.1f MB): commit %s (%s), %s" % (out, os.path.getsize(out) / 1e6, info["commit"],
                                                    info["commit_date"], "dirty" if info["dirty"] == "true" else "clean"))


def verify(bundle: str) -> None:
    """Build the bundle outside the repository and run a short verification."""
    # Match the host by keeping repository Cargo and toolchain configuration out of reach.
    scratch = tempfile.mkdtemp(prefix="ocs-bundle-verify-", dir=os.environ.get("TMPDIR") or "/var/tmp")
    try:
        log("verifying: extracting to %s and building" % scratch)
        with tarfile.open(bundle) as archive:
            archive.extractall(scratch)
        env = dict(os.environ, CARGO_TARGET_DIR=os.path.join(scratch, "target"))
        if toolchain():
            env["RUSTUP_TOOLCHAIN"] = toolchain()
        harness = os.path.join(scratch, BENCHMARK_PATH, "harness")
        subprocess.run(["cargo", "build", "--release", "--locked", "--quiet"], cwd=harness, env=env, check=True)
        result = os.path.join(scratch, "smoke.json")
        checked_run([os.path.join(scratch, "target", "release", "ocs-benchmark"), "--warmup-iterations", "100",
                        "--min-iterations", "200", "--min-cpu-seconds", "0.05", "--min-measure-cpu-seconds", "0",
                        "--output", result])
        # Also check https mode and its fixture server binary.
        checked_run([os.path.join(scratch, "target", "release", "ocs-benchmark"), "--mode", "https",
                        "--filter", "Healthcheck", "--warmup-iterations", "100", "--min-iterations", "200",
                        "--min-cpu-seconds", "0.05", "--min-measure-cpu-seconds", "0",
                        "--output", os.path.join(scratch, "smoke-https.json")])
        with open(result, encoding="utf-8") as handle:
            run = json.load(handle)
        log("verified: the bundle builds, all %d benchmarks pass a short stub run and https mode works (commit %s)"
            % (len(run["benchmarks"]), run["metadata"]["commit"]))
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


def checked_run(command: List[str]) -> None:
    """Run a quiet verification command and show its output on failure."""
    done = subprocess.run(command, capture_output=True, text=True)
    if done.returncode != 0:
        sys.stderr.write(done.stdout[-4000:] + done.stderr[-4000:])
        fail("verification failed (exit %d): %s" % (done.returncode, " ".join(command)))


def main(argv: List[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--name", default=None, help="set the bundle name (default: baseline with --ref, otherwise current)")
    parser.add_argument("--ref", default=None,
                        help="measure this commit, tag, or branch with the current benchmark (default: working tree)")
    parser.add_argument("--out", default=None, help="write the bundle here (default: aws/ocs-benchmark/build/bundles/<name>.tar.gz)")
    parser.add_argument("--skip-codegen", action="store_true", help="use the existing generated clients")
    parser.add_argument("--reuse-worktree", action="store_true", help="with --ref, keep an existing worktree for the commit")
    parser.add_argument("--verify", action="store_true", help="extract and build the bundle, then run each benchmark briefly")
    args = parser.parse_args(argv)

    name = args.name or ("baseline" if args.ref else "current")
    out = args.out or os.path.join(BENCHMARK_DIR, "build", "bundles", name + ".tar.gz")
    root = prepare_worktree(args.ref, args.reuse_worktree) if args.ref else REPO_ROOT
    if not args.skip_codegen:
        generate(root)
    resolve_lockfile(root)
    write_bundle(root, out, build_info(root, args.ref))
    if args.verify:
        verify(out)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
