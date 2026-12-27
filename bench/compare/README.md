# Mote and Tokio comparison

Use the 24-CPU development host with PostgreSQL 18 and a dedicated database named `lane_scoreboard` on the existing `leanlab-pg` container. The scoreboard reseeds its notes table between database workloads. The integration tests create and drop separate databases.

```sh
python3 bench/scoreboard.py --trial --mote-single-only
python3 bench/scoreboard.py
```

The first command exercises the harness on the single-loop mote base. Run the second after enabling `mote::rt::loops` at the marked call in the mote app. The trial runs one round with one-second loads and retains disturbed samples without repeating them. The real run defaults to five rounds with three measured seconds per load sample and retries disturbed samples at most twice. Set the disturbance threshold with `--other-cpus`. Save the whole output, including disturbed runs and the configuration row. Each sample queues through the machine gate. Runtime samples hold the exclusive machine lock through process shutdown and PostgreSQL affinity restoration. The trial groups short measurements under a single lock acquisition when they fit within its time budget. Cargo builds and suite timing use the shared build lock at nice 19 with six Cargo jobs. Cold release builds can exceed the runtime lock budget.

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
- SQLx uses a process-wide pool. Verify the total effective PostgreSQL connection limit when enabling several mote loops, especially whether the engine divides `APP_DB_MAX` or treats it as a per-loop cap. PostgreSQL idle reaping and prepared-statement cache bookkeeping differ. The database is shared by other development work even when its affinity is pinned.
- The application uses one physical P-core with its SMT sibling, or four physical P-cores with their siblings. Tokio's accepting task and blocking workers can execute on other allowed logical CPUs. Its four workers can balance connections differently from mote's independent loops. Mote's costs here reflect the benchmark features and release profile.
- Throughput uses a closed-loop generator with 128 connections and 200 ms of warmup. CPU per request estimates the average using the app scope CPU time, including warmup and connection setup. Fixed-rate and mixed runs use the same offered rate within a comparison and retain measured throughput alongside latency. A client with a request still outstanding can delay subsequent sends. The generator busy-polls in fixed-rate mode. The mixed test gives the slow stream a dedicated generator P-core and uses 100 slow requests per second by default. This also reduces the cores available to the fast generator.
- Private memory and PSS come from the process's `smaps_rollup`. The scope measurement includes anonymous memory and unreclaimable kernel memory as reported by cgroup v2. Idle-after-load waits 12 seconds after a list load. Waiting connections have already completed one keep-alive request. Live connections have all read the SSE ready comment. Scope accounting excludes PostgreSQL and the load generator.
- Idle wake-ups use the per-thread scheduler timeslice count over ten seconds with no clients. A timeslice can also follow preemption. This is a scheduler-based proxy for wake-ups. CPU disturbance detection uses busy CPU totals minus the measured participants and identifies the busiest surviving processes outside them. Short-lived processes can escape that attribution and local interference can matter even below the configured whole-machine threshold.
- Builds use separate source and target directories with a warm Cargo download cache. The rebuild changes the list limit in the shared source. Test time is the warmed test invocation, including the runner and database setup and cleanup. Package count includes the application and its normal and build dependencies. Binary size is the stripped release executable on disk.
