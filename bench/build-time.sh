#!/bin/bash
# build-time.sh: clean and incremental dev builds of apps/notes, on 8 threads, in a throwaway target directory
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_BUILD_JOBS=8
mkdir -p target
CARGO_TARGET_DIR=$(mktemp -d "$PWD/target/build-time.XXXXXX")
export CARGO_TARGET_DIR
trap 'rm -rf "$CARGO_TARGET_DIR"' EXIT

measure_build() {
    local label=$1 started
    shift
    started=$(date +%s%N)
    if ! taskset -c 0-7 "$@" >"$CARGO_TARGET_DIR/build.log" 2>&1; then
        cat "$CARGO_TARGET_DIR/build.log" >&2
        return 1
    fi
    printf '%s %dms\n' "$label" "$(( ($(date +%s%N)-started)/1000000 ))"
}

crates=$(cargo tree -e normal,build --prefix none -p notes | sed 's/ (.*//' | sort -u | wc -l)
echo "crates=$crates"
measure_build 'clean dev' cargo build -p notes
# Changing rustc arguments invalidates the app alone without writing to its sources.
for k in 1 2 3 4 5; do
    measure_build 'edit app' cargo rustc -p notes -- --cfg "mote_bench_edit=\"$k\""
done
measure_build 'clean release' cargo build --release -p notes
