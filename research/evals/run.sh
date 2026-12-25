#!/bin/bash
# run.sh <iteration> <eval-name> <with_skill|without_skill> <run-number> <port-base> [model]
# Runs one headless Claude Code session in a sandbox and saves everything next to the outputs.
# Both arms get the same toolchain, caches, database server, prompt and model. Only with_skill sees the skill and
# the mote command. Neither sees this repository, other projects, memory files or the owner's skills.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); it=$1 name=$2 arm=$3 n=$4 port=$5 model=${6:-claude-sonnet-5-6}
lab=$HOME/.cache/mote-eval                       # toolchain/, cargo/, mote/ (installed command), mote.git (mirror), skill/
run=$lab/runs/$it/$name/$arm/run-$n; saved=$here/$it/$name/$arm/run-$n
[[ ! -e $run && ! -e $saved ]] || { echo "exists: $run or $saved" >&2; exit 1; }
mkdir -p "$run"/{work,transcripts,tmp} "$saved"
db=eval_$(echo "${it}_${name}_${arm}_$n" | tr -c 'a-z0-9\n' _ | cut -c1-55)
podman exec leanlab-pg psql -h 127.0.0.1 -p 55432 -U postgres -qc "create database $db"
cp ~/.claude.json "$run/claude.json"
extra=()
if [[ $arm == with_skill ]]; then
    mkdir -p "$run/work/.claude/skills"; cp -r "$lab/skill/build-lean-rust-stack" "$run/work/.claude/skills/"
    rm -rf "$run/work/.claude/skills/build-lean-rust-stack/evals"
    extra+=(--ro-bind "$lab/mote" /opt/mote --ro-bind "$lab/mote.git" /opt/mote.git
        --setenv GIT_CONFIG_COUNT 2 --setenv GIT_CONFIG_KEY_0 url.file:///opt/mote.git.insteadOf --setenv GIT_CONFIG_VALUE_0 https://github.com/olegpustovit/mote
        --setenv GIT_CONFIG_KEY_1 safe.directory --setenv GIT_CONFIG_VALUE_1 '*' --setenv CARGO_NET_GIT_FETCH_WITH_CLI true)
fi
prompt=$(python3 -c 'import json,sys; print(next(e["prompt"] for e in json.load(open(sys.argv[1]))["evals"] if e["name"]==sys.argv[2]))' "$here/evals.json" "$name")
prompt+="

About this machine: your output folder is /work, which is empty and yours alone. Rust 1.100.1 with clippy, rustfmt and the x86_64-unknown-linux-musl target, bun and node are installed. There is no podman or docker. PostgreSQL 18 for development and tests: postgres://postgres:lab@127.0.0.1:55432/$db (you may create more databases whose names start with $db). Other work runs on this machine, so let your servers listen only on ports $port to $((port + 9)). Nobody is there to answer questions: decide yourself and finish the work."
printf '%s' "$prompt" > "$saved/prompt.txt"
start=$(date +%s)
set +e
timeout 5400 bwrap --die-with-parent --unshare-pid --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/sbin /sbin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
    --ro-bind /etc /etc --ro-bind /run/systemd/resolve /run/systemd/resolve --proc /proc --dev /dev --bind "$run/tmp" /tmp \
    --tmpfs "$HOME" --bind ~/.claude ~/.claude --tmpfs ~/.claude/skills --tmpfs ~/.claude/plugins --tmpfs ~/.claude/plans --tmpfs ~/.claude/file-history --tmpfs ~/.claude/backups --ro-bind /dev/null ~/.claude/history.jsonl --bind "$run/transcripts" ~/.claude/projects --bind "$run/claude.json" ~/.claude.json \
    --ro-bind ~/.local/share/claude ~/.local/share/claude --ro-bind ~/.bun/bin ~/.bun/bin --ro-bind "$(readlink -f ~/.local/bin/node)" /opt/node/bin/node \
    --ro-bind "$lab/toolchain" /opt/rust --bind "$lab/cargo" /opt/cargo --bind "$run/work" /work --chdir /work \
    --setenv PATH "/opt/rust/bin:/opt/mote/bin:/opt/node/bin:$HOME/.bun/bin:/usr/bin:/usr/sbin" --setenv CARGO_HOME /opt/cargo --unsetenv CLAUDECODE "${extra[@]}" \
    "$(readlink -f ~/.local/bin/claude)" -p "$prompt" --model "$model" --effort high --output-format json --setting-sources project --strict-mcp-config \
    --permission-mode acceptEdits --allowedTools Bash Read Write Edit Glob Grep Skill WebFetch WebSearch TodoWrite Agent > "$saved/result.json" 2> "$saved/stderr.txt" < /dev/null
code=$?
set -e
end=$(date +%s)
python3 - "$saved" "$run" "$code" "$((end - start))" "$arm" "$model" <<'PY'
import glob, json, pathlib, re, sys
saved, run, code, secs, arm, model = pathlib.Path(sys.argv[1]), sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), sys.argv[5], sys.argv[6]
try: r = json.loads((saved / "result.json").read_text())
except ValueError: r = {}
if isinstance(r, list): r = next((x for x in reversed(r) if x.get("type") == "result"), {})
u = r.get("usage", {})
used = any('"skill":"build-lean-rust-stack"' in open(f, errors="ignore").read().replace(" ", "") for f in glob.glob(run + "/transcripts/**/*.jsonl", recursive=True))
total = sum(u.get(k, 0) or 0 for k in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"))
(saved / "timing.json").write_text(json.dumps({"total_tokens": total, "duration_ms": r.get("duration_ms", secs * 1000), "total_duration_seconds": secs, "api_ms": r.get("duration_api_ms"), "turns": r.get("num_turns"),
    "input": u.get("input_tokens"), "cache_write": u.get("cache_creation_input_tokens"), "cache_read": u.get("cache_read_input_tokens"), "output": u.get("output_tokens"), "cost_usd": r.get("total_cost_usd"),
    "exit": code, "model": model, "skill_loaded": used, "models": r.get("modelUsage")}, indent=1) + "\n")
(saved / "final_message.md").write_text(str(r.get("result", "")) + "\n")
(saved / "result.json").unlink(missing_ok=True)
PY
[[ -s $saved/stderr.txt ]] || rm -f "$saved/stderr.txt"
echo "$name $arm run-$n: exit $code after $((end - start)) s, outputs in $run/work"
