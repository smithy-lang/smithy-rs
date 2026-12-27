# cargo-target-gc

Every worktree and clone builds into its own cargo `target/` directory, and those directories are what fill the disk: a smithy-rs `target/` can pass 40 GB. `cargo-target-gc` lists the target directories under your home directory and `/tmp` that nothing has built in for 7 days, and `--delete` deletes their build output. `tools/cargo-target-gc/cargo-target-gc --help` describes its options, what it deletes and keeps, and what it cannot detect.

It needs Python 3.9 or later. It is tested on macOS; on Linux it lists running programs from `/proc`. On `PATH` as `cargo-target-gc`, it also runs as `cargo target-gc`. It does not scan `~/Documents`, `~/Downloads`, `~/Library`, or the other home folders macOS guards with a permission prompt, apart from `~/Desktop`; pass `--root` to scan one.

## The pre-commit hook

The hook does nothing until you turn it on:

```sh
git config --global smithy-rs.cargoTargetGc true
```

Then, once you have run `pre-commit install`, `.pre-commit-hooks/cargo-target-gc.sh` runs `cargo-target-gc --hook --worktrees` on every commit. It deletes idle build output in this repo's other worktrees, never in the worktree you commit in, in the background at low priority, so the commit does not wait. It runs at most every 6 hours, on the same clock as the global hook below. Skip it for one commit with `SKIP=cargo-target-gc git commit`, keep a worktree's builds with a `.cargo-target-gc-keep` file at its top, or turn the hook off with `git config --global --unset smithy-rs.cargoTargetGc`.

## Running it for every checkout

As a global git hook, it deletes idle build output, as `--delete` does, in the background at low priority after checkouts, switches, `git worktree add`, merges, and pulls. It runs at most every 6 hours: hourly after a run that could not see or check everything, and on every git command while under 1 GiB is free. It spares the worktree of the git command that starts the run; for `git worktree add`, that is the new worktree.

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

## Tests

```sh
python3 -m unittest discover -s tools/cargo-target-gc
```

The tests compile a small C program, so they need `cc`.
