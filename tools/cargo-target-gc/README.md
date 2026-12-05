# cargo-target-gc

Every worktree and clone builds into its own cargo `target/` directory, and those directories are what fill the disk: a smithy-rs `target/` can pass 40 GB. `cargo-target-gc` finds the target directories under your home directory and `/tmp` that nothing has built in for 7 days, and deletes their build output.

## Usage

```sh
tools/cargo-target-gc/cargo-target-gc                  # list idle target dirs and the space each would free
tools/cargo-target-gc/cargo-target-gc --delete         # delete their build output
tools/cargo-target-gc/cargo-target-gc --older-than 3   # idle threshold in days (default 7)
tools/cargo-target-gc/cargo-target-gc --root DIR       # scan DIR instead of ~ and /tmp (repeatable)
tools/cargo-target-gc/cargo-target-gc --worktrees      # scan this repo's other worktrees instead
```

It needs Python 3.9 or later. It is tested on macOS; on Linux it lists running programs from `/proc`. On `PATH` as `cargo-target-gc`, it also runs as `cargo target-gc`.

## What it deletes

A target directory is any directory, whatever its name, that holds the `CACHEDIR.TAG` cargo writes plus `.rustc_info.json` or a cargo lock file. It is idle when nothing in its top three levels, and no directory at any depth, changed within the threshold.

`--delete` removes what cargo creates, judged by name: the build output in each profile directory (`deps/`, `build/`, `incremental/`, `.fingerprint/`, and every executable or library file, including copies you saved there), plus `doc/`, `package/`, and `tmp/`. The directory itself, `CACHEDIR.TAG`, the lock files and the directories holding them, and anything else in it, such as criterion baselines, stay. The next build there starts from scratch.

It leaves a target directory alone when:

- cargo holds one of its lock files,
- a running program was started from inside it, or cargo, rustc, or rustdoc is working in its project,
- it looks like a project (`Cargo.toml` or `.git` inside),
- a `.cargo-target-gc-keep` file is inside it or next to it.

## The pre-commit hook

Once you have run `pre-commit install`, `.pre-commit-hooks/cargo-target-gc.sh` runs `cargo-target-gc --hook --worktrees` on every commit. It deletes idle build output in this repo's other worktrees, never in the worktree you commit in, in the background at low priority, so the commit does not wait. It runs at most every 6 hours, on the same clock as the global hook below. Skip it for one commit with `SKIP=cargo-target-gc git commit`, or keep a worktree's build with a `.cargo-target-gc-keep` file.

## Running it for every checkout

As a global git hook, it deletes idle build output, as `--delete` does, in the background at low priority after checkouts, switches, `git worktree add`, merges, and pulls. It runs at most every 6 hours: hourly after a run that could not see or check everything, and on every git command while the disk is full. It spares the worktree of the git command that starts the run; for `git worktree add`, that is the new worktree.

```sh
mkdir -p ~/bin && rm -f ~/bin/cargo-target-gc && install -m 755 tools/cargo-target-gc/cargo-target-gc ~/bin/
git config --global hook.cargo-target-gc.command '"$HOME/bin/cargo-target-gc" --hook >/dev/null 2>&1 || true'
git config --global --add hook.cargo-target-gc.event post-checkout
git config --global --add hook.cargo-target-gc.event post-merge
```

The hook runs the copy in `~/bin`, so checking out a branch that changes or lacks this file does not change what runs. `git hook list post-checkout` prints `cargo-target-gc` when your git supports config-based hooks. Each run adds a `start:` line and its results to `~/.cache/cargo-target-gc/gc.log` (`$XDG_CACHE_HOME/cargo-target-gc/gc.log` when that is set). If your first checkout after installing adds nothing there, the hook is not running.

To remove the hook:

```sh
git config --global --remove-section hook.cargo-target-gc
```

## Limits

It does not scan `~/Documents`, `~/Downloads`, `~/Library`, or the other home folders macOS guards with a permission prompt, apart from `~/Desktop`; pass `--root` to scan one. It does not see files a program holds open, other than the program's own executable and the projects cargo, rustc, and rustdoc are working in. The hook spares only the worktree of the git command that starts a run, not worktrees git ran in between runs, and not a target directory that worktree builds into elsewhere. Custom profile directories (`target/<profile>/`) are left alone. Build directories under `~/.cargo/build` are found only where cargo wrote a `CACHEDIR.TAG`.

## Tests

```sh
python3 -m unittest discover -s tools/cargo-target-gc
```

The tests compile a small C program, so they need `cc`.
