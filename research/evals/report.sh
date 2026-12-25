#!/bin/bash
# report.sh <iteration> <skill-creator-dir>: benchmark.json, benchmark.md and a review page for one iteration.
# The scripts of skill-creator want folders called eval-N and the outputs inside; this lays them out in a scratch folder.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); it=$1 sc=$2 runs=$HOME/.cache/mote-eval/runs/$1; w=$HOME/.cache/mote-eval/report/$1
rm -rf "$w"; mkdir -p "$w"; i=0
for e in reading-list-app mcp-and-ai-streaming webhook-relay-jobs $(ls "$here/$it"); do
    [[ -d $here/$it/$e && -z $(ls -d "$w"/eval-*-"$e" 2>/dev/null) ]] || continue
    d=$w/eval-$i-$e; cp -r "$here/$it/$e" "$d"; i=$((i+1))
    for r in "$d"/*/run-*; do
        a=$runs/$e/${r#"$d"/}/work/app; mkdir -p "$r/outputs"; cp "$r/final_message.md" "$r/outputs/"
        for f in README.md build.sh Cargo.toml src/main.rs; do [[ ! -f $a/$f ]] || cp "$a/$f" "$r/outputs/$(basename "$f")"; done
        python3 -c 'import json,sys; m=json.load(open(sys.argv[1]))["metrics"]; t=json.load(open(sys.argv[2])); json.dump({**m,**{k:t[k] for k in ("total_duration_seconds","turns","output","cost_usd","model")}},open(sys.argv[3],"w"),indent=1)' "$r/grading.json" "$r/timing.json" "$r/outputs/measurements.json"
    done
done
cd "$sc"; python3 -m scripts.aggregate_benchmark "$w" --skill-name build-lean-rust-stack >/dev/null
cp "$w"/benchmark.* "$here/$it/"
python3 eval-viewer/generate_review.py "$w" --skill-name build-lean-rust-stack --benchmark "$w/benchmark.json" --static "$w/review.html" >/dev/null
echo "$w/review.html"
