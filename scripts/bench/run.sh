#!/usr/bin/env bash
# The performance harness of the optimisation campaign: builds the release
# `mp` and the harness, makes the fixtures once, measures the daemon, the CLI
# and the TUI on an isolated daemon, and writes one result file.
#
#   scripts/bench/run.sh [--scales 5k,50k]
#
# Result: /var/tmp/mp-perf/results/<UTC timestamp>_<git short sha>.json, its
# path printed last. Compare two with scripts/bench/compare.sh A.json B.json.
# What each metric measures: docs/baselines/perf-campaign/README.md.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
scratch=${MP_PERF_DIR:-/var/tmp/mp-perf}
scales=5k,50k
if [[ ${1:-} == --scales ]]; then
    scales=$2
fi
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-6}

# `mp` on its own first: built together with an example, the dev-dependency
# features (`test-support`) would unify into the binary under test.
cargo build --release --quiet --bin mp
cargo build --release --quiet --example mkfixture --example perfbench

# The fixtures, cached under the scratch root and remade whenever the
# generator or its arguments change.
declare -A rows=([5k]=5000 [50k]=50000)
gen=$(git hash-object examples/mkfixture.rs)
IFS=, read -ra wanted <<<"$scales"
for scale in "${wanted[@]}"; do
    n=${rows[$scale]:?unknown scale $scale (5k or 50k)}
    dir=$scratch/fixtures/$scale
    stamp="$gen --rows $n --threaded --rich --needles 10"
    if [[ $(cat "$dir/.stamp" 2>/dev/null) != "$stamp" ]]; then
        echo "[run.sh] making the $scale fixture (once; the 50k one takes several minutes)" >&2
        rm -rf "$dir"
        mkdir -p "$scratch/fixtures"
        target/release/examples/mkfixture --out "$dir" --rows "$n" --threaded --rich --needles 10 >&2
        echo "$stamp" >"$dir/.stamp"
    fi
done

out=$scratch/results/$(date -u +%Y%m%dT%H%M%SZ)_$(git rev-parse --short HEAD).json
target/release/examples/perfbench run \
    --mp "$repo/target/release/mp" \
    --fixtures "$scratch/fixtures" \
    --work "$scratch/work" \
    --out "$out" \
    --scales "$scales" \
    --noisy scripts/bench/noisy.txt
echo "$out"
