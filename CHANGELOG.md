# Changes

## 0.7.5, 2 January 2027

- `rt::run` shuts down and returns an error if its main future panics. Before, the app stayed up without its main work. Return the error from `main`, so that the supervisor starts the app again.
- `mote build` links each build tree for a random load address instead of the linker's well-known one. Size, memory and build time stay the same.
- `mote_pg::migrate` runs again if another migration has just created the same extension. Tests in a new database could fail on that.
- A second `rt::run` on one thread says so in its error.

## 0.7.4, 2 January 2027

- `mote_sqlite::Options::keep_writer`: set it to false and an idle database also closes the connection that writes, which frees its schema. `setup` runs again on the next write. Code that lists every field of `Options` needs the new one or `..Options::default()`.

## 0.7.3, 2 January 2027

- New crate `mote-sqlite`: SQLite for an app that keeps its state in one file. One connection writes, a few read, and an idle database has no thread. Its [page](docs/mote-sqlite.md) has the build settings for a small binary.

## 0.7.2, 1 January 2027

- A TLS client holds no read buffers while it waits for the server. `Io::read_late` does the same for plain sockets that mostly wait. The TLS session cache remembers 8 servers instead of 32, which frees about 10 KB per app.
- `Req::fields` lists every request header, for an app that hands the whole head on to a router of its own.
- MCP: `Server::new_unchecked` leaves argument checks to the tools, and `ToolResult::failed` marks a result as a failure while keeping its structured content. `drop_calls_on_disconnect` drops any tool's call when its client leaves, and `list_skills_once` lists a skill as one resource. `unknown_tool` answers calls to names that no tool has, and `cache_time` sets how long clients may keep the lists.
- `process::spawn` no longer holds up the loop when the kernel has no descriptor left to watch a child that may not be killed.

## 0.7.1, 1 January 2027

- `mote::process::unblock` lets SIGTERM and SIGINT reach a child that the app starts with `Command` itself, for example in `rt::blocking`.
- Dropping a `process::Child` that may not be killed, such as `sudo`, no longer holds up the loop until it ends. A task collects it.

## 0.7.0, 1 January 2027

- `upload::Collected` is now loop-local: dropping it on a blocking worker used to release request memory on the wrong thread. `take_bytes` moves out the buffer without copying while leaving the charge on the loop.
- An explicit `Cache-Control` on a stream now replaces the engine default instead of adding a duplicate.
- `rt::shutdown_grace` sets a runtime group's shutdown allowance before startup (default 4 s). `Req::with_body` borrows a collected upload for a whole-body handler.
- `Wire::shutdown` sends TLS close_notify before dropping a connection. `client::send_with_head_limit` lowers the combined response header ceiling for one-shot requests.
- An unprotected MCP server can dispatch one newline-delimited stdio request with `Server::stdio_line`.
- MCP supports app-defined Origin checks and gives shared tool handlers the called name. Tool discovery omits empty titles, null params and arguments act like omitted fields, and large argument objects no longer have a 64-member limit. Duplicate keys are refused at every depth.
- MCP servers can carry typed callers through bearer or app-verified authentication, choose HTTP refusal bodies, and filter or refuse tools by endpoint and caller.
- MCP adds prompts, asynchronous resources and URI templates, tool images next to JSON, and opt-in support for 2025-03-26 and 2024-11-05 handshake clients.
- MCP offers opt-in nested argument validation with exact number spelling and paths in errors. Existing flat schema validation and static catalog wire replies are unchanged.
- MCP tools can return ordered text and image blocks. Raw image data is encoded directly into the response, without a separate base64 buffer.
- MCP supports skills with exact, embedded SKILL.md and supporting files. Every file has a resource URI, SHA-256 digest and size in the manifest. Apps can set the cache lifetime and scope of skills discovery independently of other MCP replies.
- The comments of an applied migration can change. A `-- mote:replaces <sha256 of the old text>` line among the comments the file starts with makes `mote_pg::migrate` accept a database that recorded that checksum, without running the file or rewriting the record, so the previous release still starts. A malformed line is an error. `mote_pg::replaces` reads the lines.
- `mote sql --check` and `mote check` accept such an edit of a file the previous release has only if its SQL is the same without comments and blank lines, it lists the previous text's checksum and every line that text had, and its rollback mark is unchanged.
- `mote sql` no longer reads a line comment as running past a lone carriage return, or ends an `E'…'` literal that continues on the next line too early, when it adds casts to a query's parameters.
- New `mote::task` (feature `task`): a value that tasks can wait on, cancellation, a fair semaphore, tasks with a result.
- New `mote::process` (feature `process`): child processes that the loop waits for, killed when dropped. They do not inherit the loop's blocked SIGTERM and SIGINT.
- New crate `mote-s3`: object storage over the S3 protocol, with uploads in parts, retries and listing.
- `client::send_with` sends a body without copying it behind the head.
- `rt::timeout` and the combinators of `mote::task` keep the future they are given once instead of twice, so a task that nests them takes less memory.

