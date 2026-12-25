# Milestones

Budgets as measured by the scripts in `bench/`. Empty means not measured at that point. Baseline is the stack of the older `build-rust-stack` skill (Tokio, axum, sqlx) running the same notes app.

| Date (UTC) | Commit | Step | Idle/app | Waiting conn. | Live client | Clean dev build | Edit | Crates | Static binary | Health / read / list rps |
| --- | --- | --- | --: | --: | --: | --: | --: | --: | --: | --- |
| 2026-12-24 | – | Baseline: Tokio, axum, sqlx | 3,226 KB | | | 49 s | 0.95 s | 205 | 5.9 MB | |
| 2026-12-24 | – | Slim baseline: Tokio, hyper | 249 KB | | | 13 s | 0.41 s | 71 | 1.5 MB | |
| 2026-12-24 | b560461 | Own engine, prototype | 143 KB | 2.8 KB | 3.4 KB | 3.6 s | 0.19 s | 32 | 869 KB | 158k / 78k / 42k |
| 2026-12-24 | ca2141d | Own PostgreSQL client | 148 KB | 2.9 KB | | 1.6 s | 0.15 s | 5 | 738 KB | 210k / 103k / 55k |
| 2026-12-24 | d592fd2 | Core, first round (without the PostgreSQL work) | 142 KB | 0.46 KB | 0.33 KB | 2.0 s | 0.10 s (lld) | 33 | 828 KB | 192k / 94k / 48k |
| 2026-12-24 | 62d630b | mote command and app template (new app, not notes) | 72 KB private | | | | 0.19 s | | 701 KB | |
| 2026-12-25 | d2ab947 | Core, second round: own HTTP parser and system calls (small std build) | 145 KB | | | 0.92 s | 0.10 s | 3 | 448 KB, of which 57 KB UI | 203k / 101k / 56k |
| 2026-12-25 | fe20882 | MCP server and sign-in (measured before the second core round) | 146 KB | 0.45 KB | 0.31–0.46 KB | 2.1–2.3 s | 0.20–0.26 s | 6 | 730 KB | 199k / 100k / 49k |
| 2026-12-25 | 784ca62 | Starter with TanStack Router, mote dev, docs (new app, not notes) | 72–76 KB private | | | | 0.16–0.17 s | | 877 KB, of which 210 KB UI | |
| 2026-12-25 | 35556ea | Idle memory round (MOTE_STATIC_LAYOUT=ro) | 137 KB | | | | | | | 205k / 103k / 59k |

A static program that only sleeps costs 75 KB in the same measurement (66.9 KB of it kernel memory), so an app can never get below that.

## Faults found on the way

- Prototype: a client that left did not stop the relay to the AI provider. Found by the core helper, fixed in d592fd2.
- Prototype: an abandoned transaction could return to the pool. Fixed in ca2141d.
- ca2141d: a changed table left cached statements failing, and live updates sent during a reconnect were lost. Found in review, fixed in 383e87b.
- d592fd2: two engines in one process could wake each other's tasks, so `cargo test` could hang. Found while merging.
- 62d630b: the UI answered 406 to clients that do not offer brotli. Found in review.
- 608b816 and before: replies refusing an upload could be lost to a connection reset. Found in review, fixed in d2ab947.
- 608b816 and before: a sender trickling bytes could renew the receive timeout for ever. Found by the core helper, fixed in d2ab947.
- 608b816 and before: the HTTP client accepted ambiguous framing from an upstream. Found by the core helper, fixed in d2ab947.
- bench/density.sh could report success with no app alive. Found by the core helper, fixed in d2ab947; the earlier density figures were checked by their request count (80 of 80).
- Dead end: a static position-independent build saved 3.4 KB of page tables per app and cost more than that in other memory.
- 62d630b: an app with an idle database connection aborted on SIGTERM. Found by the command helper, fix on its branch.
- Process note: the first helper given the hostile-input review (Codex Sol) was stopped by its provider's safety filter before it produced a result. The same task went to a Claude Opus helper.
- Core disconnect change: a cancelled MCP tool no longer reached its clean-up path. Found by the official SDK client, fixed in 6e1006a.
- bench/torture.py assumed a database that already had note n5. Found by the MCP helper.
- Lost data: a few benchmark runs were cut off by tool time limits or by a benchmark lock that child processes kept (fixed by `flock -o`).
- 62d630b: mote build in podman lost the binary when the target directory was outside the app. Found by running it, fixed in e8bc277.
- 62d630b: live updates in the browser stayed dead after a 502 on reconnect. Found by restarting behind a proxy, fixed in e8bc277.
- 62d630b: abort on SIGTERM with an idle pooled connection, fixed in 27b1eca. Found by a browser test and separately by the MCP helper.
- e8bc277: the first-page size left out the route chunks. Found by checking the measurement, fixed in ab4d62e.
- 56c18a3: mote dev built against stale queries after a failed mote sql, and left the app running when killed. Found by rereading and by a hung script, fixed in e48dd63.
- Measurement trap: pages of a freshly linked binary count as private dirty memory until written back. Run sync before reading memory after a build.
- Measurement trap: a benchmark database keeps the migration history of earlier builds. Use a fresh one.
- d592fd2: threads finishing blocking work could wake the wrong engine when several ran in one process; fixed with a wake channel per engine. Before: a hang within a few runs. After: 200 of 200 and 20 of 20 full plain cargo test runs passed.
- b26c593: a browser that left before an AI provider began to answer did not stop the paid call. Found while writing the pattern docs; fix in the hostile-input branch.

## Idle memory attempts (35556ea)

Saving per app over 40 apps, each measured alone: merging writable segments 4.8 KB; read-only TLS template and tables 4.15 KB (kept); trimming the stack once after startup 0.75 KB; migration and serving as separate tasks -3.9 KB; trimming the stack before serving -4.35 KB; allocator in BSS -8.85 KB. What remains is 43 KB of the app's own memory, 44 KB page tables, 33 KB kernel objects and 16 KB kernel stack. The 100 KB target is given up: only about 43 KB is under the app's control.
