# Working on mote

mote exists to make web apps tiny, fast to build and fast to test. Every change is judged against the budgets below. Smaller code is a feature: delete before adding, and add no dependency that an app would have to compile for something it doesn't use.

## Budgets

Measured with the scripts in `bench/` on the development machine. A change may not make any of them worse without a reason written in the commit.

| What | Script | Today | Target |
| --- | --- | --- | --- |
| idle memory per app, 40 apps | `density.sh` | 142 KB | 100 KB |
| private memory per waiting HTTP connection | `speed.sh` (500 held) | 2.8 KB | 0.5 KB |
| private memory per live-update client | `torture.py` (1,000) | 3.4 KB | 1 KB |
| allocations per read request | `load ... count` | 0 | 0 |
| clean dev build of apps/notes | `build-time.sh` | 3.6 s | 1 s |
| edit app, rebuild | `build-time.sh` | 0.19 s | 0.10 s |
| crates compiled for apps/notes | `build-time.sh` | 32 | 5 |
| static binary, React included | `build-static.sh` | 0.87 MB | 0.4 MB |
| whole test suite, warm | `cargo t --workspace` | n/a | 2 s |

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
