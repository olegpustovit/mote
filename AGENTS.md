# Working on mote

mote exists to make web apps tiny, fast to build and fast to test. Every change is judged against the budgets below. Smaller code is a feature: delete before adding, and add no dependency that an app would have to compile for something it doesn't use.

## Budgets

Measured with the scripts in `bench/` on the development machine. A change may not make any of them worse without a reason written in the commit.

| What | Script | Today | Target |
| --- | --- | --- | --- |
| idle memory per app, 40 apps | `density.sh` | 137 KB (`MOTE_STATIC_LAYOUT=ro`) | keep (floor: 75 KB) |
| private memory per waiting HTTP connection | `speed.sh` (500 held) | 0.46 KB | 0.5 KB |
| private memory per live-update client | `live-sample.py` (static musl, 1,000 clients, fresh idle baseline) | 1.132 KB | 1 KB |
| allocations per read request | `load ... count` | 0 | 0 |
| clean dev build of apps/notes | `build-time.sh` | 0.92 s | 1 s |
| edit app, rebuild | `build-time.sh` | 0.10 s | 0.10 s |
| crates compiled for apps/notes | `build-time.sh` | 3 | 5 |
| static binary, UI included (Notes) | default static musl release | 980,616 B | 1,020,000 B |
| clean production build (Notes) | static musl profile trial | 5.57 s | 6 s |
| production edit to reply (Notes) | static musl profile trial | 0.29 s | 0.35 s |
| whole test suite, warm | `cargo t --workspace` | n/a | 2 s |

Production measurements use bundled musl/lld and the stock standard library; see the fast-build v0.5 entry in [research/milestones.md](research/milestones.md). The dev build budgets are separate.

The live-client budget of 1 KB has not been met yet by any version. See the December 27 correction in [research/milestones.md](research/milestones.md).

Throughput must stay at or above: 180k health checks, 75k single reads and 43k lists per second in `speed.sh`.

## Rules

- Run tests with `cargo t` (kills any case over 2 s), never raw `cargo test`. No real sleeps or external network in tests.
- `bench/torture.py` must pass completely before a change to `mote` or `mote-pg` is done. Add a case for every bug found.
- `unsafe` lives only in `crates/`, each block with a SAFETY reason. Apps use none.
- Everything runs on one thread. Never block it: CPU-heavy work goes through `rt::blocking`.
- Never hold a `RefCell` borrow across an `.await` or a call into user code.
- Anything a proxy and our parser could read differently is refused.
- Support Linux on x86-64 and aarch64.
- PostgreSQL for tests: `postgres://postgres:lab@127.0.0.1:55432` (podman container `leanlab-pg`). Use your own database and set `MOTE_DB` and `MOTE_PORT` for the bench scripts.

## Research log

This project feeds a planned paper: agents building apps with a skill and this engine, compared with agents using ordinary Rust. Data that is not saved at the time is lost, so logging is part of the work, not an extra.

- **Commit often.** One commit per finished step, with a plain message saying what changed and why. Commit before trying something risky, and commit an experiment that failed before reverting it. Never squash, amend, rebase or force-push shared history: the order of events is data. Push after each merge to `dev`; helpers in a worktree commit and leave pushing to the coordinator.
- **Keep raw measurements.** Save the full output of every benchmark run whose number is quoted anywhere as `research/bench/<UTC date-time>-<commit>-<script>.txt`, bad runs included, with the machine's load (`uptime`) in it. Quote numbers only from saved runs.
- **Milestones.** After a merge that moves a budget, add a row to `research/milestones.md`. Leave a cell empty rather than guess. Say how a number was measured if it differs from the column.
- **Faults.** Add every real bug to the list in `research/milestones.md`: which commit had it, how it was found, where it was fixed. Regressions and dead ends count too.
- **Tokens, time and cost.** The coordinating chat runs `research/record.js` after each milestone and when it finishes. A new coordinating chat first adds its session ID to `coordinators` in `research/chats.json`. Start helpers from that chat with a name beginning `mote`, `eval skill`, `eval plain` or `eval grade`, because the phase is read from the name.
- **Evals.** Keep every run in `research/evals/`, failed ones included, with the prompt, model, engine commit and skill commit. Do not change a task or the grader after seeing results without a new iteration folder. A grader fix applies to all runs, so grade them all again.
- **Private data stays out.** Store counts, times and measurements, never chat text, keys, names, email addresses or server addresses. Benchmark logs too: replace the home path with `~` and the account name with `user` before committing.
