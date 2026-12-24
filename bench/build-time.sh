#!/bin/bash
# build-time.sh: clean and incremental dev builds of apps/notes, on 8 threads, in a throwaway target directory
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_BUILD_JOBS=8
CARGO_TARGET_DIR=$(mktemp -d -p "$HOME/.cache")
export CARGO_TARGET_DIR
file=apps/notes/src/note.rs
cp "$file" "$CARGO_TARGET_DIR.src"
trap 'cp "$CARGO_TARGET_DIR.src" "$file"; rm -rf "$CARGO_TARGET_DIR" "$CARGO_TARGET_DIR.src" "$CARGO_TARGET_DIR.log"' EXIT

measure_build() {
    local label=$1 started
    shift
    started=$(date +%s%N)
    if ! taskset -c 0-7 "$@" >"$CARGO_TARGET_DIR.log" 2>&1; then
        tail -20 "$CARGO_TARGET_DIR.log" >&2
        return 1
    fi
    printf '%s %dms\n' "$label" "$(( ($(date +%s%N)-started)/1000000 ))"
}

echo "crates=$(cargo tree -e normal,build --prefix none -p notes | sed 's/ (.*//' | sort -u | wc -l)"
measure_build 'clean dev' cargo build -p notes
for k in 1 2 3 4 5; do
    sed -i "s/ LIMIT 2[0-9]*/ LIMIT 2$k/" "$file"
    measure_build 'edit app' cargo build -p notes
done
measure_build 'clean release' cargo build --release -p notes
