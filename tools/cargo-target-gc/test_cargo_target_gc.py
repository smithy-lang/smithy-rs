#!/usr/bin/env python3

#  Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
#  SPDX-License-Identifier: Apache-2.0

"""Tests for cargo-target-gc.

    python3 -m unittest -v test_cargo_target_gc
"""
import errno
import fcntl
import importlib.machinery
import importlib.util
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "cargo-target-gc")
PRE_COMMIT_HOOK = os.path.normpath(os.path.join(HERE, "..", "..", ".pre-commit-hooks", "cargo-target-gc.sh"))


def load_script():
    loader = importlib.machinery.SourceFileLoader("cargo_target_gc", SCRIPT)
    spec = importlib.util.spec_from_loader("cargo_target_gc", loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


gc = load_script()

DAY = 86400
CARGO_TAG = (
    b"Signature: 8a477f597d28d172789f06886806bc55\n"
    b"# This file is a cache directory tag created by cargo.\n"
    b"# For information about cache directory tags see https://bford.info/cachedir/\n"
)
GRADLE_TAG = (
    b"Signature: 8a477f597d28d172789f06886806bc55\n"
    b"# This file is a cache directory tag created by Gradle.\n"
)


def write(path, data=b"x"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def age_tree(top, days):
    """Set the mtime of `top` and everything under it to `days` ago."""
    t = time.time() - days * DAY
    for dirpath, dirnames, filenames in os.walk(top, topdown=False):
        for name in filenames + dirnames:
            os.utime(os.path.join(dirpath, name), (t, t), follow_symlinks=False)
    os.utime(top, (t, t))


def make_target(parent, name="target", days=10, tag=CARGO_TAG, rustc_info=True):
    """A small but realistic cargo target dir, last built `days` ago."""
    t = os.path.join(parent, name)
    write(os.path.join(t, "CACHEDIR.TAG"), tag)
    if rustc_info:
        write(os.path.join(t, ".rustc_info.json"), b"{}")
    write(os.path.join(t, "debug", ".cargo-lock"), b"")
    write(os.path.join(t, "debug", "deps", "libfoo-abc.rlib"), b"x" * 10000)
    write(os.path.join(t, "debug", ".fingerprint", "foo-abc", "lib-foo"), b"h")
    # cargo 1.100 keeps build units five levels down
    write(os.path.join(t, "debug", "build", "foo", "0123abcd", "out", "foo.o"), b"o")
    age_tree(t, days)
    return t


_SLEEPER = []


def sleeper():
    """A program that sleeps for a minute under any name. Built here because a
    copy of /bin/sleep won't do: macOS kills it at launch, GNU sleep needs an
    operand, and busybox picks its applet from the name."""
    if not _SLEEPER:
        d = tempfile.mkdtemp(prefix="ctgc-sleeper-")
        src = os.path.join(d, "sleeper.c")
        write(src, b"#include <unistd.h>\nint main(void) { sleep(60); return 0; }\n")
        subprocess.run(["cc", "-o", os.path.join(d, "sleeper"), src], check=True)
        _SLEEPER.append(os.path.join(d, "sleeper"))
    return _SLEEPER[0]


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="ctgc-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = os.path.join(self.tmp, "home")
        os.makedirs(self.root)
        self.cache = os.path.join(self.tmp, "cache")

    def plan(self, days=7, roots=None, **kwargs):
        targets = gc.scan(roots or [self.root], home=self.root, now=time.time(), max_age=days * DAY, **kwargs)
        return {os.path.relpath(t.path, self.root): t.status for t in targets}

    def scan_one(self, days=7):
        [t] = gc.scan([self.root], home=self.root, now=time.time(), max_age=days * DAY)
        return t

    def hold_lock(self, path, how=fcntl.LOCK_EX):
        fd = os.open(path, os.O_RDONLY)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, how)

    def run_cli(self, *args, env=None, cwd=None):
        full_env = dict(os.environ, HOME=self.root, XDG_CACHE_HOME=self.cache, CARGO_TARGET_GC_ROOTS=self.root)
        full_env.update(env or {})
        return subprocess.run([sys.executable, SCRIPT] + list(args), env=full_env, cwd=cwd,
                              capture_output=True, text=True, timeout=120)

    def log_text(self):
        try:
            with open(os.path.join(self.cache, "cargo-target-gc", "gc.log")) as f:
                return f.read()
        except (FileNotFoundError, IsADirectoryError):
            return ""

    def wait_for(self, predicate, timeout=30):
        end = time.time() + timeout
        while time.time() < end:
            if predicate():
                return True
            time.sleep(0.1)
        return False

    def wait_for_background_runs(self):
        """A background run holds a lock on the script; wait until none does."""
        def idle():
            fd = os.open(SCRIPT, os.O_RDONLY)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return True
            except OSError:
                return False
            finally:
                os.close(fd)
        self.wait_for(idle)

    def start_program_in(self, t):
        """Run a program from inside target dir `t`, like a dev server."""
        exe = os.path.join(t, "debug", "server")
        shutil.copy(sleeper(), exe)
        proc = subprocess.Popen([exe])
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        time.sleep(0.3)
        self.assertIsNone(proc.poll(), "the test program died at launch")
        age_tree(t, 30)
        return proc

    def assert_cleaned(self, t):
        self.assertEqual(sorted(os.listdir(t)), ["CACHEDIR.TAG", "debug"])
        self.assertEqual(os.listdir(os.path.join(t, "debug")), [".cargo-lock"])

    def assert_untouched(self, t):
        self.assertTrue(os.path.exists(os.path.join(t, "debug", "deps", "libfoo-abc.rlib")), t)

    def git(self, *args):
        # No global or system config, so the user's own git hooks never run here.
        env = dict(os.environ, HOME=self.root, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"]
                       + list(args), check=True, env=env, capture_output=True)

    def repo_with_worktree(self):
        """A git repo at ~/main and a linked worktree at ~/wt, each with an idle target dir."""
        main = os.path.join(self.root, "main")
        self.git("init", "-q", main)
        write(os.path.join(main, ".gitignore"), b"target/\n")
        self.git("-C", main, "add", ".gitignore")
        self.git("-C", main, "commit", "-qm", "init")
        self.git("-C", main, "worktree", "add", "-q", os.path.join(self.root, "wt"))
        return make_target(main, days=30), make_target(os.path.join(self.root, "wt"), days=30)


class FindTargets(Base):
    def test_idle_target_is_stale(self):
        make_target(os.path.join(self.root, "proj"), days=10)
        self.assertEqual(self.plan(), {"proj/target": "stale"})

    def test_recently_built_target_is_kept(self):
        make_target(os.path.join(self.root, "proj"), days=1)
        self.assertEqual(self.plan(), {"proj/target": "recent"})

    def test_one_fresh_file_three_levels_down_counts_as_use(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        now = time.time()
        os.utime(os.path.join(t, "debug", "deps", "libfoo-abc.rlib"), (now, now))
        self.assertEqual(self.plan(), {"proj/target": "recent"})

    def test_a_build_five_levels_down_counts_as_use(self):
        # cargo 1.100 `cargo test --release` writes only into build/<pkg>/<hash>/out
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "debug", "build", "foo", "0123abcd", "out", "new.o"))
        self.assertEqual(self.plan(), {"proj/target": "recent"})

    def test_threshold_is_respected(self):
        make_target(os.path.join(self.root, "proj"), days=4)
        self.assertEqual(self.plan(days=7), {"proj/target": "recent"})
        self.assertEqual(self.plan(days=3), {"proj/target": "stale"})

    def test_idle_exactly_the_threshold_counts_as_idle(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        then = int(time.time()) - 30 * DAY
        for dirpath, dirnames, filenames in os.walk(t):
            for name in dirnames + filenames:
                os.utime(os.path.join(dirpath, name), (then, then))
        os.utime(t, (then, then))
        self.assertEqual(self.plan(days=30), {"proj/target": "stale"})

    def test_target_dir_with_any_name_is_found(self):
        make_target(os.path.join(self.root, "scratch"), name="target-head", days=10)
        self.assertEqual(self.plan(), {"scratch/target-head": "stale"})

    def test_target_without_rustc_info_but_with_lock_is_found(self):
        make_target(os.path.join(self.root, "proj"), days=10, rustc_info=False)
        self.assertEqual(self.plan(), {"proj/target": "stale"})

    def test_target_with_rustc_info_but_no_lock_is_found(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        os.unlink(os.path.join(t, "debug", ".cargo-lock"))
        age_tree(t, 30)
        self.assertEqual(self.plan(), {"proj/target": "stale"})

    def test_other_tools_cache_tags_are_ignored(self):
        make_target(os.path.join(self.root, "gradle-proj"), name="build", days=30, tag=GRADLE_TAG)
        self.assertEqual(self.plan(), {})

    def test_cargo_home_registry_is_not_a_target_dir(self):
        # cargo tags $CARGO_HOME/registry with the same CACHEDIR.TAG
        registry = os.path.join(self.root, "fixture", "cargo-home", "registry")
        write(os.path.join(registry, "CACHEDIR.TAG"), CARGO_TAG)
        write(os.path.join(registry, "cache", "index.crates.io-1949cf8c6b5b557f", "foo-1.0.0.crate"))
        age_tree(registry, 30)
        self.assertEqual(self.plan(), {})

    def test_build_dirs_in_cargo_home_are_found_but_its_caches_are_not(self):
        with mock.patch.dict(os.environ):
            os.environ.pop("CARGO_HOME", None)
            make_target(os.path.join(self.root, ".cargo", "build", "0e"), name="45c2499e5c50dd", days=30)
            make_target(os.path.join(self.root, ".cargo", "registry"), name="src", days=30)
            self.assertEqual(self.plan(), {".cargo/build/0e/45c2499e5c50dd": "stale"})

    def test_project_holding_its_own_tag_is_guarded(self):
        # CARGO_TARGET_DIR=. writes the tag into the project itself
        proj = make_target(self.root, name="proj", days=30)
        write(os.path.join(proj, "Cargo.toml"), b"[package]\n")
        age_tree(proj, 30)
        self.assertEqual(self.plan(), {"proj": "guarded"})

    def test_git_checkout_holding_a_tag_is_guarded(self):
        repo = make_target(self.root, name="repo", days=30)
        write(os.path.join(repo, ".git"), b"gitdir: /somewhere\n")
        age_tree(repo, 30)
        self.assertEqual(self.plan(), {"repo": "guarded"})

    def test_scan_root_is_never_deleted(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.assertEqual(self.plan(roots=[t]), {"proj/target": "guarded"})

    def test_target_dir_holding_a_scan_root_is_guarded(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.assertEqual(self.plan(roots=[self.root, os.path.join(t, "debug")]), {"proj/target": "guarded"})

    def test_keep_marker_in_project_keeps_target(self):
        proj = os.path.join(self.root, "proj")
        make_target(proj, days=30)
        write(os.path.join(proj, ".cargo-target-gc-keep"), b"")
        self.assertEqual(self.plan(), {"proj/target": "keep"})

    def test_keep_marker_inside_target_keeps_it(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, ".cargo-target-gc-keep"), b"")
        age_tree(t, 30)
        self.assertEqual(self.plan(), {"proj/target": "keep"})

    def test_keep_marker_any_level_up_keeps_target(self):
        proj = os.path.join(self.root, "proj")
        make_target(os.path.join(proj, "tools"), days=30)
        make_target(os.path.join(proj, "a", "b"), days=30)
        make_target(os.path.join(self.root, "other"), days=30)
        write(os.path.join(proj, ".cargo-target-gc-keep"), b"")
        self.assertEqual(self.plan(), {"proj/tools/target": "keep", "proj/a/b/target": "keep",
                                       "other/target": "stale"})

    def test_symlinks_are_not_followed(self):
        outside = os.path.join(self.tmp, "outside")
        make_target(outside, days=30)
        os.symlink(outside, os.path.join(self.root, "link-to-project"))
        os.symlink(os.path.join(outside, "target"), os.path.join(self.root, "target"))
        self.assertEqual(self.plan(), {})

    def test_symlinked_tag_is_not_trusted(self):
        real_tag = os.path.join(self.tmp, "real-tag")
        write(real_tag, CARGO_TAG)
        d = os.path.join(self.root, "proj", "not-a-target")
        write(os.path.join(d, ".rustc_info.json"), b"{}")
        os.symlink(real_tag, os.path.join(d, "CACHEDIR.TAG"))
        age_tree(d, 30)
        self.assertEqual(self.plan(), {})

    def test_fifo_named_like_the_tag_does_not_hang(self):
        d = os.path.join(self.root, "weird")
        os.makedirs(d)
        os.mkfifo(os.path.join(d, "CACHEDIR.TAG"))
        self.assertEqual(self.plan(), {})

    def test_nested_target_dirs_are_reported_once(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        make_target(os.path.join(t, "tmp", "compile_fail"), name="0", days=30)
        age_tree(t, 30)
        self.assertEqual(self.plan(), {"proj/target": "stale"})

    def test_git_and_node_modules_are_not_scanned(self):
        make_target(os.path.join(self.root, "web", "node_modules", "pkg"), days=30)
        make_target(os.path.join(self.root, "repo", ".git", "x"), days=30)
        self.assertEqual(self.plan(), {})

    def test_home_skip_list_applies_only_at_top_of_home(self):
        make_target(os.path.join(self.root, "Library", "app"), days=30)
        make_target(os.path.join(self.root, ".gradle", "x"), days=30)
        make_target(os.path.join(self.root, "proj", "Library"), days=30)
        self.assertEqual(self.plan(), {"proj/Library/target": "stale"})

    def test_odd_path_names(self):
        make_target(os.path.join(self.root, "has space", "new\nline"), days=30)
        self.assertEqual(self.plan(), {"has space/new\nline/target": "stale"})

    def test_overlapping_roots_report_each_target_once(self):
        make_target(os.path.join(self.root, "a", "proj"), days=30)
        roots = [self.root, os.path.join(self.root, "a")]
        targets = gc.scan(roots, home=self.root, now=time.time(), max_age=7 * DAY)
        self.assertEqual(len(targets), 1)

    def test_other_file_systems_are_not_scanned(self):
        mnt = os.path.join(self.root, "mnt")
        make_target(os.path.join(mnt, "proj"), days=30)
        real_lstat = os.lstat

        def lstat(path, *args, **kwargs):
            st = real_lstat(path, *args, **kwargs)
            if os.fspath(path) != mnt:
                return st
            fields = list(st)
            fields[stat.ST_DEV] += 1  # as if a disk image or network share were mounted on mnt
            return os.stat_result(fields)

        with mock.patch.object(gc.os, "lstat", lstat):
            self.assertEqual(self.plan(), {})

    def test_held_cargo_lock_means_busy(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.hold_lock(os.path.join(t, "debug", ".cargo-lock"))
        self.assertEqual(self.plan(), {"proj/target": "busy"})

    def test_shared_lock_on_new_style_lock_means_busy(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        lock = os.path.join(t, "aarch64-apple-darwin", "debug", ".cargo-build-lock")
        write(lock, b"")
        age_tree(t, 30)
        self.hold_lock(lock, fcntl.LOCK_SH)
        self.assertEqual(self.plan(), {"proj/target": "busy"})

    def test_lock_file_that_cannot_be_opened_means_busy(self):
        # e.g. a target dir that sudo cargo, or another user, built in
        t = make_target(os.path.join(self.root, "proj"), days=30)
        lock = os.path.join(t, "debug", ".cargo-lock")
        os.chmod(lock, 0)
        self.addCleanup(os.chmod, lock, 0o644)
        self.assertEqual(self.plan(), {"proj/target": "busy"})

    def test_program_running_from_a_target_keeps_it(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.start_program_in(t)
        self.assertEqual(self.plan(running=gc.running_programs()), {"proj/target": "running"})

    def test_worktree_git_ran_in_is_spared_and_its_clock_restarted(self):
        proj = os.path.join(self.root, "proj")
        t = make_target(proj, days=30)
        self.assertEqual(self.plan(in_use=[proj]), {"proj/target": "in use"})
        self.assertEqual(self.plan(), {"proj/target": "recent"})
        self.assertGreater(os.stat(t).st_mtime, time.time() - 60)

    def test_unwritable_build_output_is_not_deletable(self):
        # sudo cargo build leaves dirs the user can't delete from
        t = make_target(os.path.join(self.root, "proj"), days=30)
        deps = os.path.join(t, "debug", "deps")
        os.chmod(deps, 0o555)
        self.addCleanup(os.chmod, deps, 0o755)
        self.assertEqual(self.plan(), {"proj/target": "error"})

    def test_only_what_cargo_made_is_planned(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "criterion", "get_object", "base", "estimates.json"), b"{}")
        write(os.path.join(t, "notes.log"), b"saved")
        write(os.path.join(t, "doc", "foo", "index.html"), b"<html>")
        age_tree(t, 30)
        moves, kept = gc.plan(t)
        self.assertEqual(kept, ["criterion", "notes.log"])
        self.assertEqual(sorted(moves), [".rustc_info.json", "debug/.fingerprint", "debug/build", "debug/deps", "doc"])

    def test_a_custom_profile_named_like_a_target_triple_stays(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        profiles = ("wasm-release", "arm-small", "thumbnail-gen")
        for name in profiles:
            write(os.path.join(t, name, ".cargo-lock"), b"")
            write(os.path.join(t, name, "deps", "libx.rlib"))
        write(os.path.join(t, "wasm32-unknown-unknown", "release", ".cargo-lock"), b"")
        write(os.path.join(t, "wasm32-unknown-unknown", "release", "deps", "libx.rlib"))
        moves, kept = gc.plan(t)
        for name in profiles:
            self.assertIn(name, kept)
            self.assertFalse([m for m in moves if m.startswith(name + os.sep)], moves)
        self.assertIn(os.path.join("wasm32-unknown-unknown", "release", "deps"), moves)

    def test_plan_covers_every_kind_of_cargo_output(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "aarch64-apple-darwin", "debug", ".cargo-lock"), b"")
        write(os.path.join(t, "aarch64-apple-darwin", "debug", "deps", "libx.rlib"))
        write(os.path.join(t, "aarch64-apple-darwin", "doc", "x", "index.html"))
        write(os.path.join(t, "tmp", "fixture.txt"))
        write(os.path.join(t, "flycheck0", "debug", "deps", "liby.rmeta"))
        write(os.path.join(t, "package", "foo-0.1.0.crate"))
        write(os.path.join(t, ".rustdoc_fingerprint.json"), b"{}")
        write(os.path.join(t, ".future-incompat-report.json"), b"{}")
        write(os.path.join(t, "debug", "app"), b"bin")
        os.chmod(os.path.join(t, "debug", "app"), 0o755)
        write(os.path.join(t, "debug", "app.d"))
        write(os.path.join(t, "debug", "libapp.rlib"))
        os.makedirs(os.path.join(t, "debug", "app.dSYM", "Contents"))
        moves, kept = gc.plan(t)
        self.assertEqual(kept, [])
        self.assertEqual(sorted(moves), sorted([
            ".future-incompat-report.json", ".rustc_info.json", ".rustdoc_fingerprint.json",
            "aarch64-apple-darwin/debug/deps", "aarch64-apple-darwin/doc",
            "debug/.fingerprint", "debug/app", "debug/app.d", "debug/app.dSYM", "debug/build",
            "debug/deps", "debug/libapp.rlib", "flycheck0", "package", "tmp"]))

    def test_data_a_program_keeps_next_to_its_binary_stays(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "debug", "app.db"), b"rows")
        write(os.path.join(t, "debug", "saved-baseline", "bench.json"), b"{}")
        write(os.path.join(t, "release", "notes.txt"), b"mine")
        moves, kept = gc.plan(t)
        self.assertEqual(kept, ["debug/app.db", "debug/saved-baseline", "release/notes.txt"])
        self.assertIn("debug/deps", moves)

    def test_a_copy_of_a_profile_dir_stays(self):
        # cp -R target/release target/release-baseline carries cargo's lock along
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "release", ".cargo-lock"), b"")
        write(os.path.join(t, "release", "server"), b"bin")
        shutil.copytree(os.path.join(t, "release"), os.path.join(t, "release-baseline"))
        write(os.path.join(t, "x86_64-unknown-linux-gnu", "release", ".cargo-lock"), b"")
        write(os.path.join(t, "x86_64-unknown-linux-gnu", "release", "deps", "libx.rlib"))
        moves, kept = gc.plan(t)
        self.assertIn("release-baseline", kept)
        self.assertIn("x86_64-unknown-linux-gnu/release/deps", moves)

    def test_a_git_checkout_inside_build_output_is_not_deletable(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "tmp", "fixture-repo", ".git", "HEAD"), b"ref: refs/heads/main\n")
        age_tree(t, 30)
        self.assertEqual(self.plan(), {"proj/target": "error"})

    def test_cargo_working_in_the_project_keeps_its_target(self):
        proj = os.path.join(self.root, "proj")
        make_target(proj, days=30)
        procs = gc.Procs(tool_cwds=[os.path.join(proj, "crates", "foo")])
        self.assertEqual(self.plan(running=procs), {"proj/target": "running"})

    def test_a_real_cargo_process_is_seen_with_its_working_dir(self):
        proj = os.path.join(self.root, "proj")
        make_target(proj, days=30)
        tools = os.path.join(self.tmp, "bin")
        os.makedirs(tools)
        cargo = os.path.join(tools, "cargo")  # named like cargo, working in the project
        shutil.copy(sleeper(), cargo)
        proc = subprocess.Popen([cargo], cwd=proj)
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        time.sleep(0.3)
        self.assertIsNone(proc.poll(), "the test program died at launch")
        self.assertEqual(self.plan(running=gc.running_programs()), {"proj/target": "running"})

    def test_matches_need_a_path_separator(self):
        make_target(os.path.join(self.root, "wt"), days=30)
        procs = gc.Procs(exes=[os.path.join(self.root, "wt", "target-head", "debug", "server")],
                         tool_cwds=[os.path.join(self.root, "wt2")])
        self.assertEqual(self.plan(running=procs, in_use=[os.path.join(self.root, "wt2")]), {"wt/target": "stale"})

    def test_a_worktree_at_home_does_not_spare_everything(self):
        # a dotfiles repo whose worktree is $HOME
        make_target(os.path.join(self.root, "proj"), days=30)
        self.assertEqual(self.plan(in_use=[self.root]), {"proj/target": "stale"})

    def test_a_root_inside_the_worktree_git_ran_in_is_not_spared(self):
        # git ran in ~/a, and ~/a/b is another worktree, scanned as its own root
        a = os.path.join(self.root, "a")
        b = os.path.join(a, "b")
        make_target(a, days=30)
        make_target(b, days=30)
        self.assertEqual(self.plan(roots=[self.root, b], in_use=[a]), {"a/target": "in use", "a/b/target": "stale"})

    @unittest.skipUnless(hasattr(os, "chflags"), "no chflags here")
    def test_an_immutable_dir_is_not_deletable(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        deps = os.path.join(t, "debug", "deps")
        os.chflags(deps, stat.UF_IMMUTABLE)
        self.addCleanup(os.chflags, deps, 0)
        self.assertEqual(self.plan(), {"proj/target": "error"})

    def fake_lstat(self, target_path, field, delta=None, value=None):
        real_lstat = os.lstat

        def lstat(path, *args, **kwargs):
            st = real_lstat(path, *args, **kwargs)
            if os.fspath(path) != target_path:
                return st
            fields = list(st)
            fields[field] = value if value is not None else fields[field] + delta
            return os.stat_result(fields)

        return mock.patch.object(gc.os, "lstat", lstat)

    def test_a_dir_owned_by_someone_else_is_not_deletable(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        with self.fake_lstat(os.path.join(t, "debug", "deps"), stat.ST_UID, value=0):
            self.assertEqual(self.plan(), {"proj/target": "error"})

    def test_a_file_system_mounted_inside_is_not_deletable(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        with self.fake_lstat(os.path.join(t, "debug", "deps"), stat.ST_DEV, delta=1):
            self.assertEqual(self.plan(), {"proj/target": "error"})

    def test_open_dir_at_refuses_symlinks(self):
        d = os.path.join(self.root, "d")
        os.makedirs(os.path.join(d, "real"))
        os.symlink(os.path.join(d, "real"), os.path.join(d, "link"))
        fd = os.open(d, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, fd)
        with self.assertRaises(OSError):
            gc.open_dir_at(fd, "link")
        os.close(gc.open_dir_at(fd, "real"))

    def test_size_counts_hard_links_once(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        binary = os.path.join(t, "debug", "deps", "app-abc")
        write(binary, b"x" * 1000000)
        os.link(binary, os.path.join(t, "debug", "app"))
        size = gc.tree_size(t)
        self.assertGreater(size, 1000000)
        self.assertLess(size, 1500000)


class Delete(Base):
    """delete() checks again: the scan can be minutes old by the time it runs."""

    def test_a_lock_taken_after_the_scan_stops_the_delete(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        target = self.scan_one()
        self.hold_lock(os.path.join(t, "debug", ".cargo-lock"))
        self.assertEqual(gc.delete(target)[0], "skipped")
        self.assert_untouched(t)

    def test_a_build_after_the_scan_stops_the_delete(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        target = self.scan_one()
        write(os.path.join(t, "debug", "build", "foo", "0123abcd", "out", "new.o"))
        self.assertEqual(gc.delete(target), ("skipped", "recent"))
        self.assert_untouched(t)

    def test_a_keep_marker_added_after_the_scan_is_honoured(self):
        proj = os.path.join(self.root, "proj")
        t = make_target(proj, days=30)
        target = self.scan_one()
        write(os.path.join(proj, ".cargo-target-gc-keep"), b"")
        self.assertEqual(gc.delete(target)[0], "skipped")
        self.assert_untouched(t)

    def test_a_dir_replaced_since_the_scan_is_left_alone(self):
        proj = os.path.join(self.root, "proj")
        t = make_target(proj, days=30)
        target = self.scan_one()
        os.rename(t, os.path.join(proj, "moved-away"))
        make_target(proj, days=30)
        self.assertEqual(gc.delete(target), ("skipped", "it was replaced since the scan"))
        self.assert_untouched(t)

    def test_a_symlink_put_in_the_path_is_not_followed(self):
        proj = os.path.join(self.root, "proj")
        make_target(proj, days=30)
        target = self.scan_one()
        os.rename(proj, os.path.join(self.root, "elsewhere"))
        os.symlink(os.path.join(self.root, "elsewhere"), proj)
        self.assertEqual(gc.delete(target)[0], "skipped")
        self.assert_untouched(os.path.join(self.root, "elsewhere", "target"))

    def test_cargo_locks_are_held_while_moving_and_free_while_removing(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        target = self.scan_one()
        lock = os.path.join(t, "debug", ".cargo-lock")
        seen = []

        def lock_is_free():
            fd = os.open(lock, os.O_RDONLY)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return True
            except OSError:
                return False
            finally:
                os.close(fd)

        real_rename, real_remove = os.rename, gc.remove_tree

        def rename(*args, **kwargs):
            seen.append(("move", lock_is_free()))
            return real_rename(*args, **kwargs)

        def remove_tree(path, errors):
            seen.append(("remove", lock_is_free()))
            return real_remove(path, errors)

        with mock.patch.object(gc.os, "rename", rename), mock.patch.object(gc, "remove_tree", remove_tree):
            self.assertEqual(gc.delete(target), ("deleted", ""))
        self.assertIn(("move", False), seen)
        self.assertNotIn(("move", True), seen)
        self.assertEqual(seen[-1], ("remove", True))

    def test_delete_lists_running_programs_again(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        target = self.scan_one()  # nothing was running then
        self.start_program_in(t)
        self.assertEqual(gc.delete(target)[0], "skipped")
        self.assert_untouched(t)

    def test_a_tag_removed_after_the_scan_stops_the_delete(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        target = self.scan_one()
        os.unlink(os.path.join(t, "CACHEDIR.TAG"))
        age_tree(t, 30)
        self.assertEqual(gc.delete(target), ("skipped", "error: its CACHEDIR.TAG is gone"))
        self.assert_untouched(t)

    def test_a_failed_move_is_reported(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        target = self.scan_one()

        def rename(*args, **kwargs):
            raise OSError(errno.EIO, "Input/output error")

        with mock.patch.object(gc.os, "rename", rename):
            self.assertEqual(gc.delete(target)[0], "failed")
        self.assert_untouched(t)

    def test_remove_tree_reports_a_message_only_error_by_its_message(self):
        p = os.path.join(self.root, "trash")
        os.makedirs(p)

        def rmtree(path, onexc=None, onerror=None):
            e = OSError("Cannot call rmtree on a symbolic link")
            e.filename = path
            if onexc:
                onexc(os.path.islink, path, e)
            else:
                onerror(os.path.islink, path, (OSError, e, None))

        errors = []
        with mock.patch("shutil.rmtree", rmtree):
            gc.remove_tree(p, errors)
        self.assertEqual(errors, ["%s: Cannot call rmtree on a symbolic link" % gc.show(p)])


class Cli(Base):
    def test_dry_run_lists_but_deletes_nothing(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        r = self.run_cli()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("~/proj/target", r.stdout)
        self.assert_untouched(t)

    def test_dry_run_says_what_stays(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "criterion", "base", "estimates.json"), b"{}")
        age_tree(t, 30)
        r = self.run_cli()
        self.assertIn("(keeps criterion)", r.stdout)

    def test_one_target_dir_is_singular(self):
        make_target(os.path.join(self.root, "proj"), days=30)
        r = self.run_cli()
        self.assertIn("1 target dir idle", r.stdout)

    def test_delete_removes_only_build_output(self):
        stale = make_target(os.path.join(self.root, "a"), days=30)
        fresh = make_target(os.path.join(self.root, "b"), days=1)
        guarded = make_target(self.root, name="c", days=30)
        write(os.path.join(guarded, "Cargo.toml"), b"[package]\n")
        gradle = make_target(os.path.join(self.root, "d"), name="build", days=30, tag=GRADLE_TAG)
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_cleaned(stale)
        for kept in (fresh, guarded, gradle):
            self.assert_untouched(kept)

    def test_delete_keeps_files_cargo_did_not_make(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        baseline = os.path.join(t, "criterion", "get_object", "base", "estimates.json")
        write(baseline, b"{}")
        write(os.path.join(t, "sep-lib-retries.log"), b"saved")
        age_tree(t, 30)
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(os.path.exists(baseline))
        self.assertTrue(os.path.exists(os.path.join(t, "sep-lib-retries.log")))
        self.assertFalse(os.path.exists(os.path.join(t, "debug", "deps")))

    def test_delete_skips_a_target_cargo_is_building_in(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.hold_lock(os.path.join(t, "debug", ".cargo-lock"))
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_untouched(t)

    def test_delete_skips_a_target_a_program_runs_from(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.start_program_in(t)
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_untouched(t)

    def test_unwritable_build_output_is_reported_and_left_alone(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        deps = os.path.join(t, "debug", "deps")
        os.chmod(deps, 0o555)
        self.addCleanup(os.chmod, deps, 0o755)
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("not deletable: ~/proj/target", r.stdout)
        self.assert_untouched(t)
        self.assertFalse(os.path.exists(os.path.join(t, gc.TRASH)))

    def test_interrupted_delete_is_finished_next_run(self):
        t = make_target(os.path.join(self.root, "proj"), days=1)
        write(os.path.join(t, gc.TRASH, "0.deps", "libold.rlib"))
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(os.path.exists(os.path.join(t, gc.TRASH)))
        self.assert_untouched(t)

    def test_symlinked_leftover_trash_is_reported_and_not_followed(self):
        t = make_target(os.path.join(self.root, "proj"), days=1)
        notes = os.path.join(self.root, "notes")
        write(os.path.join(notes, "keep.txt"))
        os.symlink(notes, os.path.join(t, gc.TRASH))
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(
            "failed to finish an interrupted delete in ~/proj/target: "
            "~/proj/target/%s: is a symlink, not following it" % gc.TRASH,
            r.stdout,
        )
        self.assertTrue(os.path.exists(os.path.join(notes, "keep.txt")))

    def test_older_than_flag(self):
        t = make_target(os.path.join(self.root, "proj"), days=3)
        self.run_cli("--delete")
        self.assert_untouched(t)
        r = self.run_cli("--delete", "--older-than", "2")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_cleaned(t)

    def test_default_threshold_is_seven_days(self):
        six = make_target(os.path.join(self.root, "six"), days=6.5)
        eight = make_target(os.path.join(self.root, "eight"), days=7.5)
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_untouched(six)
        self.assert_cleaned(eight)

    def test_cargo_subcommand_form(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        r = self.run_cli("target-gc", "--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_cleaned(t)

    def test_hint_keeps_the_roots(self):
        a = os.path.join(self.root, "a")
        make_target(os.path.join(a, "proj"), days=30)
        make_target(os.path.join(self.root, "b", "proj"), days=30)
        r = self.run_cli("--root", a)
        self.assertIn("Delete with: %s --delete --root %s" % (SCRIPT, a), r.stdout)
        r = self.run_cli("target-gc", "--root", a)
        self.assertIn("Delete with: cargo target-gc --delete --root " + a, r.stdout)

    def test_a_dir_macos_privacy_settings_block_is_reported(self):
        desktop = os.path.join(self.root, "Desktop")
        make_target(os.path.join(desktop, "proj"), days=30)
        real_scandir = os.scandir

        def scandir(path="."):
            if os.fspath(path) == desktop:
                raise PermissionError(errno.EPERM, "Operation not permitted", desktop)
            return real_scandir(path)

        out = []
        with mock.patch.dict(os.environ, {"HOME": self.root}), mock.patch.object(gc.os, "scandir", scandir):
            code, complete = gc.run(False, 7, [self.root], out.append)
        self.assertFalse(complete)
        self.assertTrue(any("could not read ~/Desktop" in line for line in out), out)

    def test_a_dir_closed_by_plain_permissions_is_not_a_problem(self):
        # e.g. another user's dir in /tmp: that never changes, so it must not mark runs incomplete
        closed = os.path.join(self.root, "someone-elses")
        os.makedirs(closed)
        os.chmod(closed, 0)
        self.addCleanup(os.chmod, closed, 0o755)
        out = []
        with mock.patch.dict(os.environ, {"HOME": self.root}):
            code, complete = gc.run(False, 7, [self.root], out.append)
        self.assertTrue(complete)
        self.assertFalse(any("could not read" in line for line in out), out)

    def test_dry_run_warns_when_the_hook_cannot_record_its_runs(self):
        state = os.path.join(self.cache, "cargo-target-gc")
        os.makedirs(state)
        os.chmod(state, 0o500)
        self.addCleanup(os.chmod, state, 0o755)
        r = self.run_cli()
        self.assertIn("The git hook can't start runs", r.stdout)

    def test_a_failed_delete_exits_1(self):
        make_target(os.path.join(self.root, "proj"), days=30)
        out = []

        def rename(*args, **kwargs):
            raise OSError(errno.EIO, "Input/output error")

        with mock.patch.dict(os.environ, {"HOME": self.root}), mock.patch.object(gc.os, "rename", rename):
            code, _ = gc.run(True, 7, [self.root], out.append)
        self.assertEqual(code, 1)
        self.assertTrue(any(line.startswith("failed ") for line in out), out)

    def test_leftover_trash_in_a_stale_target_goes_with_it(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, gc.TRASH, "0.deps", "libold.rlib"))
        age_tree(t, 30)
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_cleaned(t)

    def test_a_second_delete_finds_nothing_to_do(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.run_cli("--delete")
        age_tree(t, 30)
        r = self.run_cli("--delete")
        self.assertIn("1 empty", r.stdout)
        self.assert_cleaned(t)

    def test_a_threshold_that_is_not_a_number_is_rejected(self):
        self.assertNotEqual(self.run_cli("--older-than", "nan").returncode, 0)
        self.assertNotEqual(self.run_cli("--older-than", "inf").returncode, 0)

    def test_root_is_refused(self):
        with mock.patch.object(gc.os, "geteuid", lambda: 0):
            self.assertEqual(gc.main([]), 1)
            self.assertEqual(gc.hook(["--hook"]), 0)

    def test_without_a_process_list_nothing_is_deleted(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        out = []
        with mock.patch.dict(os.environ, {"HOME": self.root}), mock.patch.object(gc, "running_programs", lambda: None):
            code, complete = gc.run(True, 7, [self.root], out.append)
        self.assertEqual((code, complete), (0, False))
        self.assertIn("deleted nothing", out[0])
        self.assert_untouched(t)

    def test_freed_space_is_measured_on_the_targets_file_system(self):
        # $HOME on another file system than the worktrees, e.g. /workplace on a Linux desktop
        t = make_target(os.path.join(self.root, "proj"), days=30)
        write(os.path.join(t, "debug", "deps", "libbig-abc.rlib"), b"x" * (32 << 20))
        age_tree(t, 30)
        other_volume_home = os.path.join(self.tmp, "home-on-another-volume")
        os.makedirs(other_volume_home)
        real_free_bytes = gc.free_bytes
        measured = []

        def free_bytes(path):
            measured.append(path)
            return 1 << 40 if path == other_volume_home else real_free_bytes(path)

        out = []
        with mock.patch.dict(os.environ, {"HOME": other_volume_home}), \
                mock.patch.object(gc, "free_bytes", free_bytes):
            gc.run(True, 7, [self.root], out.append)
        self.assert_cleaned(t)
        freed = [line for line in out if line.startswith("freed ")]
        self.assertEqual(len(freed), 1, out)
        self.assertIn("MiB", freed[0])
        self.assertNotIn(other_volume_home, measured)

    def test_summary_says_what_is_free_on_each_file_system(self):
        workplace = os.path.join(self.tmp, "workplace")
        make_target(os.path.join(workplace, "proj"), days=30)
        real_stat = os.stat

        def stat_(path, *args, **kwargs):
            st = real_stat(path, *args, **kwargs)
            if not gc.contains(workplace, os.fspath(path)):
                return st
            fields = list(st)
            fields[stat.ST_DEV] += 1  # as if a second disk were mounted on workplace
            return os.stat_result(fields)

        out = []
        with mock.patch.dict(os.environ, {"HOME": self.root}), mock.patch.object(gc.os, "stat", stat_), \
                mock.patch.object(gc.os.path, "ismount", lambda p: p in (workplace, os.sep)):
            gc.run(True, 7, [self.root, workplace], out.append)
        self.assertIn(" free on ~, ", out[-1])
        self.assertTrue(out[-1].endswith(" free on " + workplace), out[-1])

    def test_delete_refuses_while_another_run_holds_the_lock(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.hold_lock(SCRIPT)
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 1)
        self.assertIn("another run is in progress", r.stderr)
        self.assert_untouched(t)

    def test_delete_refuses_while_another_copy_of_the_script_runs(self):
        # The global hook runs ~/bin/cargo-target-gc, the pre-commit hook each worktree's own copy.
        t = make_target(os.path.join(self.root, "proj"), days=30)
        other_copy = os.path.join(self.root, "bin", "cargo-target-gc")
        os.makedirs(os.path.dirname(other_copy))
        shutil.copy(SCRIPT, other_copy)
        nothing = os.path.join(self.tmp, "nothing-to-scan")
        os.makedirs(nothing)
        env = dict(os.environ, HOME=self.root, XDG_CACHE_HOME=self.cache, CARGO_TARGET_GC_ROOTS=nothing,
                   CARGO_TARGET_GC_TEST_DELAY="10")
        other_run = subprocess.Popen([sys.executable, other_copy, "--background"], env=env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(other_run.wait)
        self.addCleanup(other_run.kill)
        time.sleep(1)
        self.assertIsNone(other_run.poll(), "the other run exited early")
        r = self.run_cli("--delete")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("another run is in progress", r.stderr)
        self.assert_untouched(t)

    def test_stray_arguments_are_rejected_outside_hook_mode(self):
        r = self.run_cli("--delete", "oops")
        self.assertNotEqual(r.returncode, 0)

    def test_negative_threshold_is_rejected(self):
        r = self.run_cli("--older-than", "-1")
        self.assertNotEqual(r.returncode, 0)

    def test_worktrees_cleans_only_the_repos_other_worktrees(self):
        main_target, wt_target = self.repo_with_worktree()
        other = make_target(os.path.join(self.root, "other"), days=30)
        r = self.run_cli("--worktrees", "--delete", cwd=os.path.join(self.root, "wt"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_cleaned(main_target)
        self.assert_untouched(wt_target)
        self.assert_untouched(other)

    def test_worktrees_spares_a_worktree_inside_another(self):
        main_target, _ = self.repo_with_worktree()
        nested = os.path.join(self.root, "main", "worktrees", "x")
        self.git("-C", os.path.join(self.root, "main"), "worktree", "add", "-q", nested)
        nested_target = make_target(nested, days=30)
        r = self.run_cli("--worktrees", "--delete", cwd=nested)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_cleaned(main_target)
        self.assert_untouched(nested_target)

    def test_worktrees_spares_its_own_worktree_with_another_inside(self):
        main_target, _ = self.repo_with_worktree()
        main = os.path.join(self.root, "main")
        here = os.path.join(main, "a")
        self.git("-C", main, "worktree", "add", "-q", here)
        self.git("-C", main, "worktree", "add", "-q", os.path.join(here, "b"))
        here_target = make_target(here, days=30)
        r = self.run_cli("--worktrees", "--delete", cwd=here)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_cleaned(main_target)
        self.assert_untouched(here_target)

    def test_worktrees_skips_a_path_reused_after_rm_rf(self):
        # git still lists a worktree removed with rm -rf: as a worktree when another
        # repo is cloned to its path, as prunable when plain files are put there
        self.repo_with_worktree()
        main, wt, wt2 = (os.path.join(self.root, n) for n in ("main", "wt", "wt2"))
        self.git("-C", main, "worktree", "add", "-q", wt2)
        shutil.rmtree(wt)
        shutil.rmtree(wt2)
        self.git("init", "-q", wt)
        other_repo = make_target(wt, days=30)
        plain = make_target(os.path.join(wt2, "unrelated"), days=30)
        r = self.run_cli("--worktrees", "--delete", cwd=main)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_untouched(other_repo)
        self.assert_untouched(plain)

    def test_worktrees_skips_a_repo_inside_a_worktree(self):
        # e.g. an aws-sdk-rust clone kept, gitignored, in a smithy-rs worktree
        _, wt_target = self.repo_with_worktree()
        clone = os.path.join(self.root, "wt", "aws-sdk-rust")
        self.git("init", "-q", clone)
        nested = make_target(clone, days=30)
        r = self.run_cli("--worktrees", "--delete", cwd=os.path.join(self.root, "main"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_cleaned(wt_target)
        self.assert_untouched(nested)

    def test_worktrees_of_a_bare_repo_are_cleaned(self):
        main_target, wt_target = self.repo_with_worktree()
        bare = os.path.join(self.root, "repo.git")
        self.git("clone", "-q", "--bare", os.path.join(self.root, "main"), bare)
        a, b = os.path.join(self.root, "a"), os.path.join(self.root, "b")
        self.git("-C", bare, "worktree", "add", "-q", a)
        self.git("-C", bare, "worktree", "add", "-q", "--detach", b)
        a_target, b_target = make_target(a, days=30), make_target(b, days=30)
        r = self.run_cli("--worktrees", "--delete", cwd=a)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_cleaned(b_target)
        for t in (a_target, main_target, wt_target):
            self.assert_untouched(t)

    def test_worktrees_linked_by_relative_paths_are_cleaned(self):
        main_target, wt_target = self.repo_with_worktree()
        main = os.path.join(self.root, "main")
        try:
            self.git("-C", main, "worktree", "repair", "--relative-paths")
        except subprocess.CalledProcessError:
            self.skipTest("git is older than 2.48")
        with open(os.path.join(self.root, "wt", ".git")) as f:
            self.assertEqual(f.read(), "gitdir: ../main/.git/worktrees/wt\n")
        r = self.run_cli("--worktrees", "--delete", cwd=main)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_cleaned(wt_target)
        self.assert_untouched(main_target)

    def test_worktrees_keep_marker_at_a_worktrees_top_keeps_its_nested_targets(self):
        # smithy-rs builds into tools/target, rust-runtime/target and so on
        self.repo_with_worktree()
        wt = os.path.join(self.root, "wt")
        nested = make_target(os.path.join(wt, "tools"), days=30)
        write(os.path.join(wt, ".cargo-target-gc-keep"), b"")
        r = self.run_cli("--worktrees", "--delete", cwd=os.path.join(self.root, "main"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_untouched(nested)

    def worktree_added_in_another_case(self):
        """A worktree added as ~/Work/feature where ~/work is on disk. git lists it as
        typed; git's top dir and the kernel's process paths use the case on disk."""
        main = os.path.join(self.root, "main")
        os.makedirs(os.path.join(self.root, "work"))
        if not os.path.isdir(os.path.join(self.root, "WORK")):
            self.skipTest("needs a case-insensitive file system")
        self.git("-C", main, "worktree", "add", "-q", os.path.join(self.root, "Work", "feature"))
        return main, os.path.join(self.root, "work", "feature")

    def test_worktrees_spares_its_own_worktree_listed_in_another_case(self):
        main_target, _ = self.repo_with_worktree()
        _, here = self.worktree_added_in_another_case()
        here_target = make_target(here, days=30)
        r = self.run_cli("--worktrees", "--delete", cwd=here)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_cleaned(main_target)
        self.assert_untouched(here_target)

    def test_worktrees_sees_a_program_running_in_a_worktree_listed_in_another_case(self):
        self.repo_with_worktree()
        main, other = self.worktree_added_in_another_case()
        t = make_target(other, days=30)
        self.start_program_in(t)
        r = self.run_cli("--worktrees", "--delete", cwd=main)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_untouched(t)

    def test_worktrees_sees_cargo_working_in_a_worktree_listed_in_another_case(self):
        self.repo_with_worktree()
        main, other = self.worktree_added_in_another_case()
        t = make_target(other, days=30)
        tools = os.path.join(self.tmp, "bin")
        os.makedirs(tools)
        cargo = os.path.join(tools, "cargo")
        shutil.copy(sleeper(), cargo)
        proc = subprocess.Popen([cargo], cwd=os.path.join(self.root, "Work", "feature"))
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        time.sleep(0.3)
        self.assertIsNone(proc.poll(), "the test program died at launch")
        r = self.run_cli("--worktrees", "--delete", cwd=main)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_untouched(t)

    def test_a_root_typed_in_another_case_still_sees_running_programs(self):
        t = make_target(os.path.join(self.root, "Desktop", "proj"), days=30)
        if not os.path.isdir(os.path.join(self.root, "DESKTOP")):
            self.skipTest("needs a case-insensitive file system")
        self.start_program_in(t)
        r = self.run_cli("--root", os.path.join(self.root, "desktop"), "--delete")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assert_untouched(t)

    def test_worktrees_hint_keeps_the_flag(self):
        self.repo_with_worktree()
        r = self.run_cli("--worktrees", cwd=os.path.join(self.root, "wt"))
        self.assertIn("Delete with: %s --delete --worktrees" % SCRIPT, r.stdout)

    def test_worktrees_needs_a_git_repo(self):
        r = self.run_cli("--worktrees", cwd=self.root)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("not in a git repo", r.stderr)


class Hook(Base):
    def setUp(self):
        super().setUp()
        self.addCleanup(self.wait_for_background_runs)

    def stamp(self):
        return os.path.join(self.cache, "cargo-target-gc", "last-run")

    def test_hook_returns_at_once_and_deletes_in_background(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        start = time.time()
        r = self.run_cli("--hook", "0" * 40, "a" * 40, "1", env={"CARGO_TARGET_GC_TEST_DELAY": "3"})
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertLess(time.time() - start, 2.5, "hook waited for the background run")
        self.assertEqual(r.stdout + r.stderr, "")
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        self.assert_cleaned(t)
        self.assertIn("~/proj/target", self.log_text())

    def test_hook_runs_at_most_once_per_interval(self):
        self.run_cli("--hook")
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        t = make_target(os.path.join(self.root, "proj"), days=30)
        r = self.run_cli("--hook")
        self.assertEqual(r.returncode, 0, r.stderr)
        time.sleep(2)
        self.assert_untouched(t)
        self.assertEqual(self.log_text().count("done"), 1)

    def test_hook_waits_six_hours_between_runs(self):
        write(self.stamp(), b"")
        five_hours_ago = time.time() - 5 * 3600
        os.utime(self.stamp(), (five_hours_ago, five_hours_ago))
        self.assertEqual(self.run_cli("--hook").returncode, 0)
        self.assertAlmostEqual(os.stat(self.stamp()).st_mtime, five_hours_ago, delta=1)
        seven_hours_ago = time.time() - 7 * 3600
        os.utime(self.stamp(), (seven_hours_ago, seven_hours_ago))
        self.assertEqual(self.run_cli("--hook").returncode, 0)
        self.assertGreater(os.stat(self.stamp()).st_mtime, time.time() - 60)
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())

    def test_hook_spares_the_worktree_it_runs_in(self):
        proj = os.path.join(self.root, "proj")
        t = make_target(proj, days=30)
        other = make_target(os.path.join(self.root, "other"), days=30)
        r = self.run_cli("--hook", cwd=proj)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        self.assert_untouched(t)
        self.assert_cleaned(other)

    def background(self, complete):
        env = {"XDG_CACHE_HOME": self.cache, "HOME": self.root, "CARGO_TARGET_GC_ROOTS": self.root}
        with mock.patch.dict(os.environ, env), mock.patch.object(gc, "run", lambda *a, **k: (0, complete)), \
                mock.patch.object(gc, "take_run_lock", lambda: 99), mock.patch("builtins.print"):
            return gc.main(["--background"])

    def test_an_incomplete_background_run_retries_in_an_hour(self):
        write(self.stamp(), b"")
        self.assertEqual(self.background(complete=False), 0)
        age = time.time() - os.stat(self.stamp()).st_mtime
        self.assertAlmostEqual(age, gc.HOOK_INTERVAL - gc.RETRY_AFTER, delta=60)

    def test_a_complete_background_run_keeps_the_stamp(self):
        write(self.stamp(), b"")
        before = os.stat(self.stamp()).st_mtime
        self.background(complete=True)
        self.assertAlmostEqual(os.stat(self.stamp()).st_mtime, before, delta=1)

    def test_background_run_respects_the_run_lock(self):
        t = make_target(os.path.join(self.root, "proj"), days=30)
        self.hold_lock(SCRIPT)
        r = self.run_cli("--background")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_untouched(t)

    def test_hook_starts_the_run_at_background_priority_with_its_worktree(self):
        with mock.patch.dict(os.environ, {"XDG_CACHE_HOME": self.cache}), mock.patch("subprocess.Popen") as popen:
            self.assertEqual(gc.hook(["--hook"]), 0)
        cmd = popen.call_args[0][0]
        if os.path.exists("/usr/sbin/taskpolicy"):
            self.assertEqual(cmd[:2], ["/usr/sbin/taskpolicy", "-b"])
        self.assertEqual(cmd[cmd.index("--in-use") + 1], os.getcwd())

    def test_hook_still_runs_when_the_log_cannot_be_written(self):
        os.makedirs(os.path.join(self.cache, "cargo-target-gc", "gc.log"))  # a dir, so open() fails
        t = make_target(os.path.join(self.root, "proj"), days=30)
        r = self.run_cli("--hook")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(self.wait_for(lambda: not os.path.exists(os.path.join(t, "debug", "deps"))))

    def test_hook_still_spawns_when_the_disk_is_full(self):
        def no_space(*args, **kwargs):
            raise OSError(errno.ENOSPC, os.strerror(errno.ENOSPC))

        with mock.patch.dict(os.environ, {"XDG_CACHE_HOME": self.cache}), \
                mock.patch.object(gc.os, "utime", no_space), \
                mock.patch("subprocess.Popen") as popen:
            self.assertEqual(gc.hook(["--hook"]), 0)
        self.assertEqual(popen.call_count, 1)
        self.assertIn("--background", popen.call_args[0][0])

    def hook_runs_within_the_interval(self, free):
        write(self.stamp(), b"")
        with mock.patch.dict(os.environ, {"XDG_CACHE_HOME": self.cache}), \
                mock.patch.object(gc, "free_bytes", lambda path: free), \
                mock.patch("subprocess.Popen") as popen:
            self.assertEqual(gc.hook(["--hook"]), 0)
        return popen.call_count == 1

    def test_hook_runs_on_every_git_command_while_the_disk_is_full(self):
        self.assertTrue(self.hook_runs_within_the_interval(free=gc.DISK_FULL - 1))

    def test_hook_waits_out_the_interval_while_space_is_free(self):
        self.assertFalse(self.hook_runs_within_the_interval(free=gc.DISK_FULL))

    def test_hook_exits_zero_when_the_state_dir_is_read_only(self):
        # e.g. ~/.cache made by sudo; post-checkout's exit code becomes git checkout's
        state = os.path.join(self.cache, "cargo-target-gc")
        os.makedirs(state)
        os.chmod(state, 0o500)
        self.addCleanup(os.chmod, state, 0o755)
        r = self.run_cli("--hook")
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))

    def test_hook_never_fails_the_git_command(self):
        r = self.run_cli("--hook", env={"XDG_CACHE_HOME": "/dev/null/not-a-dir"})
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))

    def test_hook_rotates_a_big_log(self):
        log = os.path.join(self.cache, "cargo-target-gc", "gc.log")
        write(log, b"x" * (gc.MAX_LOG_BYTES + 1))
        self.assertEqual(self.run_cli("--hook").returncode, 0)
        self.assertEqual(os.path.getsize(log + ".1"), gc.MAX_LOG_BYTES + 1)
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        self.assertLess(os.path.getsize(log), 10000)

    def test_hook_passes_older_than_to_the_background_run(self):
        t = make_target(os.path.join(self.root, "proj"), days=10)
        r = self.run_cli("--hook", "--older-than", "30")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        self.assertIn("--older-than 30,", self.log_text())
        self.assert_untouched(t)

    def test_hook_with_worktrees_cleans_the_repos_other_worktrees(self):
        main_target, wt_target = self.repo_with_worktree()
        other = make_target(os.path.join(self.root, "other"), days=30)
        r = self.run_cli("--hook", "--worktrees", cwd=os.path.join(self.root, "wt"))
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        self.assert_cleaned(main_target)
        self.assert_untouched(wt_target)
        self.assert_untouched(other)

    def test_hook_with_worktrees_skips_a_repo_inside_a_worktree(self):
        _, wt_target = self.repo_with_worktree()
        clone = os.path.join(self.root, "wt", "aws-sdk-rust")
        self.git("init", "-q", clone)
        nested = make_target(clone, days=30)
        r = self.run_cli("--hook", "--worktrees", cwd=os.path.join(self.root, "main"))
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        self.assert_cleaned(wt_target)
        self.assert_untouched(nested)

    def test_hook_with_worktrees_outside_a_repo_does_nothing(self):
        r = self.run_cli("--hook", "--worktrees", cwd=self.root)
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))
        self.assertFalse(os.path.exists(self.stamp()))


@unittest.skipUnless(os.path.exists(PRE_COMMIT_HOOK), "needs the smithy-rs checkout around this dir")
class PreCommitHook(Base):
    def setUp(self):
        super().setUp()
        self.addCleanup(self.wait_for_background_runs)

    def run_hook(self, cwd):
        # The hook runs the tool from the worktree it runs in.
        tool = os.path.join(cwd, "tools", "cargo-target-gc", "cargo-target-gc")
        if not os.path.lexists(tool):
            os.makedirs(os.path.dirname(tool))
            os.symlink(SCRIPT, tool)
        env = dict(os.environ, HOME=self.root, XDG_CACHE_HOME=self.cache, GIT_CONFIG_GLOBAL=os.devnull,
                   GIT_CONFIG_NOSYSTEM="1")
        return subprocess.run([PRE_COMMIT_HOOK], cwd=cwd, env=env, capture_output=True, text=True, timeout=60)

    def test_pre_commit_hook_does_nothing_until_turned_on(self):
        main_target, wt_target = self.repo_with_worktree()
        wt = os.path.join(self.root, "wt")
        r = self.run_hook(wt)
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))
        self.assertFalse(os.path.exists(os.path.join(self.cache, "cargo-target-gc", "last-run")))
        self.assert_untouched(main_target)
        self.git("-C", wt, "config", "smithy-rs.cargoTargetGc", "true")
        r = self.run_hook(wt)
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))
        self.assertTrue(self.wait_for(lambda: "done" in self.log_text()), self.log_text())
        self.assert_cleaned(main_target)
        self.assert_untouched(wt_target)


if __name__ == "__main__":
    unittest.main()