## 0.6.3, 31 December 2026

- MCP tools not marked `read_only` finish after the client disconnects. This also applies to started event streams, which 0.6.1 and 0.6.2 both cancelled. Progress cannot be sent once the client is gone, and server shutdown still ends outstanding work at the usual deadline. Read-only tools still cancel.

## 0.6.2, 31 December 2026

- Streamed request bodies (including MCP uploads) release their transfer slot as soon as the complete body has been read.
- Introduced disconnect cancellation for non-streaming MCP tools. In 0.6.2 this also cancelled writes; use 0.6.3 or later to keep writes running on disconnect.
- Opt-in job lease renewal with `Job::with_lease` pauses the handler on transient renewal errors and stops it when the last confirmed lease runs out.

## 0.6.1, 31 December 2026

- Migration and adoption locks are scoped to the current schema. Public (or no current schema) retains the legacy lock. In any other schema, old and new Mote versions do not exclude each other: do not start their migrators concurrently during an upgrade.

- Local app tests and the development rebuild check can use the optional lld path from mote dev. The check reports stock and lld times; production linking is unchanged.
- Pool::send_repeatable can try once on a fresh connection after a reused connection closes or resets before replying. Timeouts are not retried. The default send never replays.
- TLS reads now report the peer read error rather than masking it with a write-side error; after a cut write, a clean transport EOF is reported as UnexpectedEof.
- Mounted OAuth endpoints can revoke tokens at the advertised revocation URL.
- The optional mote-pg feed-keys feature lets a Feed subscriber reload on one exact NOTIFY payload without missing it when another key arrives. Empty notifications and reconnects reload every key.
- MCP catalogs no longer keep a second copy of static resource and skill text. Wire replies are unchanged.
- Database tests no longer exhaust PostgreSQL's lock table: at most four test schemas migrate at once, and cleanup drops tables in small batches. Schemas left by a timed-out test are removed. Release builds contain none of this.
- mote_pg::test::fixture loads a large SQL fixture under the same limit.

## 0.6.0, 31 December 2026

- `Tls::over(io, server_name)` starts TLS on an already-connected socket with normal certificate verification and no DNS lookup.
- The optional `client-pool` feature keeps one fully drained outgoing HTTP/1.1 connection per pool, for plain or TLS calls, without replaying requests after a write attempt.
- mote-tls's dev-only `test-ca` feature lets a single handshake use a fixture CA, without changing normal trust.
- `mote ui --dist <directory>` embeds a prebuilt frontend. New generated handlers negotiate Brotli, gzip and identity, support ETag/304, and expose separate file and app-page handlers for app-specific headers and 404s.
- OAuth endpoints can be mounted below a path without changing the issuer. `OAuth::active_connections` lists bounded current grants with their expiry.
- `Dir::reply_known` serves immutable files with a caller-provided size and ETag, and ordinary file replies avoid allocating short paths and formatted validators.
- `rt::Broadcast` keeps bounded ordered messages with independent cursors and explicit lag reporting. `rt::Topic` is still latest-value only.
- The optional MCP `upload` feature checks bearer authorization before calling the bounded `Upload::collect` helper.

## 0.5.2, 31 December 2026

Only the mote command changed. The engine is the same as in 0.5.0, so an app on 0.5.0 or 0.5.1 can stay there; install the new command for the check.

**Fixed**

