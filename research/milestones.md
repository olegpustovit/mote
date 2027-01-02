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
| 2026-12-25 | 0cafebf | Hostile-input review (read-only layout, small std build; dev 668afcb beside it: 137 KB, 0.43 KB, 514 KB, 203k / 96k / 57k) | 137 KB | 0.44 KB | 0.53 KB | 1.04 s | 0.10 s | 4 | 522 KB | 201k / 100k / 55k |
| 2026-12-25 | fe622de | Uploads, file replies, relays; notes uses none of it (memory and speed at e45ae35, against 1c5ee9c in the same run) | 139 KB (137) | 0.44 KB (0.44) | 0.58 KB (0.46) | 1.04 s (1.02), machine busy | 0.10 s | 4 | +4 KB | 200k / 95k / 61k (201k / 96k / 63k) |
| 2026-12-25 | 09b3df4 | Apps with nobody connected hold no PostgreSQL connection (default static build) | see note | | 0.50 KB | 1.00 s | 0.10 s | 4 | 755 KB | 191k / 96k / 57k |
| 2026-12-25 | 80a7d9f | Second review round, with uploads merged (read-only layout, small std build; dev 7d7164d beside it in brackets) | 151–153 KB (146–154) | | 0.42 KB (0.28–0.30) | 1.04 s (0.98), machine busy | 0.10 s (0.09) | 4 | 539 KB (522) | 198k / 98k / 57k (201k / 99k / 57k) |
| 2026-12-25 | 0b71b6d (v0.2.0) | Streaming uploads, file replies, second review round, signature pages (default static build) | 166 KB | | | 1.04 s | 0.10 s | 4 | 768 KB | 205k / 100k / 55k |
| 2026-12-25 | de00380 | MCP Skills beta manifest review (read-only layout, small std) | | | | | | | 538,688 bytes | 166,524 / 68,784 / 38,201 |
| 2026-12-26 | ea766f6 | Spare request slots and used stack go back after a quiet second (read-only layout, small std build; dev b635765 beside it in brackets; idle after 20 s instead of 10, medians of 4 turns; speed medians of 8 short turns, both at a load above 40) | 135 KB (138) | | 0.66 KB | 1.21–1.37 s (1.18–1.61), machine busy | 0.10–0.11 s (0.10–0.14) | 4 | 538,688 bytes (same) | 229k / 102k / 51k (229k / 106k / 52k) |
| 2026-12-26 | f92c953 | The same after a second round: only slots above 4 KB go when quiet, cleaning up after timers (dev 13a1c4b beside it in brackets, idle after 20 s; builds at a load of 65 to 80, so only the difference counts; instructions per request instead of speed) | 135–136 KB (138–139) | 0.40 KB (0.37–0.45) | | 2.29–2.38 s (2.22–2.26), machine very busy | 0.31–0.43 s (0.30–0.42) | 4 | 538,688 bytes (same) | 8,082 / 15,122 / 50,180 instructions (7,979 / 15,119 / 50,195) |
| 2026-12-30 | 5b85811 | Fast production profile (static musl, stock std; [paired profile trial](bench/20261230T160728Z-28d54bb-fast-build-v05.md)) | | | | | 0.292 s production edit to reply | | 980,616 B | |
| 2027-01-01 | 3843b59 (v0.7.0) | Aquifer, Foundry, Mail and Moneybag fixes in one release (default static musl, medians of four speed runs, live-sample.py; [qualification](bench/release-0.7.0.md)) | | | 0.868 KB | 1.50–1.62 s | 0.10 s | 4 | 1,005,512 B | 247k / 110k / 60k |
| 2027-01-01 | f7a1d2e (v0.7.1) | Child process fixes for Aquifer. Before the version bump the default static Notes binary was byte for byte the one of 0.7.0, so speed and memory were not measured again; [torture](bench/20270101T200301Z-f7a1d2e-release-torture.txt) 113 passed | | | | | | | 1,005,512 B | |
| 2027-01-01 | 44bb32e (v0.7.2) | Mail's TLS memory change and Aquifer's MCP and request additions (default static musl, medians of four speed runs, live-sample.py; [qualification](bench/release-0.7.2.md)) | | | 0.864 KB | 1.46–1.48 s | 0.10 s | 4 | 1,005,672 B | 247k / 110k / 60k |
| 2027-01-02 | 4468a07 (v0.7.3) | New crate mote-sqlite. Before the version bump the default static Notes binary was byte for byte the one of 0.7.2, so speed and memory were not measured again; [496 cases](bench/20270101T220723Z-4468a07-release-checks.txt), [torture](bench/20270101T220800Z-4468a07-release-torture.txt) 113 passed | | | | | | | 1,005,640 B | |


**Reported after v0.4.0.** An app found that an empty reply media type produced a blank `content-type:` line. It was present in `b073a69` and dates to `b560461`. Fixed in `e19bdda` with wire checks for normal, streamed, 204, 304, and file replies. An app also needed to bind to the port chosen by `mote check` through its own variable. Launch settings now expand the port or full address in `cd5e25c`.

**2026-12-27.** The 0.33 KB figure in the December 24 row used a baseline that was still settling after earlier traffic.
[The fresh-process sample](../bench/live-sample.py) measures static musl notes after 11 seconds idle, then reads
Private_Dirty again with 1,000 live clients. The difference divided by 1,000 gives
[1.156 KB for v0.2.0](bench/20261227T130146Z-0b71b6d-live-sample-musl.txt),
[1.148 KB for v0.3.1](bench/20261227T130445Z-271503d-live-sample-musl.txt),
[1.156 KB for v0.3.2](bench/20261227T130623Z-afcd541-live-sample-musl.txt) and
[1.128 KB with the driver-free Topic](bench/20261227T130843Z-2cb7931-live-sample-musl.txt).
[A paired rerun](bench/20261227T132339Z-c8de2ed-live-sample-musl.txt) measured 1.156 KB at 89e9e9d
and 1.132 KB after adding Topic.
The budget stays at 1 KB. No version has met it yet.

Idle per app of v0.2.0 is the density run with the default layout, 10 s after traffic, which is also when connections close; v0.1.0 gave 152 KB in the same run.

The 09b3df4 density run lost 4 of 40 apps because another test held four of their ports (10001 to 10004), so it gives no figure per app; density.sh now refuses taken ports. Its torture run missed the recovered-memory limit (164 KB, limit 152 KB) because the check looked 2.5 s after the clients left while buffers go back when the app is idle; it now waits up to 15 s. Twelve waves of 1,000 clients end at 68 KB each, with 72 KB at the start. Writes were 3.1k to 3.5k per second in this run, so the 2.0k seen in the layout comparison was disk noise.

A static program that only sleeps costs 75 KB in the same measurement (66.9 KB of it kernel memory), so an app can never get below that.

The earlier MCP catalog standalone run measured 41,063 lists/s against the 43,000 floor at a 1-minute load of 9.13. The standalone review rerun reached 38,201 lists/s at a 1-minute load of 18.51 and missed the health and single-read floors as well. The cause of the earlier miss remains unverified. In the interleaved review run, the median for Notes lists went from 39,802 to 38,504 req/s. The median for `tools/call` went from 15,699 to 17,558 req/s. The interleaved comparison used the original `abf3f7c` baseline and corrected `de00380` build with the same database. Raw output is in `research/bench/*-de00380-skills-review-*.txt`.

## Faults found on the way

- mote-sqlite at e70d25c, never released: an operation that left a transaction open kept the connection in it, so later writes were answered and could be lost, and a reader would have seen the past for ever. The reason of a failed setup was dropped. Found in review, fixed before the first release with a test for each.
- Still open, reported by Aquifer: a panic in the main future of rt::run is logged and the loop goes on, so the process stays up without its work. A second rt::run on a thread fails with a message that does not say why.
- With unknown_tool set (e8d140d, never released), a call to a tool that the policy hides still got the plain protocol error, while a name that no tool has got the app's answer, so a caller could tell hidden tools apart. Found in review, fixed in 44bb32e with a test that compares both answers.
- process::spawn still waited on the loop when pidfd_open failed for a child that may not be killed (left over in e29f9e3). Found in review, fixed in 902e0bb with a test of the collecting task.
- Every waiting TLS connection kept its read buffers. ac04014 freed them for all sockets and fragmented the Notes heap; 219a3c9 does it only for connections that mostly wait ([first try](bench/20270101T203551Z-ac04014-idle-ab.txt), [final](bench/20270101T203551Z-219a3c9-idle-ab.txt)).
- Children started with std's own Command, for example inside rt::blocking, inherited the loop's blocked SIGTERM and SIGINT, so a polite stop never reached them. process::unblock clears the mask before exec. Dropping a mote::process::Child that may not be signalled, such as one behind sudo, waited for it on the loop and stopped every request until it exited; a task collects it now. Found on the Aquifer lane while porting its backup processes, fixed in e29f9e3 with a test for each. [Torture passed 113 of 113](bench/20270101T192400Z-e29f9e3-torture-process.txt), and the default static Notes binary stays at 1,005,512 bytes.
- Up to de59b91: the test of generated UI handlers compiled against the first `libmote` it found in the target directory. In a checkout with a library left by an older compiler it failed with E0463. Found by the 0.7.0 checks in the long-lived `dev` checkout. It now takes the newest library. The same round's first torture run stopped before any check, because a raised hard open-file limit kept `podman exec` from starting; raise only the soft limit.
- 55d7d2f and earlier: `rt::timeout`, `task::first`, `task::both` and `Cancel::run` were async functions, which keep a future they are given twice: as the argument and where it is pinned. Each level of nesting doubled it. Suspected when three Aquifer backup tests failed after moving to `mote::task`, one of them with a stack overflow. Fixed in 0378288 with hand-written futures and a size test. The fix first failed the 200-upload case in two full torture runs, with a slowest health check of 108 and 103 ms against a limit of 100, on a host with a busy disk. Four more full runs of each engine, alternating, all passed, with at most 47 ms for the fix and 76 ms for 55d7d2f, and 11 alternating pairs of that case alone passed too. The cause of the two failures is not known. All runs are in research/bench under both commits.
- Before the Artifacts lane (confirmed at 3d5ffda), generated UI handlers served gzip even when a client refused it. Found in the Skills dashboard port. Fixed in ffd74b8 with generated-handler HTTP tests for encoding refusal and identity fallback. Only regenerated UIs change.
- On the Artifacts lane, 6ce5c0b increased the default Notes binary while sharing Topic internals with the new ring. The paired static builds caught it. 64f0ab0 preserves Topic's original hot path and reuses Topic only as a wake signal in the opt-in ring. See [the lane measurements](bench/artifacts-lane-results.md).
- On the Artifacts lane, the first head-only MCP split (2952353 through 3db85a9) grew a Notes binary that did not opt in. Fixed in 4488622 by putting streamed collection behind the MCP feature in the existing request state machine and keeping the old reply construction. The wire test verifies 401 with the resource challenge and no 100 Continue for an invalid token. The first large authorization result also failed strict Clippy and no longer exists.


