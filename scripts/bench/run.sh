#!/usr/bin/env bash
# The performance harness of the optimisation campaign: builds the release
# `mp` and the harness, makes the fixtures once, measures the daemon, the CLI
# and the TUI on an isolated daemon, and writes one result file.
#
#   scripts/bench/run.sh [--scales 5k,50k]
#   scripts/bench/run.sh --ab <old mp> <new mp> [--old-tui <old perfbench>] [--scales 5k,50k]
#
# Result: /var/tmp/mp-perf/results/<UTC timestamp>_<git short sha>.json, its
# path printed last. Compare two with scripts/bench/compare.sh A.json B.json.
# With --ab, two daemons (the old and the new binary, each on its own copy of
# the fixture) answer the same cases in alternating order, and the table gives
# the ratio new/old of each time with its interval; the result goes to
# /var/tmp/mp-perf/results/ab_<UTC timestamp>.json. With --old-tui, a
# perfbench built from the old tree (scripts/bench/build-old.sh) runs the old
# TUI on the old daemon while this tree's runs the new, and the TUI's times
# are paired too.
# What each metric measures: docs/baselines/perf-campaign/README.md.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
scratch=${MP_PERF_DIR:-/var/tmp/mp-perf}
scales=5k,50k
old='' new='' old_tui=()
while (($#)); do
    case $1 in
    --scales) scales=$2; shift 2 ;;
    --ab) old=$(realpath "$2"); new=$(realpath "$3"); shift 3 ;;
    --old-tui) old_tui=(--old-tui "$(realpath "$2")"); shift 2 ;;
    *) echo "usage: run.sh [--ab <old mp> <new mp> [--old-tui <old perfbench>]] [--scales 5k,50k]" >&2; exit 2 ;;
    esac
done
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

if [[ -n $old ]]; then
    out=$scratch/results/ab_$(date -u +%Y%m%dT%H%M%SZ).json
    target/release/examples/perfbench ab \
        --old "$old" \
        --new "$new" \
        --fixtures "$scratch/fixtures" \
        --work "$scratch/work" \
        --out "$out" \
        --scales "$scales" \
        "${old_tui[@]}"
    echo "$out"
    exit 0
fi

out=$scratch/results/$(date -u +%Y%m%dT%H%M%SZ)_$(git rev-parse --short HEAD).json
target/release/examples/perfbench run \
    --mp "$repo/target/release/mp" \
    --fixtures "$scratch/fixtures" \
    --work "$scratch/work" \
    --out "$out" \
    --scales "$scales" \
    --noisy scripts/bench/noisy.txt
echo "$out"