- `mote check` failed the idle memory budget of a new, unchanged app that was built on a RAM disk such as `/tmp` (about 870 KB against 256), because the pages of its binary counted as the app's own. `idle_memory_kb` now counts only the memory the app has written (`Anonymous`), which is the same wherever the binary is: 64 KB for a new app.

## 0.5.1, 30 December 2026

Only the mote command changed. The engine is the same as in 0.5.0, so an app on 0.5.0 can stay there.

**Fixed**

- `mote build` in the container failed without a network when the app pins a Rust version in rust-toolchain.toml. The container now builds with its own Rust and says so.

## 0.5.0, 30 December 2026

No code has to change. Update the mote dependencies and the CLI together. An existing app keeps the build profile in its own Cargo.toml.

**New**

- `mote build --shipping` (or `./build.sh --shipping`) makes a slower, fully optimized build for a release. In both measured apps it needs fewer instructions for every measured route than the default build of 0.4.2.
- `mote new --resource <name>` names the example resource, and `--resource none` leaves it out. New apps come with `build.sh` and `start.sh`, and `--no-ui` now gives a working plain page with live updates.

**Changed**

- New apps rebuild for production much faster. An edit reaches the first reply of the static binary in 1.1 s instead of 5.0 (new React app) and 0.3 s instead of 5.0 (Notes). The price: the file is 213 to 232 KB bigger (1,149 KB and 981 KB), private memory after 1,000 requests grows from 788 to 960 KiB and from 728 to 836 KiB, and most routes need 4 to 10 % more instructions. The memory that is written to when idle stays within 10 KiB of before. To get this in an existing app, copy `[profile.release]`, `[profile.shipping]` and their package blocks from a new app's Cargo.toml.
- The binary budget of a new app is 1,200 KB, it was 1,024.
- `mote dev` is told about changed files by the kernel instead of looking for them, and links with a faster linker where it finds one.
- Reads from PostgreSQL need about 200 to 250 fewer instructions when the statement is already prepared.

**Fixed**

- Apps that opted in to several loops: on a busy computer, one loop with hardly any work no longer starts a second one because other programs had the CPU.
- `mote docs` no longer panics when its reader stops early, as in `mote docs mote | head`.

**Known weakness**

- With several loops and every core of the computer busy, a connection that waits on a stalled loop may not be taken over by another loop within 100 ms.

## 0.4.2, 28 December 2026

No code has to change. The engine is the same as in 0.4.1.

**Changed**

- `mote docs <page>` prints a short guide and a list of the page's sections. `mote docs <page> <section>` prints one section, `mote docs <page> all` the whole page. The guides for mote, mote-pg and the CLI take about 12 KB together instead of 63.

**New in the docs**

- Complete, tested examples for: live updates with a `Feed` and with a `Listener`, many viewers who each watch one document, transactions, streams at shutdown, waking and draining, JSON strings, and the address `mote check` hands out.
- Several notifications may arrive as one: treat a payload as a hint and reload everything you show, or compare versions.
- How an app with a build script of its own gets a static musl binary.

## 0.4.1, 27 December 2026

No code has to change. Update the mote dependencies and the CLI together.

**New**

- `mote check` replaces `{port}` and `{listen}` in `check_env` values, for an app that reads its address from a variable of its own.

**Changed**

- A reply with an empty `ctype` has no `content-type` line. It used to have a blank one.

**Fixed**

- At shutdown, connections that wait in the listener's queue are accepted and answered before the listener closes. They used to be reset. Up to 1,024 are taken, within the connection limit, and each has 25 ms to send its first bytes. A client that connects in the instant before the close can still be reset.
- If adding a loop and then watching the listener again both fail, the server tries again instead of ending.

The docs now say plainly that request paths are logged by default, and how to keep secrets in reset and invite links out of the log (`mote docs mote`).

## 0.4.0, 27 December 2026

**New**

