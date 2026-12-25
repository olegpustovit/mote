#!/bin/bash
# build-time.sh: clean and incremental dev builds of apps/notes, on 8 threads, in a throwaway target directory
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_BUILD_JOBS=8
mkdir -p target
work=$(mktemp -d "$PWD/target/build-time.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/src"
git ls-files --cached --others --exclude-standard -z | tar --null -T - -cf - | tar -xf - -C "$work/src"
CARGO_TARGET_DIR=$work/build
export CARGO_TARGET_DIR
cd "$work/src"

measure_build() {
    local label=$1 started
    shift
    started=$(date +%s%N)
    if ! taskset -c 0-7 "$@" >"$work/build.log" 2>&1; then
        cat "$work/build.log" >&2
        return 1
    fi
    printf '%s %dms\n' "$label" "$(( ($(date +%s%N)-started)/1000000 ))"
}

crates=$(cargo tree -e normal,build --prefix none -p notes | sed 's/ (.*//' | sort -u | wc -l)
echo "crates=$crates"
measure_build 'clean dev' cargo build -p notes
# Edit only the copy, keeping the same Cargo command and compiler options.
for k in 1 2 3 4 5; do
    sed -i "s/ LIMIT 2[0-9]*/ LIMIT 2$k/" apps/notes/src/note.rs
    measure_build 'edit app' cargo build -p notes
done
measure_build 'clean release' cargo build --release -p notes
