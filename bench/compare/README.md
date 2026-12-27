# Mote and Tokio comparison

Use the 24-CPU development host with PostgreSQL 18. Create the dedicated database
the harness uses, `lane_scoreboard_ready_bench`, on the local `leanlab-pg` container. Override it with
`MOTE_DB` if needed. The scoreboard reseeds its notes table. The suite creates and drops separate databases.

```sh
python3 bench/scoreboard.py --trial --loops 4
python3 bench/scoreboard.py --loops 4 --mote-loops-ready
```

The first command runs one round of one-second loads and leaves multi-loop mote cells empty.
The second is for use after the runtime and shared PostgreSQL pool have landed and the matching
entry points are wired in the comparison app. `--loops` selects the worker count on both sides.
All runs pass a total pool limit of 16 to each app. The larger mote run must use the shared pool.

Each runtime workload pairs a mote sample with each Tokio allocator, alternating the stacks and
reversing allocator order each round. The Tokio-only multi-worker rows run while mote is unavailable.
Build rows alternate stacks within each metric. The full run defaults to five rounds with
three measured seconds per load sample. Disturbed samples stay in the raw output and in the table,
which shows how many are marked. Save the whole output.

Every measured batch queues through `machine measure` with a lease of at most 55 seconds. Runtime
measurement allows time for shutdown and PostgreSQL affinity restoration inside the lease.
Cold dev builds, edit rebuilds and warm suite invocations are timed separately. Suite preparation
and the release builds used for binary size are untimed and use `machine build`.

After taking the exclusive lock for each speed or timing sample, the harness checks whole-machine
CPU activity over one second using the same accounting as the study checker. Above two busy cores,
it logs the reading, releases the lock and waits two seconds before retrying. All preflight waits,
including time queued for the lock, share a one-hour budget per invocation. When the budget runs
out, affected cells stay empty with a reason. The harness checks again after the sample processes
have exited and marks the recorded sample disturbed if that reading exceeds two cores. Both
readings are in the raw sample. `--other-cpus` sets the separate disturbance threshold for CPU
activity estimated during a sample.

When the host is busy, `--trial --busy-trial` checks that the harness fills its rows while sharing
the build lock. It skips the quiet-host guard, marks every new sample disturbed, and leaves
PostgreSQL's affinity unchanged.
These values are suitable for checking the harness only. An interrupted runtime trial can continue
with `--resume LOG`, which reuses its completed samples and labels them in the new output.
`--trial-binaries DIR` can reuse the three prepared release executables from the interrupted run.

Run the same cases against the two independent Cargo workspaces using the repository test runner.

```sh
~/.cache/mote-work/machine build cargo t --manifest-path=bench/compare/mote-app/Cargo.toml --test same
~/.cache/mote-work/machine build cargo t --manifest-path=bench/compare/tokio-app/Cargo.toml --test same
COMPARE_TEST_THREADS=4 ~/.cache/mote-work/machine build cargo t --manifest-path=bench/compare/tokio-app/Cargo.toml --test same
```

The tests use std TCP and the local container's psql. Use `COMPARE_TEST_THREADS=4` on mote as well after enabling its multi-loop entry point. The shutdown case acquires a table lock and checks PostgreSQL for a blocked request before sending SIGTERM. It requires the request to finish and the open event streams to end.

## Matched choices

