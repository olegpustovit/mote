# Evals

Each task is given to a headless Claude Code session in a sandbox, with and without the skill. `run.sh` starts one session, `grade.py` checks the finished program from the outside and measures memory, build time and size. Both arms get the same prompt, model, toolchain, package caches, database server and time limit. The arm with the skill also gets the `mote` command and the engine, both installed beforehand; the arm without it cannot see them or this repository.

`<iteration>/<task>/<arm>/run-N/` holds the prompt, the final message, `timing.json` (tokens, cost, time) and `grading.json`. The finished apps and full transcripts stay outside the repository, in `~/.cache/mote-eval/runs/`.
