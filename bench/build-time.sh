#!/bin/bash
# build-time.sh: clean and incremental dev builds of apps/notes, on 8 threads, in a throwaway target directory
cd "$(dirname "$0")/.."; export CARGO_BUILD_JOBS=8 CARGO_TARGET_DIR=$(mktemp -d -p "$HOME/.cache")
T(){ local s=$(date +%s%N); taskset -c 0-7 "$@" >$CARGO_TARGET_DIR.log 2>&1 || tail -5 $CARGO_TARGET_DIR.log; echo "$(( ($(date +%s%N)-s)/1000000 ))ms"; }
echo "crates=$(cargo tree -e normal,build --prefix none -p notes | sed 's/ (.*//' | sort -u | wc -l)"
f=apps/notes/src/note.rs; cp $f $CARGO_TARGET_DIR.src; trap 'cp $CARGO_TARGET_DIR.src $f; rm -rf $CARGO_TARGET_DIR*' EXIT
echo "clean dev $(T cargo build -p notes)"; for k in 1 2 3 4 5; do sed -i "s/ LIMIT 2[0-9]*/ LIMIT 2$k/" $f; echo "edit app $(T cargo build -p notes)"; done
echo "clean release $(T cargo build --release -p notes)"