- b073a69 and earlier: closing the listener at shutdown reset connections with a completed handshake still in its accept queue. A private-network probe and deterministic HTTP and upload tests reproduced the loss. Shutdown now accepts a bounded batch before closing and gives newly started connections a short window for first bytes.

- 9625536: a multicore server could accept TCP handshakes into its backlog until the drain deadline. Final review reproduced this with a held request. After growth the group owns one listener and closes it from the loop that observes shutdown, even if another loop is still running a handler.
- 9625536: shutdown discarded sockets already in an HTTP inbox or accepted just as the group stopped. Final review reproduced request loss. Both paths now keep their existing connection reservation and pass queued input through the ordinary request drain.

- The multicore candidate required Sync handlers even when apps used one loop. An app with RefCell state caught the compile error. Both serve_on APIs keep their original handler bound and serve on one loop. The new serve_loops APIs share a Sync handler across loops. A solo listener can still share a database pool with job workers.

- 068fd85: the static Notes build touched an extra stack page more often at idle. The loop kept its epoll buffer below the main frame, 3,880 bytes deep versus 2,936 on dev. Moving the buffer to the caller and keeping setup and cleanup out of the wait frame reduced it to 2,920 bytes, with the same mean dirty pages as dev over 40 paired starts.

- f8a450f and earlier multicore builds: a task queued by a growth hook could wait for the timeout chosen before the hook ran. Found in independent review and reproduced with a real worker started before epoll. The engine now checks the ready list again before sleeping.
- d4a5fb3 and 3808f46: shutdown could reset a kept connection with a request still queued after the last epoll wait. Found under QEMU. The runtime now clears the cached read state on entry to drain. The same-turn tests reproduce the reset on one loop and in a group.
- b404523 (mote-auth): consent sent Referrer-Policy no-referrer, which made real browser forms submit a null Origin and fail with 403. Found in Chromium and reproduced in Firefox. Fixed in b69b3a6 by sending same-origin on the consent document. Both browsers sent no Referer to the loopback callback after an approval or denial. Chromium observed the external protocol dispatch and an isolated Firefox handler confirmed the native callback.
- 060b60f (mote-mcp): skill entries used flat digest and size fields and omitted the required `resources` manifest. Review against the published Skills beta schema caught it. Fixed in de00380 with an independent wire fixture and validation over HTTP.
- 4092345 (mote-mcp): the `Mcp-Name` decoder accepted excess Base64 padding. The Skills transport audit caught it on `resources/read`. Fixed in de00380.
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
- Notes size study: using a shared Cargo target with old Git archive mtimes reused Notes binaries across revisions. Fixed in 30a50c9 by cleaning workspace packages and requiring a fresh linker map. The invalid comparison and the rebuilt history are saved.
- The Notes idle tracer checked the network namespace's TCP table without verifying the app owned the listener. The density details also assumed the second cgroup member was the app. Fixed in ce410d5. An early density formatter then read the previous mapping's anonymous count, fixed in 4f3d09c. The cgroup totals did not use that formatter.
- d592fd2: threads finishing blocking work could wake the wrong engine when several ran in one process; fixed with a wake channel per engine. Before: a hang within a few runs. After: 200 of 200 and 20 of 20 full plain cargo test runs passed.
- b26c593: a browser that left before an AI provider began to answer did not stop the paid call. Found while writing the pattern docs; fix in the hostile-input branch.

## Idle memory attempts (35556ea)

Saving per app over 40 apps, each measured alone: merging writable segments 4.8 KB; read-only TLS template and tables 4.15 KB (kept); trimming the stack once after startup 0.75 KB; migration and serving as separate tasks -3.9 KB; trimming the stack before serving -4.35 KB; allocator in BSS -8.85 KB. What remains is 43 KB of the app's own memory, 44 KB page tables, 33 KB kernel objects and 16 KB kernel stack. The 100 KB target is given up: only about 43 KB is under the app's control.

## Compressing embedded migrations (36e11db): dropped

A new app with a second migration of 17,139 bytes (deflate 2,864, brotli 2,353), built as `mote build` does, x86_64, the files as they are, deflated with miniz_oxide, and packed with a 20-line LZ of our own (`bench/migrations-pack.py`, removed again; output in `research/bench/20261226T162136Z-36e11db-migrations-pack.txt`):

| | static binary | idle Private_Dirty, 5 runs | exec to ready, median of 150 |
| --- | --- | --- | --- |
| as they are | 754,032 B | 40-44 KB | 6.35 ms |
| deflate | 758,128 B (+4,096) | 52-60 KB | 6.54 ms, 119 us of it unpacking |
| own LZ | 745,840 B (-8,192) | 40-44 KB | 6.59 ms, 72 us of it unpacking |

Deflate's code is larger than what it saves. The small LZ saves 1% of the binary for a build step, a decompressor to maintain and another signature of `migrate`. Not worth it; the files stay as they are. Stripping comments was not tried: the checksum is of the file.

### From two hundred runs of the suite on a busy machine (lane/rollback)

- Tests, a new app's among them, took a free port, gave it back and bound it later. Another test could take it in between: "Address already in use", or one test talking to another's server (404). Four of 200 runs failed, two of them like this, and `bench/migrations-pack.py` ran into it on its first try. Each test process now has a loopback address of its own (`mote::test::address()`); a fake that must be on 127.0.0.1 serves from the listener it bound.
- The other two were `the_sql_example_is_current` past 2 s: it drops a database, which waits for a checkpoint of all that the server has written since the last one. Running it alone, after the others, was not enough (it failed almost every run under one busy loop per processor), so it is in the slow tier now. The catalog tests added in 71e7e07 made every checkpoint much slower, about 1,400 files to sync (1.8 to 2.1 s) against 580 (0.6 s) once each case rolls back and keeps its database.

- `mote sql --check` (71e7e07) made its second scratch database under the name of the first. Where dropping the first took longer than the 4 s a statement may, it failed with `database "…_sql_<pid>" already exists`. Found by running the slow tier with all of the workspace beside it, three cases in two of five runs. The second has a number of its own now, that no process has.

- The app template and `notes` logged "ready" and only then bound their port. With the port taken the log said ready, then "Address in use". Seen while measuring packed migrations. Both bind first now and serve with `http::serve_on`.

### From the hostile-input review (lane/fuzz)

All of these were in 89cf62f and before, unless a line says otherwise. Found by reading the code or by the new random and connection tests; the failing runs are in research/bench/20261225T001936Z-89cf62f-hostile-tests-failing.txt.

