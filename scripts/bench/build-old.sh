#!/usr/bin/env bash
# The old side of an A/B that times the TUI: `mp` and a `perfbench` built
# from <rev>, the harness itself taken from this tree so both TUI drivers run
# the same steps and print the same samples.
#
#   scripts/bench/build-old.sh <rev> [dir]
#
# dir defaults to $MP_PERF_DIR/old-<short rev> (MP_PERF_DIR: /var/tmp/mp-perf)
# and keeps its own target dir, so a second build of the same rev is quick.
# Prints the two binaries, for
#   scripts/bench/run.sh --ab <old mp> <new mp> --old-tui <old perfbench>
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
rev=$(git rev-parse --short "${1:?usage: build-old.sh <rev> [dir]}")
dir=${2:-${MP_PERF_DIR:-/var/tmp/mp-perf}/old-$rev}
src=$dir/src
export CARGO_TARGET_DIR=$dir/target
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-6}

rm -rf "$src"
mkdir -p "$src"
git archive "$rev" | tar -x -C "$src"
cp .cargo/config.toml "$src/.cargo/config.toml" 2>/dev/null || true
cd "$src"

# `mp` first and from the tree as it was, as run.sh builds it.
cargo build --release --quiet --bin mp
cp "$CARGO_TARGET_DIR/release/mp" "$dir/mp"

# The harness of this tree. A tree from before the list counted its rows gets
# a stub that answers 0, which only the `--count` pass reads.
cp "$repo/scripts/bench/perfbench.rs" scripts/bench/perfbench.rs
ui=clients/tui/src/ui/mod.rs
if [[ $(<"$ui") != *'pub fn list_rows_built'* ]]; then
    printf '\n/// Stub for a harness newer than this tree.\npub fn list_rows_built() -> usize {\n    0\n}\n' >>"$ui"
fi
# A tree from before the preview read left the draw has `view` read it, so
# the step the harness takes before each frame does nothing there.
if [[ $(<"$ui") != *'pub fn prepare'* ]]; then
    printf '\n/// Stub for a harness newer than this tree.\npub fn prepare(_: &mut crate::app::App) {}\n' >>"$ui"
fi
cargo build --release --quiet --example perfbench
cp "$CARGO_TARGET_DIR/release/examples/perfbench" "$dir/perfbench"

echo "$dir/mp"
echo "$dir/perfbench"