- Both apps use the same schema and prepared SQL, notes format, assets, response cache policy, and deterministic CPU-bound function. The optimized loop took a median of 5.31 ms across eleven calls pinned to CPU 0 in a separate calibration on this host. The page retains the asset path embedded in notes, and `/assets/app.js` serves the same bytes. PostgreSQL uses plain loopback TCP. Every database run starts with 256 notes of the same shape. Successful writes produce one process-local event per subscriber. A shared counter per subscriber preserves each event while keeping its backlog in constant space and works across workers or loops in one process.
- Both release profiles use optimization level 3, fat LTO, one codegen unit, and symbol stripping. Both dev profiles disable debug information. Both binaries run through the same linker wrapper when Cargo starts in the repository. Neither comparison app is a member of the main workspace.
- Tokio uses Axum 0.8.9 with HTTP/1 and no default feature set, Tokio 1.55 with the features used by Axum, SQLx and the handlers, and SQLx 0.9.1 with the PostgreSQL, Tokio and time features. One worker uses the current-thread runtime. Accepted sockets set TCP_NODELAY. SQLx uses persistent prepared queries with lazy pool growth, a 10-second acquisition and idle policy, no connection lifetime rotation, and no ping on each checkout. Both blocking pools have a limit of 16 threads.
- Serde borrows unescaped request strings and SQLx response fields. Tokio serializes directly into its response buffer, with timestamp formatting into a stack buffer. Mote streams PostgreSQL rows into its reusable response buffer. Tokio currently materializes the rows of a list in a vector before serialization.
- Tokio builds one JSON request log in a reusable thread-local buffer and makes one synchronous stderr write without a logging framework. Mote batches logs at the end of a loop turn and can drop lines when the reader stalls. Both generate logs during measurements and write into `/dev/null`. The allocator variant uses the locally cached mimalloc Rust wrapper 0.1.52. The default Tokio build uses glibc. Allocator is the only intended difference between those two builds.

## Differences to keep in view

- The apps cover the specified routes. They omit the notes app's optional sign-in, MCP and AI routes. Events notify subscribers within one process and keep no replay history.
- The engines enforce timeouts at different stages. Mote limits HTTP header/body read time and applies a connection budget and idle policy. Tokio limits route execution and body collection to ten seconds and uses Hyper's connection defaults. Hyper can accept requests that mote rejects at the HTTP parser, including chunked request bodies. Mote's parser-level 413 arrives before its per-request logger. Tokio logs its 413. Other parser-level refusals can bypass either app logger. Hyper adds a Date header. The engines may differ in JSON escaping and error handling outside the covered inputs.
- SQLx uses a process-wide pool. Enable mote's group pool when wiring several loops, pass it the same total limit of 16, and verify the peak under load. PostgreSQL idle reaping and prepared-statement cache bookkeeping differ. The database is shared by other development work even when its affinity is pinned.
- The application uses one physical P-core with its SMT sibling, or the configured number of physical P-cores with their siblings. Tokio's accepting task and blocking workers can execute on other allowed logical CPUs. Its four workers can balance connections differently from mote's independent loops. Mote's costs here reflect the benchmark features and release profile.
- Throughput uses a closed-loop generator with 128 connections and 200 ms of warmup. CPU per request estimates the average using the app scope CPU time, including warmup and connection setup. Fixed-rate and mixed runs use the same offered rate within a comparison and retain measured throughput alongside latency. A client with a request still outstanding can delay subsequent sends. The generator busy-polls in fixed-rate mode. The mixed test gives the slow stream a dedicated generator P-core and uses 100 slow requests per second by default. This also reduces the cores available to the fast generator.
- Private memory and PSS come from the process's `smaps_rollup`. The scope measurement includes anonymous memory and unreclaimable kernel memory as reported by cgroup v2. Idle-after-load waits 12 seconds after a list load. Waiting connections have already completed one keep-alive request. Live connections have all read the SSE ready comment. Scope accounting excludes PostgreSQL and the load generator.
- Idle wake-ups use the per-thread scheduler timeslice count over ten seconds with no clients. A timeslice can also follow preemption. This is a scheduler-based proxy for wake-ups. CPU disturbance detection uses busy CPU totals minus the measured participants and identifies the busiest surviving processes outside them. Short-lived processes can escape that attribution and local interference can matter even below the configured whole-machine threshold.
- Builds use separate source and target directories with a warm Cargo download cache. The rebuild changes the list limit in the shared source. Test time is the warmed test invocation, including the runner and database setup and cleanup. Package count includes the application and its normal and build dependencies. Binary size is the stripped release executable on disk.