- HTTP and upload servers can opt in to several loops with `serve_loops`. Set the limit with `rt::loops` or use `mote_pg::loops` for a shared PostgreSQL pool. `serve_on` still runs on one loop.
- `log::paths` can redact or omit the path in request logs. `Ctx::quiet` skips the request log for replies below status 400. `rt::stop` requests shutdown from any loop.
- `client::dial` tries each resolved address in order within a shared connection budget after DNS lookup.
- `Pg::query` reports the command count for statements that return no rows. `mote_pg::settings` sets session options when connections open, and `Conn::into_transaction` lets a transaction own its pooled connection. `mote_pg::adopt` records an already applied migration prefix after the caller verifies the schema.
- `mote sql` supports `text[]` results and `-> pipe` helpers for statements without result rows. Generated `Timestamp` values support debug formatting and total ordering.
- `mote check` accepts startup arguments and environment settings for its budget runs and can take `--previous <deployed commit>`. SQL checks report bad rollback-safe marks on unchanged deployed migrations as notes. `mote build --local` can use plain `ar` with `musl-gcc` when the prefixed archiver is missing.

**Changed**

- `Topic` can be shared across loops. `Topic::next` returns `Arc<[u8]>` inside the existing `Option`. `Upload` and `Form` stay on their owning loop.
- With multiple loops, the engine shares memory and transfer limits and wakes PostgreSQL job workers across the runtime group. Idle workers retire when traffic falls.

**Fixed**

- At shutdown, idle HTTP sockets check for queued request data before closing.
- Forgetting a PostgreSQL pipeline leaves the connection unusable, even before `BEGIN` is sent. A failed migration commit restores the connection deadline. Concurrent migrations read history after taking the lock, including when the server defaults to repeatable read.
- Small-file reads waiting on disk share a bounded buffer pool. A read waiting for a buffer returns its empty reply buffer, and the last disk worker releases spare buffers on exit.

### Upgrading from 0.3.2

Update the mote dependencies and CLI together. An existing app stays on one loop unless it opts in. No public item was removed and no existing public enum gained a variant in the audited merge. The new `rt::Transfer` enum has `Upload` and `Download` variants.

Request logs include the path without the query by default, just as in v0.3.2. If reset or invite links carry a secret in the path, call `log::paths` before serving to log a fixed route name such as `/reset/:token` or `/invite/:token`. Use a URL fragment or request body for the secret where possible.

| API | Can unchanged code break? | What to change |
| --- | --- | --- |
| `http::serve_loops`, `upload::serve_loops` | No. Both are new: they serve on up to `rt::loops(n)` loops and need a `Sync` handler. `serve_on` keeps its signature, takes handlers with `Rc` and `RefCell` state, and stays on one loop. | Nothing. Use `serve_loops` only to opt in. |
| `rt::Topic::next` | Yes if the result is used as `Rc<[u8]>`. It now returns `Option<Arc<[u8]>>`. | Use `Arc<[u8]>` or let Rust infer the type. |
| `upload::Upload`, `mote_files::form::Form` | Yes if code requires `Send` or `Sync`. Both now stay on their owning loop. The futures from `Upload::read/next`, `upload::relay`, `Form::read/next/text` and `Save::copy` also lose those traits. | Read on that loop and pass owned bytes to work on another thread. |
| `mote_pg::Pg::query` | Calls still compile. A statement that delivers no rows can now return the number in PostgreSQL's command tag. Counts saturate at `u32::MAX`. | If you need the number of callback invocations, count them in the callback. |
| `mote_pg::get` | No for normal `get().await` callers. The function now spells its return as `impl Future<Output = Result<Conn, Error>>`. | Keep `get().await`. |
| `rt::Topic`, `mote_pg::Listener::also` and `Listener::run` | No. `mote::topic::Topic` is re-exported at `mote::rt::Topic`. It gains `Send`, `Sync` and `RefUnwindSafe`. Both listener methods still take `Rc<Topic>`. | Keep existing imports and subscriptions. For a process-wide broadcast, use `static CHANGES: Topic = Topic::new()`. |
| `mote_pg::{Conn, Pg, Listener, Pipe, Transaction}` | No required change. The first three gain `UnwindSafe` and `RefUnwindSafe` where those were absent, and the last two gain `RefUnwindSafe`. | Keep using the objects on the loop that opened the connection. |
| `rt::stop` | No for ordinary 0.3.2 builds, where it was unavailable. Miri-only callers that expect `draining()` to change immediately can break. | Run immediate cleanup before calling `stop()` or use `rt::on_end` for loop cleanup. |
| `mote::client::dial` | Calls still compile. It can connect to a later DNS result and returns the last error if every address fails. Its connection budget after DNS is split among the addresses. | To keep using just one address, resolve it and call `rt::Io::connect`. To bound DNS and connecting together, wrap the call in `rt::timeout`. |

