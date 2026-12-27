---
name: build-lean-rust-stack
description: Build, extend, review or deploy very small, fast Rust web apps on mote, our own epoll engine that replaces Tokio, axum and sqlx. An app is one static binary under 1 MB with a React UI inside, PostgreSQL, live updates, AI answer streaming, file uploads, background jobs, MCP and sign-in; it idles near 150 KB and rebuilds in a fraction of a second. Use whenever someone wants a new Rust web app, service, dashboard, internal tool, webhook receiver, AI proxy or MCP server that should be small, cheap to host, quick to build, or one of many apps on a small server (t3.micro, 1 GB VM, Aquifer), mentions mote or the `mote` command, complains about slow Rust builds or memory use of a web app, or works in a repository with a mote.toml, even if they only say "make me an app in Rust". For an existing Tokio, axum or sqlx codebase use build-rust-stack instead.
---

# Build Lean Rust Stack

mote exists so that dozens of always-on apps fit on one small server and an agent never waits for a build. Most of what you know about Rust web development (Tokio, axum, serde, sqlx, tower, tracing) does not apply here and would undo the point: one such dependency costs more memory and build time than the whole app. When you miss something, look in `mote docs` first, then write the few lines yourself.

## Is it the right tool?

Use mote for web apps and services on Linux behind a proxy, with PostgreSQL, whose work is mostly waiting for the network. Say so and use `build-rust-stack` when the app needs a crate that requires Tokio (most cloud SDKs, Kafka clients, gRPC), serves HTTP/2 or WebSockets itself.

## Set up

```sh
mote --version | grep -qF 0.4.0 || cargo install --git https://github.com/olegpustovit/mote --tag v0.4.0 mote-cli
mote new myapp && cd myapp      # a complete app: API, SQL, live updates, React, tests
mote docs                       # the pages; mote docs <page> prints one
```

Read the generated `AGENTS.md` and `src/` before you change anything; it is a few hundred lines and shows the house style. Replace the example resource instead of building beside it, so no dead code stays behind.

Read a docs page before you first use what it describes. The interfaces are ours, so guesses from other libraries are wrong. For an exact signature run `mote docs api <crate>`: it is made from the source and a tenth of its size, so reading the engine in the Cargo checkout only costs you time. `patterns` is long; read the part you need.

| Page | For |
| --- | --- |
| `mote` | routes, replies, streaming, JSON, settings, logging, HTTP client |
| `mote-pg` | queries, transactions, errors, notifications, jobs, tests |
| `cli` | `mote sql`, `dev`, `t`, `ui`, `build`, `check`, types, budgets |
| `mote-files` | uploads to disk of any size, multipart forms, downloads with ranges |
| `patterns` | AI answer relay, signed webhooks, retries, partial updates, limits, uploads |
| `api <crate>` | every public signature with its comment |
| `mote-mcp`, `mote-auth` | MCP server; sessions and OpenID Connect sign-in |
| `mote-tls` | HTTPS to other services. The one heavy dependency (about 1 MB); add it only for that |

## Work in this order

1. **Schema**: a new file in `migrations/`. Put limits, uniqueness and references there with named constraints; the code maps a constraint name to an answer. Never edit a migration that has run. Mark one that only adds with `-- mote:rollback-safe`, so the previous release still starts (`references/deploy.md`).
2. **Queries**: `src/sql/<module>.sql`, then `mote sql`. It checks every statement against a real PostgreSQL and writes typed functions into `src/db.rs`. Never edit that file and never build SQL at run time.
3. **Handlers**: match on method and path in `main.rs`, one module per resource. Check input at this edge: lengths, ranges, allowed schemes, NUL. Answer 400 for unreadable, 404 for unknown, 409 for a taken name, and log a failure once where the request ends.
4. **Tests**: queries in `mote_pg::test::run`, behaviour over HTTP in `tests/api.rs`. Run `mote t`, never `cargo test`: it stops any case after two seconds, so a hang costs you nothing.
5. **UI**: `mote dev`, then `mote ui` to store the build in the repository.
6. **`mote check`** before you call it done: format, clippy, SQL, tests and the budgets in `mote.toml`. `mote build` then makes the static binary for the server named there; `mote build --target x86_64` makes one for this machine, with podman or a local musl target. Then start the real binary and try the feature the way a user would, streams and restart included.

## Rules that keep it small and correct

- To serve HTTP on several cores, set `mote_pg::loops(n)` (or `rt::loops(n)` without a database pool) and pass a `Sync` handler to `http::serve_loops` or `upload::serve_loops`. Move limits, pending steps and shared state from `thread_local!` into a static `Mutex`. Release it before `.await`. `serve_on` always serves on one loop.
- **A blocking call stops every request on its loop. With one loop, it stops every user.** Send CPU-heavy work to `rt::blocking`.
- **State lives in PostgreSQL.** Two copies of an app may share a database, and a restart may come at any time. Keep in memory only what may be lost. Broadcast in one process with a static `Topic`. Across copies use `tx.notify` in the write transaction and one `pg::Feed` per channel per loop. The feed closes its connection when nobody watches. It keeps only the newest message, so let the event say what changed and let the page load it again.
- **Hold a database connection briefly.** Two connections serve an app well as long as no handler keeps one while it waits for something else, such as an AI answer or a slow target.
- For an affected-row count, use `Pg::query` on the mutation. It returns the count even without `RETURNING`.
- To set a PostgreSQL session parameter on every connection, call `pg::settings` once before connecting.
- Use `pg::get().await?.into_transaction()?` if a function needs to return an owned transaction. It stays on its loop.
- When moving a database with an existing schema to mote, verify its applied files and call `pg::adopt` before `pg::migrate` to record the already-applied prefix.
- **Reads allocate nothing.** Write rows straight into `Ctx::out` with `write_json`. No intermediate structs, vectors or strings on a read path.
- Request logs include the path without the query by default, including in v0.3.2. For reset or invite links with a secret in the path, call `log::paths` before serving to log a route name such as `/reset/:token` or `/invite/:token`, or omit the path. Use a URL fragment or request body for the secret where possible.
- Use `c.quiet()` for a routine high-volume reply such as a health check. It still logs errors.
- Use `rt::stop()` from a running loop when the app needs to shut down its whole runtime group.
- **Never lose accepted work.** Whatever must happen after the reply goes into `mote_pg::jobs` in the same transaction as the write, not into `rt::spawn`. Jobs can run twice, so make their effect safe to repeat.
- **Bound everything**: page sizes, body sizes, retries, time spent waiting for others.
- `client::dial` tries the resolved addresses in order. Put `rt::timeout` around the whole call to bound DNS and the reply as well as connection attempts.
- **Dependencies**: none by default. Before you add a crate, check `cargo tree` and the build time, and give the reason in the commit. Never add an async runtime, serde, or an ORM.
- **No `unsafe` in an app.** If the engine lacks something or has a fault, report it for the mote repository instead of working around it.

## Frontend

Design and prototype directly on the real page with the app's dev server and invented data, never in a separate copy to port later. For live editing read `mote docs page` and use `mote ui save` to queue typed edits separately from conditional suggestions. Run `mote t` for state and API tests and `mote ui test [filter]` for browser behavior.

The UI is a full React app: TanStack Router and Query, Tailwind, Vite, Bun, with shadcn/ui when you need components. Use the `build-react-stack` skill for it; its layout is the one `mote new` creates, and its backend section is replaced by this skill. React runs in the browser, so a rich UI costs the server no memory: put interaction there and keep the API plain JSON plus one event stream that says what changed.

## Deploy

Read [references/deploy.md](references/deploy.md) before the first release or a change to the server.
