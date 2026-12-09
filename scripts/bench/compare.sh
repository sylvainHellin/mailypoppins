#!/usr/bin/env bash
# Compare two result files of scripts/bench/run.sh: each metric's before and
# after headline (p50, or the value), its p95 and the change, largest change
# first. A metric listed in scripts/bench/noisy.txt, or flagged noisy in
# either file, is marked and never counted as moved.
#
#   scripts/bench/compare.sh BEFORE.json AFTER.json [--threshold 10]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
(cd "$repo" && CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-6} cargo build --release --quiet --example perfbench)
exec "$repo/target/release/examples/perfbench" compare --noisy "$repo/scripts/bench/noisy.txt" "$@"