Before opting in to multiple loops, move shared limits, pending steps and shared state out of `thread_local!` and into a static `Mutex`. Release the lock before `.await`. Keep one loop when serving multiple listeners in one runtime. For PostgreSQL use `mote_pg::loops(n)` before `rt::run` to enable the shared query pool. Configure its group-wide connection limit before use. A `Feed` still belongs to one loop and uses a separate PostgreSQL connection while open. Engine memory and transfer limits are shared once workers start. Pooled job workers wake on commits from any loop in their runtime group. No changes are needed for existing listeners or workers.

**Generated SQL and checks**

- If `db.rs` contains `Timestamp`, run `mote sql` and commit the regenerated file. The change for the old SQL tested here was the added `Debug`, `PartialEq`, `Eq`, `PartialOrd` and `Ord` derives. `mote sql --check` reports ``src/db.rs is out of date: run `mote sql` and commit the result`` until then. `mote check` reports the same error at the SQL step, before tests and budgets. `mote sql --check` passed on both fixtures after regeneration. The starter also passed `mote check`.
- Statements marked `-> pipe` and `text[]` result columns are opt-in. Existing statements without those forms need no changes. `mote check --previous <deployed commit>` treats an incorrect rollback-safe mark on an unchanged, already deployed file as a note. Leave that migration alone. Correct or remove bad marks on files that have yet to ship.

## 0.3.2, 27 December 2026

No code has to change.

**New**

- mote-pg: `Pg::pipe` sends several statements in one round trip, and `Transaction::commit_with` the last ones together with `COMMIT` (`mote docs mote-pg`).
- The feature `scrub` of mote wipes request, reply and database buffers when they are given back. Off by default, and free then.

**Changed**

- mote-pg: `BEGIN` goes out with the first statement of a transaction, which saves a round trip. A connection that was lost is therefore an error of that statement and no longer of `transaction()`. A transaction without statements sends nothing.
- After a read that took all a client had sent, the next one waits at once instead of asking again.
- The log lines of requests handled in the same turn share one write. A process that is killed can lose those of its last turn. `log::event` still writes at once, in order.
- `rt::blocking`: the last thread waits 250 ms for another call before it ends.
- `mote::upload`: a request without a body takes no buffer for one.

## 0.3.1, 26 December 2026

- mote-auth: OAuth requests without a `resource` parameter use the server's configured resource.

## 0.3.0, 26 December 2026

To upgrade, change the tag of every mote crate in `Cargo.toml` and install the new `mote` command. No code has to change. Make it a release without a migration of your own: only builds made with 0.3.0 or later can be rolled back to across a migration.

**New**

- An older build starts on a newer schema if each migration it does not know begins with `-- mote:rollback-safe`. `mote sql --check --previous <deployed commit>` tests that mark before the release (`mote docs cli`).
- `mote ui save` prints a queue for "save as you type" that keeps typed text through bad connections, reloads and two tabs. `mote ui test` runs page tests in parallel browsers (`mote docs page`).
- mote-auth: an OAuth server for one MCP resource, a limit per visitor address for registration and sign-in routes, and smaller sign-in futures.
- mote-tls: sealed secrets for the database (AES-256-GCM). mote-mcp: static resources and the Skills extension.
- `http::serve_on` and `upload::serve_on` take a listener, so that an app says "ready" only once the port is its own. `Ctx::peer`, `Req::headers`, `mote::test::address`.

**Changed**

- A rare route with large state no longer costs an idle app memory: with 64 KB of it, 36 KB instead of 644 KB.
- `mote check` names futures that are too large. The limit is 16 KB, or what `clippy.toml` says, 4 KB in a new app. An app that calls an AI provider or signs in may have to put that call in `Box::pin(..)`.
- The query code is compiled once and not for each query: 15 to 20 KB less binary for the notes app.

**In an app made before 0.3.0**, worth copying from a new one (`mote new`): `clippy.toml`, the listener bound before "ready" in `src/main.rs`, and `mote::test::address()` in `tests/api.rs`, without which two tests can now and then get the same port.