- A 204 kept its body, so a proxy that reuses connections could take it for the start of the next reply. Fixed in 125d299.
- A stream handle kept after its reply (easy to do with mote-mcp's cloneable Progress) wrote into later replies, or into another client's connection once the descriptor number was reused. Two sends at once, or one dropped half way, tore chunks. Streams to HTTP/1.0 were chunked. Fixed in a74ea47.
- Refusals (400, 408, 411, 413, 431) ended their lines with a bare LF. bench/torture.py read them loosely and hid it. Fixed in 36a315b.
- Tasks still running at the end of shutdown were dropped after the runtime, which aborted the process. Fixed in 4417d38.
- A socket closed while a duplicate of its descriptor lived was still reported under its old number, and could mark the next connection as gone. Fixed in 4417d38.
- The safe Io::new took any number as its descriptor. Fixed in 75e2277.
- The HTTP client took a 100 or 103 for the final reply, waited for a body after 204, 304 and HEAD, accepted broken chunk lines, and let an upstream grow its buffer without bound. Fixed in e8cd1f8.
- A sleep of 25 days or more stopped every other timer. A wait that was dropped left its deadline to the next one. A sleep polled by another task woke the wrong one. Fixed in 72c5352.
- Absolute targets, fragments and a second Host were accepted. Fixed in efad5d1.
- The JSON reader handed out invalid numbers, escapes and nested values, which mote-mcp sent on; an infinite or early timestamp overflowed. Fixed in 9b9e8c7.
- With the usual soft limit of 1024 descriptors, a thousand clients took them all and every database request got a 500; at 4,096 connections health checks were closed. Found by bench/limits.py, fixed in 5444907.
- A request over 64 KB through mote-tls failed. Fixed in 6317cda.
- Expect: 100-continue was not answered. Fixed in 9a90f74. Reply headers from the app could change the framing. Fixed in b212449.
- c0f1d66 (mote-mcp, mote-auth): a bearer token with a tilde was refused and a backtick in a URL was not escaped. Fixed in 5c90047.
- After DEALLOCATE ALL sent by the app, cached statements failed. Fixed in 8a169e2.
- b26c593: the relay that went on paying after the browser left (above) is fixed in fed5e9f with Ctx::while_connected.
- A migration over 4 seconds was cancelled, so an app with grown tables could not start. Found by reading, fixed in 17c6692.
- A job worker ended for good when its queue was locked for 4 seconds or the server was full, and in both examples (docs/examples/jobs.rs, webhook.rs) also when the database was lost while a job was settled. Found by reading, fixed in 17c6692.
- Two of the new tests needed a reused descriptor number and failed under plain cargo test, where another thread can take it. Found by the AddressSanitizer run, fixed in 5444907.
- Measurement trap: a proxy comparison run while the machine had a load of 150 showed timeouts that a quiet run did not.

### From uploads, downloads and relays (lane/stream)

In the engine before this work (70a9d5c and earlier):

- One task with a peer that never stops sending kept the engine for itself. A 1 ms timer next to it came up to 130 ms late, now 2.8 ms (research/bench/20261225T011011Z-73516b7-starvation.txt). A task now gives way after 32 socket calls that did not have to wait. Fixed in 6321824.
- A refusal (413, or any reply before the whole body was read) never got through an nginx that stores requests first, its default. The client saw 502, 12 times out of 12 with a 20 MB body over the limit. nginx sends the stored body in one go and looks for a reply only when it cannot write; the engine read 64 KB more and closed under it. Now it stops reading and keeps the connection for up to a second (five for streams), and nginx passes the reply on, 12 of 12. Found by bench/big.py with 5 GB, after 0.5 GB runs without that nginx mode had passed. Fixed in 119a860.
- A burst of large buffers stayed in the process for good with glibc: about 16 MB after 200 uploads (that run was not saved). A quiet second now returns it. Fixed in 0f44fec.
- mote-tls: when a service refused an upload early and closed, the failed write hid its answer. Fixed in 6321824.
- mote-pg had the only SHA-256 and could only hash whole messages. It is now in mote, for both.

In this branch, before it was done:

- The form reader lost the header of the next part after a field was read exactly to its end. Unit tests with every split position passed; curl found it. Fixed in 9c277d4 with a test through HTTP.
- A refused upload lingered for five seconds on one of the last 64 connections. Now half a second. Fixed in 0f44fec.
- The example in the docs overflowed on a long upload. Fixed in d35647a.
- A cut-off reply and a refused upload left no log line. Fixed in 95f9f3a.
- Measured choice: on a disk held to 20 MB/s, writing and syncing 60 MB files on the engine's thread stops every other request for up to 22.9 s (eight at once), and one uncached read for 0.2 s at a time. On mote-files' threads the slowest health check stays in the low milliseconds (research/bench/*-e45ae35-disk.txt).
- Dead end: io_uring for files. A default podman container answers io_uring_setup with ENOSYS, so threads would be needed anyway.
- Cost for an app that uses none of it: 4 KB of binary and about 70 bytes per live client; a clean dev build was 66 ms slower until mote::upload became a feature, now 14 ms.
- bench/torture.py's check that memory recovers after 1,000 live clients failed at random, on the old engine 4 times in 5 as well (research/bench/20261225T015513Z-e45ae35-repeats.txt).
- Open: one sample of 30 MB socket memory during an upload through nginx with HTTP/3, not saved and not seen again in 14 uploads made to provoke it and all later runs. big.py now says which sockets hold it.
- Measurement trap: a killed HTTP/3 client says nothing, so Caddy and nginx hold its request for 30 to 60 s. A test that counts descriptors has to wait that long.

Second round:

- An app whose standard error is a pipe that nobody reads froze for good once the pipe was full, after 559 requests. Found by reading, fixed in ed6c0e8. torture.py now has such a reader.
- Every request was bounded in memory, but not all of them together: 3,900 uploads that stopped after 300 KB took 1.17 GB. Fixed in 0f22505: 42 MB, by bench/limits.py.
- A listener whose server vanished without closing waited for ever. Fixed in c7b91a5, tried in a network that drops every packet: noticed after 92 s, before not within 200 s.
- A service that sent a byte a minute held a call to it for ever; sign-in and the webhook example were open to that. Fixed in f809efa with rt::timeout and Response::limit.
- rt::blocking started any number of threads. Fixed in ed6c0e8: 16, oldest call first. HTTP/1.1 without Host was accepted. Fixed in 5be395b.
- Measurement traps: the first trials of bench/longsoak.py blamed the app for a port that another program had taken, and for ten-second waits while another program wrote gigabytes and every commit on the machine stood still. It now checks its ports and times a sync of its own. A binary started from /tmp (tmpfs) counts its own pages as private memory, 560 KB instead of 48.
- An app's quiet memory held one page more for the empty buffers of the timers and the pool. Fixed in b7b7994. A route that takes a body larger than the shared memory limit answered 503 for ever. Fixed in c296c04.
- bench/longsoak.py reported wrong downloads, 5 of 4,207. The script was wrong, not mote-files: of two uploads of one name the one that ends last has it, and the script believed the one that began last. Ordered that way on purpose, the old rule complains 100 times in 100. Fixed in 80a7d9f; 12 clients replacing 3 files got 5,398 right downloads in bench/files.py. The three 500s were requests whose database connection the soak had just cut, once with a kill of PostgreSQL and twice with pg_terminate_backend, which it now records.
- Quiet memory after load moves between 170 and 440 KB from one round to the next (17 rounds of 45 s, up and down). That is where the heap happens to be in use when it is trimmed. Whether it also creeps, only the 24 hours from 89746dd can say.

Two failures at random after the merge (e838aaa and before), fixed in 71c00cc; old and new, with every count, in research/bench/20261225T020346Z-71c00cc-relay-and-give-up.txt:

- `upload::relay` waited for the client's next bytes and watched nothing else. A service that died or refused meanwhile was noticed only when the client sent more: 408 after the client's window, where 502 or the refusal was due. bench/files.py saw it when its service died late, about one run in three. Now both are watched, and files.py has a service that dies late every time.
- The same over TLS, and worse: an answer was heard only once the service closed, also while the relay was writing. mote-tls now hears it, and does not take session tickets for one. Found by looking for the pattern.
- The other way round: a client that left after its last byte kept the service and an upload slot until the service answered or 60 s passed. Found by looking for the pattern.
- The mote-files test of a write given up half way failed at random because of the test alone: three disk writes could be done before the first look at them, 1 time in 100 to 1 in 9 under load, and then nothing was given up. The test now holds the disk threads itself, and pool/tests.rs covers all three moments. The wait for dropped files, 200 ms at most, is exact now.

OAuth server worktree:

- Consent refused a browser's serialized Origin when the configured issuer used an explicit default port or an equivalent IPv6 spelling. Found reviewing a4d5f4c; fixed and regression-tested in 1456a33.
- The workspace logging test failed with an 8 KiB pipe during an early OAuth run. The same assertion failed in the clean abf3f7c snapshot. The final workspace run passed. Baseline failure and final run are saved in research/bench. No logging code changed.
- The first default density run started before its dedicated database existed. Its 0/80 run is retained alongside the successful rerun and alternating repeats. The alternating baseline runs used a verified byte-for-byte identical copy of the default baseline binary.
- The optional sign-in and TLS static comparison initially failed on both revisions because rust-lld could not read ring's compressed C debug sections. Both built using the same measurement-only CFLAGS (-g0 -gz=none), with no project changes for that experiment. The default build used the repository script unchanged. Load is saved for every run. Two long-soak processes were observed during the repeats and were left running.

OAuth interoperability review:

- The original parser refused single-label native schemes and applied DNS rules to private authorities. Callback forms from MCP client docs and source led to the regression table and the fix in 74dbb3f.
- Registration refused clients with omitted or confidential-client authentication metadata and type lists containing extra values. 82c44f0 normalizes requests to public-client metadata. At the storage limit, registrations could block new clients for up to 24 hours. a757341 adds eviction of old unused registrations and a two-process capacity test.
- The external SDK fixture initially omitted callback metadata. After supplying it, both revisions opened and called the tool. The fixture then needed RETURNING to verify its expiry update. The successful run verifies an automatic refresh and tool retry on both revisions. The legacy transport also attempted an optional GET stream and received 405.

The 24-hour soak of 89746dd, 100.3 million actions, research/bench/20261225T025659Z-v0.1.0-55-g89746dd-soak-24h.txt and the minutes beside it:

- It ended FAILED: 545 of 100,306,555 actions were counted as wrong. All fall between 15:30 and 15:44 and between 18:02 and 18:12 local time, while other programs had the machine at a load of 40 to 287 and it stood still for up to 37 s at a time. At 15:31 the kernel ran out of memory and killed a compiler. For the second window no such kill was found.
- By kind they are timeouts, connections that ended without an answer, and 500s. The log keeps one example of each kind, and none is a wrong or mixed-up reply. No app died, no task panicked, and there was no wrong reply in the 10 hours after the second window.
- Memory in quiet windows does not creep: the median of the first third is 318 KB and of the last 340 KB for notes (208 to 472 KB), 676 and 742 KB for the files example, level from about the tenth hour. Descriptors stayed at 7 and 8.
- The script excused what followed a disturbed database, but not what was lost while the machine stood still. It now counts that apart and names it in the verdict; wrong contents, deaths and growth fail as before.
- Proof for the new rule, v0.2.0, five minutes each: with the soak and its apps frozen for 40 s, 8 requests are lost, all while it stood still, and it passes; with only the apps frozen, the same kinds of fault count as wrong and it fails. The first run gave timeouts only, so it does not reproduce the dropped connections and 500s of the long run, which also had a slow disk and no memory.

A rare route with large state, reported by app A (24 KB more idle memory for a route that is hardly used), fixed in 6922531, ea766f6 and f92c953. Logs: research/bench/20261226T*-rare-route-*.txt; those named f92c953 are of the final version:

- All routes are one future, so every request has the size of the largest route, a small read too. bench/large.py with one route of 0 to 64 KB, static build, private memory once quiet, after 8 rare requests with one connection left open: 52, 56, 132, 216 and 644 KB for 0, 1, 4, 16 and 64 KB of state. Now 56, 52, 44, 40 and 36 KB.
- It stayed in two places. Up to 8 request slots were kept until the last connection closed, so one idle connection held 8 times the state. And the future is made on the stack and moved into its slot, which used that many pages of stack for good, also with all connections closed (64 KB of state: 72 KB of stack, now 8 to 16). Heap that was freed did go back with musl.
- Now the stack and slots above 4 KB go back after a quiet second. An app that is never quiet for a second keeps them, like its buffers. Smaller slots stay until the last connection closes, as before: at most 32 KB.
- The first fix gave every slot back, and made something else worse. Torture failed once in 2 runs: 1,000 live clients left 176 KB behind where 144 is allowed. At first this looked like chance, because where long-lived small allocations land depends on the order of all others. A control decided it: both engines with a small extra allocation at the start, of 12 sizes. After that burst the heap is either about 44 or about 96 KB: 96 in 2 of 24 runs of the old one, in 16 of 24 of the first fix. Without the small slots, later allocations open new pages, and one that lives long (the last message of a Topic, the shrunk task table) keeps 64 KB of them. With only large slots given back: 96 in 2 of 12 runs (old 3 of 12), and with a route of 8 KB in none of 12 (old 2 of 12). Log: f92c953-rare-route-heap-control.
- Found on the way: the runtime cleaned up only after events on sockets. When a timer closed the last database connections, nothing followed, and task tables of 50 KB could stay until the next request. It now cleans up after any work.
- Dead ends: writing the future straight into its slot (the compiler still makes it on the stack first, and a small read took as long); writing a Topic's new message over the old one (no difference).
- The first version gave back 512 KB of stack at most. The torture case found that a debug build uses 616 KB for a route with 64 KB of state. It is 1000 KB now, just under the 1 MB that Linux keeps free below a stack.
- torture.py waited for ever when the app closed a live client before its first event, as it does with one that sends nothing for 3 s, on a machine that stands still. It fails now.
- Left as it was: with glibc, which only development uses, about 36 KB of small freed buffers stay after 8 requests at once when the largest route is small.
- density.sh samples 10 s after the last request, which is when idle database connections close, so on a busy machine it catches some apps before and some after: 157 to 165 KB for the old engine and 144 to 158 KB for ea766f6. After 20 s it is 138 to 139 KB for the old one and 135 to 136 for f92c953.
- clippy::large_futures at 4 KB names nothing in a new app (largest future 1.3 KB). In notes it names only sign-in with another provider: mote-auth's oidc.rs has futures of 5.7 to 6.2 KB, which every request of an app with that sign-in carries. Not changed here.
- Merged with dev e051608 (0f18019) the change is 2.1 KB of code. That passes a page border there: 542,784 bytes against 538,688.
- docs::the_sql_example_is_current runs into its 2 s now and then while the machine is busy: 1 of 12 runs with either engine. It waits for the shared PostgreSQL.

After the 0.2.0 merges, 26 December:

- The consent fault of b404523 was fixed on the oauth-server branch (b69b3a6) and that branch was not merged, so dev kept the fault for a day and the hostile review found and fixed it again (163a663). Both are merged now; the second also takes a null origin when Sec-Fetch-Site says same-origin. An app that sets the policy itself is not affected.
- log::tests::a_stuck_reader_costs_lines_and_no_time failed each time on a machine whose user holds many pipes: the kernel then gives new ones 8 KB instead of 64 KB. Seen before in the OAuth work and left as unexplained. The test assumed that one read makes room for the rest of a long line; the logger was right. The test now reads until it is.
- The webhook example's test failed once in 5 runs of the workspace, then in none of 22, and in 1 of 400 of its own, 20 at a time: "Address already in use". It gives its free port back before it binds it, and another process can take it. Test only, open.

Hostile review of the OAuth server, sealed secrets and the MCP catalog, 26 December. No way was found to get a code or token that belongs to somebody else, or to use one twice. The faults, all in b404523:

- Chromium left the person on the consent page when the client's callback redirects to another host or is on [::1], because it applies form-action to those redirects too. Found by driving the browser. The code was spent by then.
- Registrations that were refused still took a database connection and a lock each: 400 clients that kept asking raised a one-query page from 0.2 to 15-24 ms for everybody, p99 254-495 ms. A process now refuses by itself for five seconds after a refusal: 0.2 ms, p99 0.4 ms (oauth-flood in research/bench).
- 64 open consent pages closed a client to everybody, and services may register once for all their users. The limit is per person now.
- A signed-in person could connect all 10,000 clients, which are then never evicted, and close registration for 90 days. Now 100 clients per person and 32 sign-ins of each, the one unused for longest making room.
- A double click on "Allow" ended in an error, because the browser shows the answer to the second click. Found by driving the browser. The same page now gives the same code for ten seconds or until it is redeemed.
- /token said invalid_grant for a registration that was evicted, so clients kept the dead client_id. It says invalid_client now.
- A copy of the database and any one dead refresh token gave the current one, through the stored salts. Only the last salt is kept now.
- Traps of the attack script itself: an empty search for secrets passes, so it first has to find a planted hash; and since the engine shares its port, two lab servers left over from an earlier run answered part of the requests. It refuses taken ports now. And it never redeemed the code of its consent race, so a fast machine reached the limit of 64 open pages and stopped at 429.
- The fixes had added 25 KB to an app with the OAuth server, because each closure given to query compiles all of it again. One shared function for statements without rows: 727 KB before the review, 752 with the fixes, 676 now (oauth-size).
Review probes against the browser queue in a18226b (through cb0dc54) found four faults, fixed in fbb805d:

- A permanently rejected value blocked corrections behind it. A fresh request now combines a definite refusal and the next authored patch.
- A forbidden document paused every document. Only a lost session pauses the account.
- An edit arriving between a lock callback and settlement of its promise could lose its wakeup. Each flush now takes its own lock turn.
- Freezing a large entry needed room for a second copy. At quota the queue moves the entry and retries storage errors.

The shared query loop (bc80d5d) was merged on instruction counts, since the machine was never quiet enough for the throughput floors: +0.7% for one note, +0.3% for the list, none for /healthz, for 15 to 20 KB less binary. research/bench/20261226T184500Z-5dc99db-query-loop-instructions.txt. The floors are still to be shown before v0.3.0. The size budget in AGENTS.md now says 0.53 MB, which is what the features cost; 0.45 MB is the aim.

A limit per visitor address on registration, 26 December. Asked for because the proxy of app A cannot limit requests, and one address could use up the 100 registrations a minute that everybody shares:

- A web app behind a proxy sees 127.0.0.1 as everybody's address, and a header can be forged, so the app has to name the header and which address in it counts. One rule covers a header that the proxy overwrites and a list that proxies append to: the nth address from the end. bench/address.py checks it with Caddy, nginx and HAProxy, alone and behind a second proxy, in a network where the visitors have addresses of their own.
- Trap in Caddy 2.11.9: {client_ip} behind a trusted proxy is the first address of X-Forwarded-For, which the visitor writes, unless trusted_proxies_strict is set. Found by the script, where a visitor passed the limit 66 times of 80. The documentation has the line.
- Trap of nginx and HAProxy as the second of two proxies: whoever reaches them past the first can forge an address, 40 of 40. Caddy does not believe such a visitor.
- The table compares whole addresses instead of hashes. With 256 slots looking at all of them is cheap, and no choice of addresses can make two visitors collide.
- Not solved: a visitor with ten addresses, which one IPv6 customer has, can still use up the shared limit.
- Provider::begin and finish were futures of 6.0 and 6.3 KB with TLS, which every request of an app with sign-in had room for. Named by the new check for large futures; an app from the template with sign-in failed it in five places. The exchange with the provider is boxed now: 440 and 672 bytes. The routes of the OAuth server take 1.7 KB.
- With sign-in and TLS that app is over the template's binary budget, 2,013 of 1,024 KB, and within the others. A trap when measuring: on a RAM disk such as /tmp the kernel counts every mapped page of the binary as dirty, and mote check then says 764 KB idle for the bare template, which is 64 KB on a disk.
- Faults of the new scripts and tests: the first forger sent only random headers and so missed one of the wrong settings; the first clean-up left a container running; and one test sent bare line feeds, which the engine refused.

Page tests of app A, 16 suites unchanged, one at a time 846 s and two at a time 364 s: about 14 to 6 minutes, uncontrolled. The load differed, and one suite failed in the first run and two in the second, which ends a suite early. All were waits for a fixed time and pass alone. research/bench/*page-serial.txt and *page-after.txt.

## 0.3.0, 26 December 2026

Qualified on the merged tree, raw output in research/bench/20261226T190000Z-v0.3.0-*:

- Speed on a quiet machine (load 2 to 3), three runs: 197k health checks, 96 to 99k single reads, 46 to 54k lists a second, all above the floors, which the busy evening had left open. Idle memory 140 KB per app of 40 (the table says 137; a run two hours before gave 134 to 135).
- torture.py 102 of 102, 242 tests with the slow ones, clippy clean. notes: 519 KB with small std, 755 KB default (768 in 0.2.0). Clean build 1.18 to 1.33 s and edit 0.10 to 0.13 s at a load of 12, the same as 0.2.0 beside it.
- Upgrade: the 20 apps that agents built on 0.2.0 in the second eval round, moved to this engine with no change to their code, pass their own tests, SQL check and clippy. Three of the four AI apps are told of futures of 22 to 28 KB. A first run showed failures in five apps: the script gave apps of the same name one build folder, so one ran the tests of another.
- Not covered: 24 hours of load (started after the tag), aarch64 on real hardware.

0.3.1, the same evening: a real MCP client left out the optional `resource` parameter and app A's OAuth server refused it with invalid_target (497c205). None of our clients in the tests did that. The first torture run failed 1 of 102: bench/oauth.py still counted a missing resource as an attack. It now leaves it out on purpose at the end, and tries every wrong value as before; four seeds pass. The other 101 checks and the 242 tests passed on the same code. research/bench/20261226T202000Z-v0.3.1-*.

The 24-hour soak of 0.2.0, 92.6 million actions, 26 to 27 December, research/bench/20261226T031822Z-v0.2.0-soak-24h.txt and the minutes beside it:

- PASSED. No wrong reply, no app died, no task panicked. The app got a database that was killed 21 times and restarted 29 times, and connections cut 2,111 times.
- 201 requests were lost, all while the machine stood still (107 stalls, load up to 207 from other work). These are timeouts, connections that ended early, and one 500.
- The steady clients and the restarted app got 481 answers of 500, all accounted for: 444 soon after connections were cut, 23 after a kill or restart of PostgreSQL, 13 after a stall, and the one above.
- Descriptors level at 7 and 8. The files example: 748 KB at first, 662 at last.
- Open: quiet memory of notes was 294 KB at first (median of the first third) and 506 at last. That is within the script's limit of 256 KB of growth, but not level as in the soak before (318 and 340). It is one step and not a climb: 192 to 424 KB in the first 16 windows, 572 in the one at 22:17, then 436 to 604 with no upward trend. In that hour PostgreSQL was killed or restarted several times and the load once reached 50; the cause is not known, and the process is gone. During the soak of 0.3.1 a watcher, bench/heapwatch.py, keeps the pages of every quiet window, to tell scattered small allocations from something that is kept.

## 0.3.2, 27 December 2026

Fewer system calls and round trips, asked for by an app that signs people in ("app B"), which was slower on this engine than on Tokio with two threads. Every commit was compared with 0.3.1, taking turns; a commit that made something worse was not to go in. Raw output: research/bench/20261227T113500Z-v0.3.2-*.

- Final build against 0.3.1. Small reply through upload::serve_on, 10 connections, log to a pipe: 205k to 276k requests a second, p99 67 to 44 µs, CPU 3.56 to 2.35 µs. rt::blocking one after the other: p50 43 to 32 µs. notes: health checks 198k to 250k, single reads 93k to 101k, lists 53k to 56k. Idle memory after a burst 60 KB both. Binary 755,264 to 760,000 bytes, 519,008 to 524,416 with small std. Eight statements in a transaction: 87 µs one by one, 30 µs piped.
- Most of the gain is the shared write of the request lines (dc8b0e2).
- Failed the gate: bbb71db skipped the empty read for database connections too, and single reads and lists fell by 7 to 8%. The likely reason, not proven, is that answers were then handled one by one instead of several per turn. Now only for what clients send.
- Trap of measuring: in the first comparison notes seemed 14% slower and 72 KB larger when idle for a commit whose binary was byte for byte the same. The order of the turns was not random, and the machine had a load of 25. The second had a copy of the old build among the candidates and a random order.
- One mistake of the new code was found by its tests before it was merged: a statement counted as prepared after BEGIN had failed.
- With scrub (wipes buffers, off by default): 267k instead of 276k requests a second.
- torture.py 102 of 102, 253 tests with the slow ones. No soak of this version: the one that runs is of 0.3.1.
- Found after the release, in an app: a marked migration that was deployed and replaced a CHECK with a wider one was reported as changing the constraint. The file could no longer be edited, so `mote check` failed from then on. A file the previous release has is now only noted (71e7e07 had held every marked file against the newest history alike).

Does the memory of an app that takes and serves files grow with every request? In the soak of 0.3.1 the files example went from 562 to 712 KB in seven hours. bench/filesmem.py repeats that mix of uploads and downloads in rounds and reads the quiet memory by mapping. Raw output: research/bench/20261227T115503Z-afcd541-filesmem.txt and the files named filesmem of that afternoon.

- It levels off. 0.3.2 with glibc: 1,016 KB after 96,000 requests, then 984 to 1,096 up to 360,000. About 600 KB of it was in the heaps glibc gives the eight disk threads. A static build with musl: 88 KB from 30,000 requests to 360,000.
- Nothing was kept by mistake. What the app itself holds is 6 KB. The rest is free memory that glibc does not return: the end of a thread's heap, which malloc_trim leaves alone, also when the thread is gone; and the main thread's cache of small blocks, about 200 of them on some 50 pages.
- Fixed in aecb91f (4e032b3 in the names of the raw files): the disk thread read a small file into up to 32 KB of its own heap. It now gets the buffer from the request, and its heap keeps 4 KB. The app levels off at 540 KB (524 to 568 up to 360,000 requests; 544 to 640 in a run up to 600,000). CPU time and instructions for a small download are the same within noise and 1.2%; the files example is 368 bytes larger. bench/files.py has a case: 800 small downloads left up to 132 KB per thread, now 4.
- Found on the way, fixed in 49078f2 (1026cd8 in those names): the list of timers gave its room back only when it was empty, so in an app with one timer of an hour it stayed as large as a burst had made it, 24 bytes for each timer set. It changes nothing in the numbers above, because the longest timer there is one minute. 208 bytes in the files example, 248 in notes, whose static file keeps its size.
- Dead end: M_ARENA_MAX 1, one heap for all threads, saves as much. But a blocking thread that does nothing but allocate then takes two thirds of the requests from the main thread (75k to 27k a second, and its own work falls to 41%), because both wait for one lock. With 2 it depends on luck who shares.
- Dead end: threads that end after 250 ms instead of 5 s, so that malloc_trim runs after the last of them. Hardly less memory, 918 KB, since malloc_trim does not touch the end of their heaps. That the next threads use the heaps of the last ones is what glibc does already; there were never more than eight.
- torture.py on 1026cd8: 102 of 103. "200 uploads at once" wants every health check within 100 ms and got 189. These runs were held to four slow cores at the lowest priority beside other work; there the same check failed 4 times in 5 on 0.3.2 and 3 in 5 with the fix. files.py was run again with the machine to itself: all passed (20261227T133500Z-49078f2-files-own-checks.txt).

What still grows in a static app with a database? App A rose from 148 to 412 KB in 160 rounds of work, read when quiet. mote::count::bytes() now tells a leak from memory the allocator keeps, and bench/livebytes.py runs each kind of work alone. Raw output: research/bench/20261227T140000Z-0660489-livebytes.txt.

- One thing was kept by mistake, found by app A's chat with bench/musl-heap.py: a sleep that was dropped left its 24 bytes in the list of timers until its time. mote-files gives a slow reader a minute, so 24 bytes stayed for that minute for each download that had filled its socket once. 12,000 reads: 36 to 360 KB, live bytes 11 to 301 KB; now 76 KB and 13 KB (20261227T135529Z-4290173-timers-slow-reads.txt). Every rt::timeout around a call had the same fault.
- Fixed in 4290173: the list is sorted, and a dropped sleep finds its entry and takes it out. 60 bytes more code in the files example, 180 in static notes, both files not larger. Instructions per request within 0.2%. Starting and dropping one costs 0.1 to 0.2 µs among 100 others, under 1 µs among 1,000, 7 µs among 10,000 when it ends in the middle of them, 14 µs when it ends first.
- Dead ends: the socket's own deadline in place of the timer (works, but mends only the downloads); a second heap of dropped entries with a rebuild when they are half (1.4 KB more code, and the rebuild of a long list holds up everybody); VecDeque in place of Vec (2.6 KB, almost all of it insert and remove).
- Nothing else leaks. Over 1,000 rounds with the pool closing in between, live bytes stay the same within 1,500 for each kind of work, apart from the timers above. Private memory in KB at the start and in the second 500 rounds: http 52, 52; one query 48, 56; live clients 48, 64; writes 48, 68 to 124; MCP 52, 132 to 200; lists 48, 152 to 212; a long tool result as a stream 48, 192 to 296; all mixed 48, 144 to 312. Files: 44 to 56 for uploads of any size, cut uploads and whole downloads.
- What rises there is free memory that musl keeps. It gives a block of slots back when the last one is free, but after 100 rounds of that in one size it keeps one block of that size for good (sizes from 128 bytes to 26 KB; larger ones always go back). A buffer that grows to 30 KB passes through eight of these sizes, whose blocks are 8 to 128 KB. The blocks found empty in quiet apps were of 8, 9, 11, 13, 16, 18, 21 and 26 KB. One of each, all pages used, is about 600 KB, so that is where it ends. There is no call that gives them back.
- Trap of measuring: git archive gives files the time of their commit, so cargo took an unpacked older version for built and two binaries of different versions were the same. Compare checksums, or touch the files.
- Small downloads that wait for a slow disk (bench/waiting.py, static musl, 30 KB each, three waves, 20261227T141024Z-4290173-waiting.txt): since aecb91f each waiting read holds its buffer of 32 KB, of which musl touches the first and the last page. 1,000 at once: 21 MB private at most and 51 MB mapped, against 12.6 and 14.8 MB on v0.3.2; 3,500 at once: 72 and 171 MB against 42 and 45. 20 s after the last client left it is 92 to 156 KB on both. Every reply was right and a health check took 8 ms at most. Neither the limit on downloads (only for files over 32 KB, and taken once the file is found) nor that on memory for replies counts them; what bounds them is the 4,096 connections, so some 85 MB.
- torture.py on 4290173: 106 of 106 with four slow cores to itself (20261227T135840Z-4290173-torture.txt). With other runs on the same cores three health checks of files.py were too slow, 30 to 131 ms (20261227T135430Z-4290173-torture-busy.txt).

Small downloads that wait for a slow disk no longer hold a buffer each. Raw output: the files of 20261227 with 92de59a, e68026d, 30d38be or 5580014 in their names; static musl unless it says glibc.

- At most 32 small reads hold a buffer of 32 KB. The others wait in the same queue, and a buffer that comes back goes to the first of them; no thread takes a job that still lacks its own (d23cf80, 5580014). A waiting read also lends its empty reply buffer of 4 KB back to the loop (92de59a). Private memory at most with 1,000 and 3,500 waiting: 8.7 and 26.9 MB, against 12.6 and 42.5 MB on 0.3.2 and 20.9 and 72 MB before. Mapped: 10.7 and 29 MB, against 15 and 45, and 51 and 171. 20 s later 80 to 116 KB.
- Found on the way: the change that took buffers from the loop (aecb91f) had made small downloads slower in static builds, and was only measured with glibc. musl maps every block of 32 KB anew and unmaps it when it is freed: 19,500 requests/s instead of 38,700 with 30 KB and 32 at once. Buffers now stay in the pool while it has threads, for 5 s after the last read. Measure a change to buffers with both libraries.
- Four faults of the new code, found before it was merged. Results that nobody wanted went to the end of the queue, behind the reads that waited for exactly their buffers, and all stood still (found in review; now they go first, and pool/tests.rs has the case). The last thread freed the spare buffers after the loop had given its free memory back, so with glibc 124 KB stayed (found by the slow() case of files.py, fixed in e68026d). Each buffer that came back woke all four threads: with 256 at once 3.5 waits of a thread per request instead of 0.15, and with glibc 43,000 requests/s instead of 51,000, while the instructions in user space looked better than before (found by the last speed run, 30d38be). Waking one thread per buffer still made 1.0, because the thread is done before the next buffer comes. Now the loop wakes them once, after all that was ready in its turn (5580014): 0.16 to 0.18.
- So count context switches beside instructions when threads are involved (/proc/PID/task/*/status). Per request at 256 at once, 0.3.2, before and now, 4 KB: glibc 26,464, 26,735 and 25,338 instructions with 0.13, 0.19 and 0.18 waits; static 29,658, 29,821 and 28,644 with 0.52, 0.96 and 0.17. One at a time: 26,496, 26,224 and 26,407; static 30,710, 30,926 and 30,998; 3 waits each. Requests a second were not compared on 5580014: 30 of 32 samples were left out because the machine was busy (20261227T162222Z-5580014-requests.txt).
- Not larger: the code of the files example is 0.3 KB smaller than before, although all this is new. Six kinds of disk job each had their own copy of the locking, the catching of panics and the waking; now only the part that knows the types is there per kind. 19 allocations per small download instead of 21.
- Dead ends, all with the same effect on memory: a line of turns in front of the pool (2.5 KB more code), buffers in an array of the pool (4 KB), a second queue for jobs without a buffer (2.0 KB), one queue without the merged job code (1.7 KB). 16 buffers instead of 32: half a megabyte less while many wait, and 0.27 waits per request.
- Known limit: all loops of a process share the buffers, so a loop that is blocked while its reads are done holds them until it goes on. docs/mote-files.md says so.
- torture.py on 5580014: 106 of 106, on four slow cores beside other work. files.py in turns with the version before: one health check too slow in one of two runs of each, 241 ms during 200 uploads before and 109 ms during 400 killed connections now (limit 100), as on 0.3.2 when the cores are busy.

App A in production, 27 December: moved from the 0.2 pin to 0.3.2. Numbers as its chat reported them, not measured again here and without raw logs:

| | 0.2 pin | 0.3.2 |
| --- | --- | --- |
| idle memory in `mote check` | 140 KB | 100 KB |
| allocations per health read | 1 | 0 |
| x86-64 binary | 3,258 KB | 2,978 KB |
| rebuild | 612 ms | 618 ms |
| private memory during 200 rounds of 2 uploads and 60 ranged reads | 488 KB (round 20) to 692 KB (round 200) | between 528 and 704 KB from round 20, no steady climb |

The soak of 0.3.1 was stopped after 8 of 24 hours at the person's request, 33.9 million actions, none wrong: it is no passed soak.

## 0.4.0, final measurements of the release commit

Commit b073a69 against the last commit before the merge (abbb5c8; the binary was built from a release checkout with the same sources, d4a5fb3). Notes, static build, one loop. Idle is the mean of 20 starts, the rest medians of 3 alternating turns. Index of the raw files: [verified-release-results](bench/20261227T205353Z-b073a69-verified-release-results.txt).

| | Before | 0.4.0, loops off | 0.4.0, opted in |
| --- | --: | --: | --: |
| idle private dirty / PSS | 49.6 / 706.4 KiB | 48.8 / 699.0 KiB | 49.8 / 765.2 KiB |
| per live client | 0.864 KiB | 0.864 KiB | 0.872 KiB |
| instructions: health / read / list / write | 8,575 / 17,188 / 94,310 / 20,315 | 8,334 / 16,695 / 93,712 / 19,635 | 8,705 / 17,361 / 94,378 / 20,585 |
| static file / .text | 749,856 / 538,870 B | 747,104 / 535,398 B | 831,776 / 598,358 B |

The first torture, PostgreSQL and traffic runs failed while another probe had filled this computer's connection tracking table (262,142 of 262,144 entries). The logs of those failures are kept. All repeats, with the table below 5 %, passed. Speed and build time were not measured: the computer was not quiet. No long soak has been run on 0.4.0.

## 0.4.1, final measurements of the release commit

Commit fcb4e6c against b073a69 (0.4.0). Notes, static build, one loop. Idle is the mean of 8 starts, the rest medians of 3 alternating turns. Index of the raw files: [verified-release-results](bench/20261227T213615Z-fcb4e6c-verified-release-results.txt).

| | 0.4.0 off | 0.4.1 off | 0.4.0 opted in | 0.4.1 opted in |
| --- | --: | --: | --: | --: |
| static file / .text | 747,104 / 535,398 B | 748,448 / 536,358 B | 831,776 / 598,358 B | 834,400 / 600,054 B |
| instructions: health / read / list / write | 8,334 / 16,695 / 93,712 / 19,265 | 8,241 / 16,602 / 93,619 / 19,407 | 8,705 / 17,361 / 94,379 / 20,346 | 8,612 / 17,268 / 94,285 / 20,215 |
| idle private dirty / PSS | 50.0 / 702.0 KiB | 49.0 / 705.5 KiB | 48.5 / 764.5 KiB | 48.0 / 768.0 KiB |
| per live client | 0.864 KiB | 0.864 KiB | 0.868 KiB | 0.864 KiB |

The file grew by 1,344 bytes, for the connections that wait in the queue at a stop. Two attempts to run torture in a private network ended in the test setup (a quoting fault, and no way to crates.io); their logs are kept. Speed, build time and a long soak were not measured.

Faults found after 0.4.1:

- Test fault, present in 0.4.1: `spread_move_and_drain_with_two_and_four_loops` failed once in a workspace run, 3 of 4 loops had served a request. With the start of one loop delayed on purpose before it registered its listener, the same result came back: the loop counted as running but could not take connections yet. The failed run itself had no trace, so its cause is reproduced, not proven. Fixed in 719b2e0: the test waits for registration and needs a real reply from every loop within its deadline. It says nothing about how evenly or quickly connections spread.
- CLI fault, reproduced at 4b026c5 and found while reviewing 7fd6ac7. Piping documentation to a reader that exited early could panic with a broken pipe. Fixed in 769b736. The test closes the read end before starting every docs output mode.
- Engine fault, present in 0.4.0 to 0.4.2, opted-in apps only: on a busy computer one loop with hardly any work started a second one for the three-second window, because a turn in which other processes had the CPU looked like a stall. With one or ten requests a second on each of 8 connections, more than one loop ran 0 to 62 % of the time in 14 runs, and 0 % in six with a trial of the fix. Raw runs: [false-growth](bench/20261227T185325Z-969163d-false-growth.txt). The engine now leaves out the time the kernel says it waited for a CPU. The first committed fix (9adc764) also restarted the 100 ms saturation clock after each such turn, so a full loop that keeps losing its CPU might never have grown. The clock now moves only by the measured wait.
- Open weakness, in 0.4.2 and after the fix above alike: with a busy process on every core, `spread_move_and_drain_with_two_and_four_loops` fails in about a fifth of its runs (17 of 88 on 0.4.2, 22 of 88 with the fix, 0 of 24 each on a quiet computer). Nearly all fail the same check: a connection that waits on a stalled loop is not taken over by another loop within 100 ms. Whether the test's deadline or the takeover is at fault when no core is free is not known. Raw runs: [loops-preempted check](bench/20261230T070700Z-1f8cfd1-loops-preempted-check.txt).


## v0.5 fast production build lane

The new default was compared with 28d54bb for both the React starter and Notes. The [profile report](bench/20261230T160728Z-28d54bb-fast-build-v05.md) includes the four reverted engine experiments and the unaccepted instruction and private-memory cost. The Notes dev-build budget remains separate from the production edit-to-reply budget.

- Failed optimization experiments on the fast-build lane: 02886fe (boundary inlining, larger starter file and more health instructions; reverted 5b89e8d), d5e1e08 (shared slot cache, larger starter idle private memory; reverted fa2dfd1), dbea024 (shared socket writer, more instructions and more memory per live client; reverted 3cf23ba), da24799 (request-loop inlining, worse write instructions and starter idle private memory; reverted 77a9ddc). None beat the old default on all four routes.

## 0.5.0, release checks

Commit b159887, static musl Notes, one loop, built by build-static.sh. Workspace 370 of 370 twice, both Clippy runs and torture passed. [Raw output](bench/20261230T161950Z-b159887-release-checks.txt).

| | 0.5.0 | floor |
| --- | --: | --: |
| health / read / list requests per second | 244,652 / 101,972 / 60,614 | 180,000 / 75,000 / 43,000 |
| static file | 983,688 B | budget 1,020,000 B |

This run closes the open throughput point of the fast-build lane, whose own runs were disturbed by other work. The private-memory and instruction costs of the faster default are in the changelog. The shipping build avoids the instruction cost.

Faults found after 0.5.0:

- CLI fault, present in 0.5.0 and earlier: a container build of an app that pins its Rust version ended with a failed download, because rustup obeyed the pin inside a container without a network. Found while releasing a real app. Now the container names its own toolchain. The app that failed builds with the fix and a pin the image does not have.

## 0.5.1, release checks

Only the CLI changed. Workspace 371 of 371 twice, both Clippy runs and torture passed at 15bcb55. [Raw output](bench/20261230T170746Z-15bcb55-release-checks.txt). Throughput and memory were not measured again.

Open loss against Tokio: on one core mote does about 6 % fewer durable writes per second (6 of 7 accepted pairs slower, median pair -6.4 %). Both apps mostly wait for PostgreSQL's WAL write lock. Why mote meets more contention there is not known. [Results](bench/write-cost-results.md).

Faults found after 0.5.1:

- CLI fault, present in 0.5.1 and earlier: `mote check` read Private_Dirty, which on a RAM disk includes every page of the binary, so a fresh app under /tmp failed its own 256 KB budget with 868 to 900 KB. Found by an app agent before porting an app. It had been written down as a measuring trap (764 KB) and not fixed, and the slow new-app test did not run `mote check`. Fixed in 0a7b06d: the check reads Anonymous (52 KB from tmpfs and btrfs alike), and the test runs the check with the app on /dev/shm. [Mappings](bench/20261231T094737Z-002b05a-fresh-app-idle-by-mapping.txt), [test before and after](bench/20261231T094957Z-002b05a-new-app-check-test.txt), [fresh app after](bench/20261231T095147Z-002b05a-fresh-app-check-after.txt).

## 0.5.2, release checks

Only the CLI changed. At 09ddf77 the workspace passed 371 of 371 twice, both Clippy runs and the new-app slow test passed ([raw output](bench/20261231T095255Z-09ddf77-release-checks.txt)), and torture passed ([raw output](bench/20261231T095548Z-09ddf77-torture.txt)). Three earlier torture runs stopped in the harness, not in the app: a database migrated by another app, too few descriptors, and no user session bus. Their logs are kept. Throughput and memory per app were not measured again.

## 0.6.0, release checks

The engine changed. 0.5.2 (3d5ffda) and the candidate (code of 4488622) were built from clean clones and run in turns, on the development machine with other light work present. [Raw output](bench/20261231T123035Z-9487ca0-ab-0.5.2.txt).

| Medians | 0.5.2 | 0.6.0 |
| --- | ---: | ---: |
| Clean dev build, 12 runs, wall / instructions | 1.440 s / 13.963 G | 1.450 s / 14.009 G |
| Edit and rebuild, 36 runs | 116 ms / 0.442 G | 122 ms / 0.442 G |
| Clean release build, 4 runs | 3.698 s | 3.675 s |
| Static binary with UI | 983,880 B | 983,912 B |
| Health check, 8 runs, req/s / instructions per request | 246,441 / 7,672 | 246,252 / 7,672 |
| Single read | 109,026 / 16,391 | 109,988 / 16,390 |
| List | 69,584 / 47,485 | 69,630 / 47,486 |
| Durable write, limited by the disk | 3,296 / 17,180 | 3,375 / 17,188 |
| Anonymous memory after load, 6 runs | 66 KB | 62 KB |
| 500 held connections, total | 288 KB | 284 KB |
| 1,000 live clients, total | 924 KB | 922 KB |

No measured value moved outside its run-to-run spread, except 0.3 % more instructions in a clean build. The slower clean builds in the lane's own runs came from other load on the machine. The clean dev build target of 1 s was missed by both versions in this setup, and the memory runs could not reset the database between samples, which affects both versions alike.

The workspace passed 381 of 381, both Clippy runs and torture (112 checks) passed. The new-app slow test failed at 89ca90c and passes after the fix below. A new app: binary 1,109 to 1,117 KB, idle memory 64 KB and first page 111.0 KB unchanged, dev rebuild 176 to 179 ms. [Raw output](bench/20261231T124049Z-89ca90c-release-checks.txt), [torture](bench/20261231T124049Z-89ca90c-torture.txt).

Faults found before 0.6.0:

- CLI fault, never released: the handler that `mote ui` generates (from ffd74b8) answered 406 for a bundle when the client named no stored coding, such as curl. 0.5.2 sent gzip. The lane's own probe test expected the 406, so the quick tests passed; the slow new-app test found it, and it had not been run in the lane. Fixed in the release commits: such a client gets gzip again.

Fault found in v0.6.0 after release: MCP catalogs retained escaped copies of static text and two serialized lists for the process lifetime. Found in Artifacts' idle memory measurement; fixed on the follow-up lane by storing only the original slices and skill manifests. [Measurements](bench/catalog-feed-followup.md).

Fault found in v0.6.0 after release: a Feed subscriber filtering by key could miss A when a later B replaced it. Artifacts worked around it by querying every open inbox stream. The opt-in keyed Feed tracks dirty state per subscriber and preserves A across a burst; the PostgreSQL integration test sends both keys before the readers re-arm. [Measurements](bench/catalog-feed-followup.md).

Fault found in v0.6.0 (mount introduced in ef9ad3d): the mounted revocation route reached the shared token handler but was dispatched there using the raw path. Reported from Artifacts and reproduced with a mounted HTTP register/authorize/token/refresh/revoke flow. Fixed by passing the action selected by the mount-aware dispatcher.

Fault found in the initial pooled replay trial (3195968): after a TLS write stopped mid-record, its synthetic BrokenPipe masked the peer's EOF/reset and prevented replay even for an explicitly repeatable request. The coordinator reproduced it with a real large reused TLS write; the fix reports the peer's read outcome. A write timeout returns immediately, even when a later read might see a close.

Follow-up qualification against v0.6.0 is recorded in [the release comparison](bench/artifacts-followup-release.md). The first pooled replay implementation grew the default Notes binary by introducing another async frame in the ordinary client; 7ac3e06 restored the single-frame path. Correctness passed; shared-host throughput and build samples do not qualify every budget. No release was made from this lane.

Fault in the rollback compatibility history lookup in v0.6.0: after merging a branch that renumbered a migration, the inferred previous release could come from the side branch. Found on an Artifacts merge. The Git fixture reproduces it; looking for the addition on first-parent history selects the state before integration.

Fault in the original migration mutex: every test schema in the database queued behind the public migration lock. The per-schema fix (59c6a59) preserves the old key for public and NULL, but exposed PostgreSQL lock-table exhaustion while parallel tests dropped large schemas. Batched cleanup (19d4b0a), test-only migration slots (497b542), and explicit slots for large raw test fixtures (b298e77) address that pressure. Test cases do not reserve slots between transactions. The CLI reaps schemas after it kills a timed-out case with a configured test database (159d5fe).

Fault in the allocation budget probe: the process-wide counter attributed late startup allocations to reads. Artifacts traced this during job settlement. A bounded settle before the first sample (d8267f1) leaves the warmup count, measured reads, subtraction and rounding unchanged.

Deferred follow-up, not part of this release: port Artifacts' confirmed-deadline job lease renewal (server jobs runner and its renewal SQL) to mote-pg. Retry transient errors only within the last confirmed lease and never revive an expired claim.

Faults addressed after 0.6.1: completed streamed uploads retained a transfer slot until their handlers returned (a6c85bd, reproduced with a second socket refused while a completed upload's handler waited); non-streaming MCP tools kept running after the HTTP client left (988ce71, loopback regression observes the tool future being dropped). The deferred job lease renewal landed as opt-in Job::with_lease (8b95b71); PostgreSQL fences renewal by attempt and checks expiration after acquiring the row lock. See the [comparison against 0.6.1](bench/artifacts-next-release.md).

Fault in v0.6.2: 988ce71 made non-streaming MCP writes cancellable at any await. The Artifacts audit reproduced a legacy asset hard link with no row after a client left during the INSERT. Fixed in 20e29e9: Mote only cancels read-only tools on disconnect; started write event streams also finish. A PostgreSQL deferred-trigger regression holds COMMIT until the client disconnects and checks that a later SQL statement still runs. The Artifacts test now finds the committed row and its matching link. 62bcbf3 also checks that reporting progress after disconnect fails promptly without interrupting the write.

## Unreleased 0.7.0, typed MCP callers and optional catalogs

The Moneybag transport requirements are covered by typed callers, a caller/endpoint tool policy, authenticated entry, optional prompts and readers, image content, nested schema validation, and older handshake support. The original static resource/skill wire fixture is byte identical. The default Notes build still leaves the new catalog dispatcher, renderer, and nested validator out of the linked binary. The common dispatch path grew; per-call allocations fell, list allocations stayed flat, and the static Notes build remains within budget. The tools-only idle sample has one additional dirty page at the median; the larger clean-page increase and its possible file read-ahead cause are reported separately. See [measurements and raw logs](bench/mcp-typed-callers.md).

Faults and dead ends found on this lane:

- The original flat validator in 23b07d5 parsed tool arguments twice and treated a schema-valued additionalProperties as unrestricted. The 25c4bd0 change reuses the flat argument parse and checks schema-valued extra members in opt-in nested mode; flat behavior is intentionally preserved for existing apps.
- 5056da6 made plain Server::new with an empty slice fail to infer the caller type. Found during Foundry integration review and fixed in 0c23465 by retaining a String-specific new and adding new_typed.
- The first nested validator kept its drop code in the tools-only executable (25c4bd0). The private validator vtable in 0c23465 removed that coupling, and ff07bd6 isolated image rendering and parse/dispatch state from the ordinary async handler. A separate unfiltered list loop made the executable larger without a demonstrated speed win (9e854f4, reverted in 19b3596).
- The first 90-tool probe used the wrong HTTP serve signature (685ca24, fixed in 2653681). The first workspace run failed 16 file/CLI tests with EDQUOT on the shared host's /tmp; all 408 passed with a private TMPDIR and no product code change.
- Dynamic catalog permissions initially used -32001 (378d96b), which the SDK reserves for request timeouts. Review against the installed SDK caught the collision; permission denied now uses the distinct server error -32003.
## 0.7.0 lane: `-- mote:replaces`, not released

The comments of an applied migration can now change. At 12f67c3 the workspace passed 408 of 408, Clippy passed and torture passed all 112 checks ([raw output](bench/20270101T150704Z-12f67c3-torture.txt)). The default static Notes binary grew from 988,552 B (23b07d5) to 991,752 B, 3,200 B, built in turn on one machine ([raw output](bench/20270101T151105Z-12f67c3-size.txt)): `migrate` reads the new lines and reports a malformed one. It stays under the 1,020,000 B target. Memory, throughput and build times were not measured; no request path changed.

A first torture run stopped in the harness ([raw output](bench/20270101T150636Z-12f67c3-torture-harness.txt)): `ulimit -n 20000` also lowered the hard limit, and crun then refused every `podman exec`. Use `ulimit -Sn`.

Faults found on this lane:

- CLI fault since c1ce10d (v0.1.0 on): adding casts to a query's parameters, a line comment ran past a lone carriage return, and an `E'…'` literal continued on the next line ended at an escaped quote. Found by reading the scanner before reusing it to compare migrations. Fixed in 6286127, with unit cases.
- Never released (347b14d): `mote sql` would have called a `-- mote:replaces` line a misread rollback mark. Found reading `misplaced`; fixed in 6286127.

Follow-up to 0.7.0 MCP: Moneybag adoption found the protocol-object member cap also rejected legitimate wide tool arguments (ebd77fc) and that duplicate names inside unvalidated argument branches could reach a tool. Fixed in 38f607f: validate full argument trees, keep bounded scans for small objects, and sort wide objects before comparing decoded keys. The first debug regression ran too many 12 MB HTTP-dispatch cases in one test and hit the two-second harness deadline; the committed regression checks the 100,000-member parser and separate smaller transport cases. Release loopback tests also cover 100,000 members top-level and nested. See [measurements and raw logs](bench/mcp-wide-arguments.md).

## Mail transport and runtime lane, 1 January 2027 (unreleased)

Compared ebd77fc and 5da6a5e after merging the typed MCP dispatcher. The last library change after 66a7f97 is the MCP tool annotation encoder. The earlier 23b07d5/bf68767 runs predate that merge. Raw logs are in `bench/20270101T*-*-mail-*.txt`; the first ebd77fc checks log is truncated, and one TLS probe archive lacked the CLI docs. Both were rerun.

Faults present at ebd77fc:

- Moving a collected upload to a blocking worker released its memory charge against a different thread's total. The [drop control](bench/20270101T155300Z-9d4f856-mail-memory-negative.txt) underflowed. 3912dde makes the guard loop-local (a source change for callers moving it between threads). 66a7f97 lets them move only the bytes; keep the guard until the worker finishes, even after disconnect.
- An unsized stream added no-store even if the app set its own policy. The [corrected socket control](bench/20270101T160433Z-3912dde-mail-stream-negative-retry.txt) saw both lines. 2dcbc70 checks both header sources before adding the default. d00ba27 adds the TCP torture case.

On CPUs 0–3, default/all-feature workspace tests passed [435/441](bench/20270101T160953Z-ebd77fc-mail-checks-4.txt) and [445/451](bench/20270101T164040Z-5da6a5e-mail-checks-4.txt), respectively, with strict all-target, all-feature Clippy. The warm suite exceeded two seconds on both. With more concurrency, the cross-replica OAuth test hit its two-second deadline on both. The post-COMMIT wait failed once on 3912dde and a PostgreSQL test timed out during a lease-renewal case on 66a7f97. Neither was observed failing on ebd77fc. They passed on the four-CPU runs. Matching eight-CPU all-feature reruns also passed 441 and 451 (checks-8-pair). Shared I/O pressure is a plausible contributor, not a proven cause.

The first three torture runs stopped after 104 passes each: the disposable PostgreSQL cluster did not start in time. For the repeats a process-local Podman override set `POSTGRES_INITDB_ARGS=--sync-method=syncfs` for initial cluster creation. No changes to running database durability, the shared cluster, assertions or timeouts. The unmodified suites passed [112/112 upstream](bench/20270101T162000Z-ebd77fc-mail-torture-syncfs.txt) and [112/112 candidate](bench/20270101T161611Z-66a7f97-mail-torture-syncfs.txt), including restart under load. The [expanded suite](bench/20270101T162405Z-d00ba27-mail-torture-syncfs.txt) passed 113/113 on the same candidate binary and [again on 5da6a5e](bench/20270101T164135Z-5da6a5e-mail-torture-syncfs.txt).

MCP: the [fixed-core control](bench/20270101T163431Z-66a7f97-mail-mcp-guarded.txt) found 90-tool list time rising 7.622 → 8.689 µs at 66a7f97. 5da6a5e writes each annotation directly instead of building a tuple array per tool. With the same server on CPU 0, client on 4 and 10 batches of 10,000 calls per method and revision, list medians were 7.634 → 7.271 µs and call 1.691 → 1.888 µs ([ABBA](bench/20270101T164211Z-5da6a5e-mail-mcp-guarded.txt), both candidate runs ended busy). In [reverse order](bench/20270101T164256Z-5da6a5e-mail-mcp-guarded-reverse.txt) list was 7.556 → 7.294 µs and call 1.689 → 1.688 µs. Allocations stayed at 6/list and 15/call. No catalog cache or new dependency.

Notes on x86-64, upstream → final. Default static musl: 995,144 → 996,072 B (+928 B, including configurable drain and the extra HTTP/dispatch branches); RO layout: 1,000,136 B both. Both read routes: zero allocations over 2,000 reads each. [Build pairs](bench/20270101T164338Z-5da6a5e-mail-build-pairs.txt), medians: four crates, clean dev 1,436 → 1,464.5 ms, edit 100 → 100.5 ms, host release 3,681.5 → 3,763.5 ms. Clean dev still missed one second. The clean release ranges overlap; the extra opt-in entry points still compile in their crates. Shared disk pressure persisted even at low CPU usage.

Transport probes at 66a7f97 (unchanged by the subsequent MCP-only edit): median private dirty per waiting TLS client was 12.547 → 12.531 KiB, three release runs each, shared config, 16 warm then 256 more Unix socket pairs. This measures client state and waiting tasks, not mailbox state or kernel buffers. Both revisions held 8,192 distinct timer-backed tasks on one loop. See the shared-idle and timers logs.

[Settled density](bench/20270101T164811Z-5da6a5e-mail-density-pairs.txt), two 40-app runs each with the RO layout and 14 seconds idle to let the database pool expire: median unreclaimable 145.50 → 145.05 KiB/app, above the 137 KiB reference on both. [1,000 live clients](bench/20270101T164917Z-5da6a5e-mail-live-pairs.txt) added 0.864 KiB/client on both. In the speed repeat, fresh private dirty moved 68 → 72 KiB; 500 waiting connections held 300 → 304 KiB in total. The pre-hold sample still had eight database connections and the held sample had none, so the difference is not a clean per-socket measurement.

The first full speed run of 5da6a5e missed both database floors (73,641 single reads and 39,139 lists/s). In [guarded ABBA](bench/20270101T164525Z-5da6a5e-mail-routes-eight-guarded.txt), every sample cleared all floors; one candidate run ended at 11 busy cores. The earlier routes-pairs and routes-guarded diagnostics used the app default of two database connections, not speed.sh's eight; a separate guarded attempt on 66a7f97 timed out waiting for quiet. Repeating full speed.sh in reverse order with 200 rows each, [upstream](bench/20270101T165012Z-ebd77fc-mail-speed-repeat.txt) → [final](bench/20270101T165102Z-5da6a5e-mail-speed-repeat.txt): health 239,495 → 240,767, single 97,413 → 102,330, list 58,541 → 58,442 requests/s, no errors or idle wakeups. Shared-host variance precludes claiming a throughput gain.

### Mail lane follow-up: wide argument merge (474d363)

Before merging 55d7d2f, [200 isolated all-feature cases under CPU contention](bench/20270101T165951Z-5da6a5e-mail-load-50.txt) compared ebd77fc and 5da6a5e in alternating order. Two CPU-bound processes shared CPU 6 with cargo t. The disconnect/post-COMMIT and waiting-renewal tests each passed 50/50 on each revision. Maximum times: 109 → 92 ms and 130 → 73 ms respectively. Both tests have internal 500 ms waits involving database locks and writes. The earlier post-COMMIT failure waited for the second insert after releasing the barrier; the lease test timed out during renewal. CPU contention alone did not reproduce the failures. Concurrent database traffic and disk stalls remain possible causes, not established ones. No deadlines changed.

The merge needed the new tool name in the stdio Call initializer ([compile control](bench/20270101T170153Z-63dcd50-mail-merge-stdio-negative.txt)). The shared-handler test now checks the name with null arguments over stdio too. Compared to 55d7d2f, workspace default/all features passed [438/444](bench/20270101T170347Z-55d7d2f-mail-checks-4.txt) → [448/454](bench/20270101T170232Z-474d363-mail-checks-4.txt), strict Clippy passed on both. The static release grew 1,002,952 → 1,003,880 B (+928 B, same delta as before the merge), RO stayed 1,008,328 B. Both measured read routes still allocated nothing.

With the same durable syncfs initialization for the private cluster and all deadlines unchanged, torture passed [112/112 upstream](bench/20270101T170829Z-55d7d2f-mail-torture-syncfs.txt) and [113/113 merged](bench/20270101T170444Z-474d363-mail-torture-syncfs.txt). In [ABBA](bench/20270101T170511Z-474d363-mail-mcp-guarded.txt), the 90-tool handler took 8.790 → 7.415 µs/list and 1.749 → 1.753 µs/call. The [reverse run](bench/20270101T170556Z-474d363-mail-mcp-guarded-reverse.txt) stayed below 0.4 busy cores before and after each sample: 8.633 → 7.284 µs/list and 1.739 → 1.695 µs/call. Both kept 6 and 15 allocations respectively. This confirms the direct encoder retained its list benefit after merging the upstream tool changes.

Full speed.sh, 200 rows, eight database connections and 32 clients, [55d7d2f](bench/20270101T171219Z-55d7d2f-mail-speed-repeat.txt) → [474d363](bench/20270101T171309Z-474d363-mail-speed-repeat.txt): health 242,867 → 241,614, single 100,783 → 102,379, lists 56,883 → 58,085 requests/s. All cleared the floors, no errors or idle wakeups. Private dirty was 68 KiB fresh and 76 KiB after recovery on both. [Settled RO density](bench/20270101T171427Z-474d363-mail-density-pairs.txt) was 145.45 → 145.70 KiB/app (ranges 145.1–145.8 and 145.3–146.1); [live clients](bench/20270101T171535Z-474d363-mail-live-pairs.txt) added 0.864 KiB each on both. After a [noisy first build pair](bench/20270101T170624Z-474d363-mail-build-pairs.txt), [quieter reverse-order](bench/20270101T171359Z-474d363-mail-build-pairs-reverse.txt) medians were clean dev 1,424 → 1,442 ms, edit 101.5 → 104.5 ms, host release 3,657.5 → 3,633 ms. Both dev budgets remain missed on this machine.


## 0.7.3, mote-sqlite

Measured with crates/mote-sqlite/examples/speed.rs, 10,000 rows, log flushed at every commit, database on btrfs on the development machine, three runs each ([raw output](bench/20270101T222123Z-4468a07-release-sqlite-speed.txt)).

| | static musl | glibc |
| --- | ---: | ---: |
| One read at a time | 5.3-6.6 us | 4.9-6.1 us |
| 32 readers, reads a second | 323,284-354,248 | 666,647-677,520 |
| Scan of 10,000 rows | 404-406 us | 334-343 us |
| 1 writer, writes a second | 697-962 | 678-974 |
| 32 writers, writes a second | 670-962 | 670-952 |
| Private memory 6 s after load | 196-212 KB | 760-1,832 KB |

The static program is 1,407,352 B with the recommended settings. Its threads share musl's one allocator lock, which is the likely reason for its lower rate with 32 readers. Writes wait for the disk, so more writers do not help.

Dropped after trials whose output was not kept: SQLITE_DEFAULT_PCACHE_INITSZ=0 (about half the reads a second on musl) and a worker that looks for its next job for 20 us before it sleeps (some 1 us less for each single read, no clear gain with 32 readers).

## Eight apps on 0.7.2, 1 January 2027

Checklists, NCal, Research Foundry, Moneybag, Mail, Artifacts, Engager and Identity were deployed on 0.7.2, see [the record](bench/apps-0.7.2-deploy.md).

- Open: mote-pg test setup (src/test.rs at ea8ab64) can fail in a new database when parallel cases create the same extension. Found when Research Foundry's tests first ran in an empty database; a second run passes.

## 0.7.4, keep_writer

mote-sqlite can close the connection that writes while it is idle (Options::keep_writer, off by choice). Nothing changes by default: before the version bump the static Notes binary was byte for byte the one of 0.7.3. 498 tests with all features, torture 113 of 113, on 87f59e6; only the skill's install line changed after that. [Three runs with the default settings](bench/20270102T002925Z-87f59e6-release-sqlite-speed.txt) used 216-224 KB after load on static musl, against 196-212 KB for 0.7.3, so both versions ran again in turn, [ten times each](bench/20270102T003140Z-2b1d874-release-sqlite-pairs.txt): 192-224 KB for both. The scan of 10,000 rows took 425 us against 406 (medians). The compiled SQLite is the same file in both, so the likely cause is its place in the binary; this was not proven. Reads differ less than the runs do, and writes follow the disk, 720-1,010 a second in both.

- Fault in dc9a409, never released: with keep_writer off, the connection from open stayed until the first write, so an app that only reads saved nothing. Found in review, fixed in 108060e.
- Fault in 87f59e6, never tagged: the version bump left v0.7.3 in the skill's install command, because it changed one version per line.

## 0.7.5, load address and main task

Compared with 0.7.4 in alternating runs on 24111e9. After that only a test changed, so the [checks](bench/20270102T101845Z-537ca19-release-checks.txt) ran again: 502 tests with all features. Torture 113 of 113.

| | 0.7.4 | 0.7.5 |
| --- | ---: | ---: |
| Default static Notes, bytes | 1,005,704 | 1,005,768 |
| [User instructions](bench/20270102T101054Z-24111e9-release-reads-instructions.txt) per health request | 7,669 | 7,670 |
| Per single read | 16,352-16,353 | 16,354-16,358 |
| Per list | 87,796-87,806 | 87,800-87,805 |
| [Private memory per live client](bench/20270102T101232Z-24111e9-release-live-pairs.txt), KB | 0.864 | 0.864 |
| [Unreclaimable per idle app](bench/20270102T101421Z-24111e9-release-density-ro.txt), 40 apps, KB | 145.0, 145.8 | 144.6, 145.3 |
| [Clean dev build](bench/20270102T101542Z-24111e9-release-build-pairs.txt), ms | 1,469, 1,481 | 1,476, 1,488 |

[speed.sh](bench/20270102T100739Z-24111e9-release-speed-abba.txt) cleared every floor. The random load address is in mote build, which these scripts do not use. In Checklists and Mail it changed no file size on x86-64 or AArch64, and Checklists kept the same private memory in three runs each (output not saved).

- Fault in every version up to 0.7.4: an app whose main future panicked stayed up without its main work. Found while porting Aquifer, fixed in e15aff8.
- Fault in every version up to 0.7.4: programs from mote build loaded at the linker's well-known address. Fixed in f61c076 and 24111e9.
- Fault in every version up to 0.7.4: two migrations that create the same extension at once, such as tests in a new database, could fail. Fixed in 2ce9d4a.
- Dropped: linking x86-64 with rust-lld. 35 to 60 KB more file (it keeps the exception tables of removed functions) and 4 KB more private memory.
- Fault in a test of 2ce9d4a, never released: it watched pg_stat_activity inside a transaction, where that view does not change. It failed in most parallel runs. Fixed in 537ca19.

Mail moved to 0.7.5 (21c1764) and was deployed on 2 January 2027 as release 14, after a verified backup: 136 tests, make check passed, 528 KB in use a minute after the start (1,052 KB before, in a process that had been running). Fault in Mail up to release 13: marking, flagging, moving and permanently deleting by UID did not check the folder's UIDVALIDITY on the same connection, so after a renumbering at that moment another message could be hit. Fixed in a8d36ea.

Why do glibc builds fail torture.py's check that memory recovers after 1,000 live clients leave? glibc's cache of freed small blocks, which malloc_trim(0) does not empty. Found while porting Aquifer. Notes at d581b2a, glibc 2.44, three runs each in turn, x86-64, on a shared machine with a load of 15 at the start and 1 at the end ([torture](bench/20270102T114623Z-d581b2a-torture-tcache.txt), [live-sample](bench/20270102T113024Z-d581b2a-live-sample-tcache.txt)).

| | default | tcache_max=128 | tcache_max=0 |
| --- | --- | --- | --- |
| torture: private KB when fresh | 156, 148, 152 | 148, 152, 152 | 156, 156, 156 |
| torture: private KB after the clients left | 388, 364, 388 | 216, 220, 224 | 240, 248, 196 |
| torture: check (limit fresh + 96) | failed 3 of 3 | passed 3 of 3 | passed 3 of 3 |
| live-sample: private KB after the clients left | 200, 196, 188 | 172, 172, 168 | 164, 168, 164 |

- No change in the engine: glibc reads the setting only at the start, so mote would have to restart itself, and its own builds are static musl, without this cache. docs/cli.md now says what an app that links glibc should set. Its cost in speed was not measured here.
