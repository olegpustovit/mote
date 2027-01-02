# mote-cli: the `mote` command

```sh
cargo install --git https://github.com/olegpustovit/mote mote-cli
```

## Start and change an app

- Run `mote new myapp` for React or `mote new myapp --no-ui` for plain HTML and JavaScript. Both serve a page from the binary. Name the resource with `--resource reports` or omit it with `--resource none`. Hyphens stay in URLs and JSON keys and become underscores in Rust and SQL.
- Follow `AGENTS.md` to the files for your edit. Change `web/index.html` in a plain app or `ui/src/routes/` in React. Run `mote ui` after React edits to regenerate embedded assets.
- Set `APP_DATABASE_URL` or use the local database in `mote.toml`. Run `./build.sh` for a static binary for this host and `./start.sh` to run it. `APP_LISTEN` sets the full address. With only `PORT`, the starter binds `127.0.0.1`. The default is 8080. `mote dev` rebuilds on edits, including plain HTML, and starts Vite only for React.
- Add queries in `src/sql/<module>.sql` and run `mote sql`. It generates typed functions in `src/db.rs`. Commit that file and change it through SQL. Header parameters follow the order of placeholders. For example, `-- name: find(id) -> Record` with `$1`. Add `?` to a parameter name to accept an `Option`.
- Run `mote t [filter]`. It gives each case two seconds. Use `mote::test::address()` for HTTP test listeners and `mote_pg::test::run` for a fresh database schema. Then run `mote check` for formatting, Clippy, generated SQL, tests and budgets.

## Safe releases and measurements

Keep secrets in the environment. Never edit a deployed migration; only its comments may change, with a `-- mote:replaces` line (`mote docs mote-pg`). Add `-- mote:rollback-safe` only if the previous release can still use the schema and data. For a release with migrations, run `mote check --previous <deployed commit>`. Verify data changes and any SQL outside `src/sql` yourself. An unchanged deployed file with a wrong mark produces a note, but the old binary still obeys the mark. Do not roll back past it unless you know that works.

`mote check` gives the app `APP_DATABASE_URL` and `DATABASE_URL`, plus `APP_LISTEN` and `PORT`. Bind the full address when supplied since the loopback IP can vary. For a custom bind variable, use `check_env.APP_BIND = "{listen}"`. Read `mote docs cli check` for the budget endpoints and a startup example. Read `mote docs cli sql` for query types and compatibility checks.

<!-- section: settings | Find the app settings and budget keys. -->
## Commands and mote.toml

It is installed once. No app depends on it, so it is never part of an app's build.

| Command | Does | Also needs |
| --- | --- | --- |
| `mote new <name> [--path <checkout>] [--no-ui] [--resource <slug>]` | writes a new app | rustfmt for a custom resource, Bun for React |
| `mote sql [--check [--previous <commit>]]` | generates `src/db.rs`; `--check` fails when it is stale or the [mark of a migration](#sql) that is not deployed is wrong | PostgreSQL (tested on 18), rustfmt |
| `mote dev [vite options]` | rebuilds and restarts the app on edits, with Vite for React | PostgreSQL, Bun for React |
| `mote ui save` | prints the optional [editor save queue](page.md#save-as-you-type) | |
| `mote ui test [filter]` | runs matching [browser suites](page.md#which-test-to-run) | bun and the app's browser harness |
| `mote t [cargo args] [filter]` | runs tests, killing any case over 2 s | PostgreSQL if they use it |
| `mote ui [--dist <directory>]` | builds `ui/` by default, or embeds prebuilt files; writes `web/` and `src/ui.rs` | bun (default) or node (`--dist`), rustfmt |
| `mote docs [page [section\|all]]` | lists short page sizes, prints a short guide, or expands it | |
| `mote docs api [crate]` | every public signature of the engine's crates with its doc comment, from the sources this `mote` was built from | |
| `mote help`, `mote <command> --help`, `mote --version` | | |
| `mote build [--target aarch64\|x86_64] [--shipping] [--local\|--podman] [-- cargo args]` | a static binary in `dist/` | the musl target (and for TLS a C compiler), or podman |
| `mote check [--previous <commit>]` | format, clippy, `sql --check`, tests, budgets | all of the above but bun |

A new app depends on the repository by the tag that matches the CLI's version. `--path` points it at a local checkout instead.

Read from the app's root by every command: flat `key = value` lines.

| Key | Meaning |
| --- | --- |
| `name` | the package and binary name |
| `database` | used when `APP_DATABASE_URL` is unset; `check`, `t`, `dev` and `sql` create it if it is missing (up to 63 bytes, needs `CREATEDB`) |
| `target` | what `mote build` builds without `--target`; otherwise the host's architecture. A new app says `aarch64`: `--target x86_64` builds for an x86 machine |
| `read_path` | a GET that reads the database, used by the budgets |
| `idle_memory_kb` | memory the release binary has written and still holds after traffic, once quiet (at most 12 s): `Anonymous` in `/proc/<pid>/smaps_rollup`, its stacks, heap and written data |
| `allocs_per_read` | heap allocations per request to `read_path`, measured on a debug build with `--features count` |
| `binary_kb` | size of the static release binary for the host's architecture |
| `rebuild_ms` | best of three dev builds after touching `src/main.rs` |

A budget that is left out is not measured. `idle_memory_kb` is one process's own memory, about 50 to 70 KB in a new app. It leaves out the pages of the binary itself (about 0.9 MB for a new app), which are resident on top, can be read from the file again and are shared by copies of the same file. `Private_Dirty` is not used, because it includes those pages when the file is on a RAM disk. `bench/density.sh` in this repository measures the other thing, a cgroup of many apps including kernel memory.

<!-- section: tests | Filter, isolate and run slow cases. -->
## mote t

`mote t [cargo arguments] [filter]` builds the tests once, then runs every case (unit tests and `tests/`) as its own process, killed after 2 s; the whole run is stopped at 60 s. It prints the output of what failed and the slowest five, and appends to `target/t-times.tsv`. In an app, local development test links can use the same optional lld wrapper as `mote dev`. Named profiles and release builds are unchanged. Existing custom compiler or linker settings take precedence.

- `mote t rename` runs the cases whose name contains `rename`; cargo arguments go with it: `mote t -p core --features x rename`.
- Cases run in parallel. One with a part of its name (module or function) starting `serial_` runs alone, after the others.
- As under `cargo test`, a case starts in its package's directory, with `CARGO_MANIFEST_DIR`.
- In an app it takes the database from `mote.toml` (or `APP_DATABASE_URL`), creates it, and sets `APP_DATABASE_URL` and `DATABASE_URL` to it, and `MOTE_TEST_URL` (where [`mote_pg::test`](mote-pg.md) makes a schema per test) unless that is set.
- `T_SLOW=1 mote t`: 60 s a case and 600 s in all, `#[ignore]` cases included.
- A case that starts the app: `env!("CARGO_BIN_EXE_<name>")` in `tests/`, listening on `mote::test::address()`; a new app's `tests/api.rs` does this.
- A case that starts any server takes its address from `mote::test::address()`. A free port that is let go and bound later can be taken in between, and then a test talks to another test's server.

<!-- section: check | Make the app listen where check expects and understand each budget. -->
## mote check

In order, stopping at the first failure: `cargo fmt --check`, `cargo clippy --all-targets -- -W clippy::large_futures -D warnings` ([why](mote.md#rules); the app's `clippy.toml` sets the size, 4 KB in a new app and 16 KB without the file), `mote sql --check`, `mote t`, then the budgets in `mote.toml`. `mote check --previous <commit that is deployed>` passes that on to [`mote sql`](#sql), for a release with migrations. What the budgets need of the app:

- `binary_kb`, `idle_memory_kb`: the binary is built as `mote build` does, for this machine.
- `idle_memory_kb`: that binary is started at an address from `mote::test::address()` and asked 20 times each for `/healthz`, `/` and `read_path` over one connection, so all three must answer 200 with a `content-length`, without sign-in.
- `allocs_per_read`: a debug build with `--features count` (`count = ["mote/count"]` in `[features]`), and a route `GET /debug/allocs` under that feature that answers with `mote::count::allocations()` as a number.
- `rebuild_ms`: a dev build after touching `src/main.rs`. When the optional local lld path is available, check prints the stock and lld-with-fallback times and uses the latter for the development budget. Production builds are not measured here; new starters keep their 1,000 ms dev budget.

The app is started with `APP_DATABASE_URL` and `DATABASE_URL` set to the development database, `APP_LISTEN` to the full loopback address (which can use another `127.x.x.x` host) and `PORT` to the port. Its log is `target/mote-check.log`. To pass arguments and non-secret settings, add `check_args = ["--label", "two words"]` and `check_env.MODE = "test"` to `mote.toml`. In `check_env` values, `{port}` expands to the chosen port and `{listen}` to the full listening address. Other braces are kept as written. For an app that reads its own bind variable, use `check_env.APP_BIND = "{listen}"`. With these settings the rebuilt binary is also checked on `/healthz` outside the timer. Put secrets in the environment.

Bind the full address if supplied. If only `PORT` is set, the example binds `127.0.0.1`. To reach the app from outside its container, deliberately set a full address such as `APP_LISTEN=0.0.0.0:8080`. With `check_env.APP_BIND = "{listen}"` in `mote.toml`, the same code accepts the custom variable. `APP_LISTEN` and `PORT` are set by the CLI after custom entries in `check_env`, so use a separate key for an app-specific option. The allocation probe uses the selected address too.

<!-- file: examples/check_address.rs -->
```rust
//! Choose the full address first. PORT by itself has no host.
use std::{io, net::{Ipv4Addr, SocketAddr, TcpListener}};

fn address(value: impl Fn(&str) -> Option<String>) -> io::Result<SocketAddr> {
    let invalid = |e| io::Error::new(io::ErrorKind::InvalidInput, e);
    if let Some(full) = value("APP_BIND").or_else(|| value("APP_LISTEN")) {
        return full.parse().map_err(invalid);
    }
    if let Some(port) = value("PORT") {
        let port = port.parse::<u16>().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        return Ok((Ipv4Addr::LOCALHOST, port).into());
    }
    Ok((Ipv4Addr::LOCALHOST, 8080).into())
}

pub fn bind() -> io::Result<TcpListener> {
    TcpListener::bind(address(|name| std::env::var(name).ok())?)
}

#[test]
fn respects_custom_and_standard_addresses() {
    let at = mote::test::address();
    let settings = |name: &str| match name {
        "APP_BIND" => Some(at.to_string()), // check_env.APP_BIND = "{listen}"
        "APP_LISTEN" => Some("127.0.0.1:8080".into()),
        "PORT" => Some(at.port().to_string()),
        _ => None,
    };
    assert_eq!(address(settings).unwrap(), at);
    assert_eq!(address(|name| (name != "APP_BIND").then(|| settings(name)).flatten()).unwrap().port(), 8080);
    assert_eq!(address(|name| (name == "PORT").then(|| at.port().to_string())).unwrap(), (Ipv4Addr::LOCALHOST, at.port()).into());
    assert!(address(|name| (name == "APP_LISTEN").then(|| "0.0.0.0:8080".into())).unwrap().ip().is_unspecified());
    assert!(address(|_| Some("wrong address".into())).is_err());
}
```

<!-- section: dev | Rebuild on edits, with Vite for React. -->
## mote dev

Open the app at `APP_LISTEN`, or at `127.0.0.1:$PORT` (port 8080 by default). A React app also starts Vite. Open its address for hot reload and its proxy to `/api` and `/mcp`, including live updates.

- A React app shows a change under `ui/` at once (Vite's hot reload).
- Rust, `Cargo.toml` and `build.rs` edits rebuild with the dev profile and restart. Changes to `src/sql/` or `migrations/` run `mote sql` first. The running app stays if a build or SQL generation fails.
- With no `ui/package.json`, no Bun is needed. Editing `web/index.html` rebuilds and restarts the plain app. Reload the page to see it.
- One Ctrl-C stops the app and Vite, if started.
- Linux directory notifications wake the source scan. It also checks every two seconds for changes without notifications and falls back to checking every 100 ms if it cannot watch the directories.
- Dev builds use LLD when available and keep any linker configured in Cargo. The app can reuse the same build artifacts with plain Cargo.

<!-- section: ui | Build, embed and cache the frontend. -->
## The UI in the binary

`mote ui` runs `bun run build` in `ui/`. To use another frontend workflow, build it separately and run `mote ui --dist ../frontend/dist` from the server project. Both write `web/` and generated `src/ui.rs`; commit those outputs so building Rust does not need JavaScript tooling.

Text files (including `index.html`) get Brotli and gzip, and files outside `/assets/` also have an uncompressed fallback. Bundled text under `/assets/` is not duplicated as plain bytes: a client that names no stored encoding gets gzip. Each representation has its own ETag, and matching GET or HEAD requests can receive 304. As before, only put content-addressed asset names under `/assets/` (they're marked immutable).

Generated `ui::serve(r)` has the standard file, 404 under `/assets/`, and app-page behavior. Apps that need their own policy can set headers with `Ctx::header`, then try `ui::serve_file(r) -> Option<Reply>`; on a miss, return your own 404 for a reserved path or use `ui::serve_index(r) -> Reply` for an app route.

- A client that names brotli gets brotli, any other gets gzip. `index.html` is sent as it is.
- Files under `/assets/` are cached for good (their names hold a hash); the rest is `no-cache`.
- A missing `/assets/` file and an unknown `/api/` path are 404. Every other GET is `index.html`, so deep links and reloads work.
- An open tab that asks for a chunk the last deploy removed reloads itself once.

The React starter uses React Compiler, TanStack Router and Query, Tailwind v4, Vite and Bun. Keep one file and chunk per route in `ui/src/routes/`. The router plugin writes `routeTree.gen.ts`. Commit it and leave changes to the plugin.

- Fetch in the route `loader` through `queryOptions` and read with `useSuspenseQuery`. Validate filters, sorting and paging in search params with `zod/mini` to keep the first page small.
- `bun run build` fails above 170 KB gzipped JS or 30 KB gzipped CSS on the first page, or 100 KB gzipped for one lazy JS chunk. Split heavy components with `React.lazy` before raising a limit.
- For shadcn/ui, run `bunx --bun shadcn@latest init -t vite -b base -p nova` in `ui/`, then `bunx --bun shadcn@latest add <name>`. The starter preinstalls no components.
- Run `bun run lint` and `bun run typecheck`. See `mote docs page tests` for browser tests.

<!-- section: sql | Generate queries, choose Rust types and verify rolling back a migration. -->
## SQL

Each `src/sql/<module>.sql` becomes `db::<module>`. A query starts at a header:

```sql
-- name: search(text, before?) -> Item
SELECT id, title FROM items WHERE title ILIKE $1 AND ($2::bigint IS NULL OR id < $2) ORDER BY id DESC LIMIT 20;
```

- Names in parentheses are the function's arguments, in the order of `$1`, `$2`, … . `name?` takes an `Option`.
- `-> Item` names the row struct; queries with the same columns may share it. Without it the struct is named after the query.
- A query with columns is `async fn(db, args…, row: impl FnMut(Row)) -> Result<u32, Error>`; without columns it is `-> Result<(), Error>`. To learn whether an `UPDATE` or `DELETE` matched, add `RETURNING`.
- For a statement without result rows, add `-> pipe` to also generate `name_pipe(&mut pipe, args…)`. Queue it before `Pipe::run` or inside `tx.commit_with(|p| name_pipe(p, args…))`.
- Every row struct has `write_json(&self, out: &mut Vec<u8>)`, keyed by column name.
- `db.rs` also holds `MIGRATIONS`, every `migrations/NNNN_name.sql` in order, for `mote_pg::migrate`.

**Result types.** `bool`, `int2`, `int4`, `int8`, `float4`, `float8`, `text`, `varchar`, `bpchar`, `name`, enums, `citext`, `bytea`, `uuid`, `json`, `jsonb`, `date` (`db::Date`, days since 2000-01-01), `timestamptz`, `numeric` (a `String`, and a string in JSON, so no digit is lost) and domains over them. Anything else is an error that asks for a cast: `interval::text`, `to_jsonb(tags)`. `text[]` reads as `Vec<String>` (or `Option<Vec<String>>` for a nullable column). A NULL element is a query error. `Timestamp` supports debug formatting and total ordering.

**Argument types** follow `mote_pg::Param`: `&str`, `i16`, `i32`, `i64`, `f32`, `f64`, `bool`, `&[u8]`, `Timestamp`, `Date`, `Uuid` (`Uuid::parse`), `numeric` and `jsonb` as `&str`, `&[&str]`, `&[i64]`. `Param` has no variant for the rest, so `mote sql` writes `$n::text::type` into the statement it generates: enums, `json` and the others are `&str` in PostgreSQL's text form. Every statement with arguments is prepared with exactly these types while generating, so a mismatch fails there.

**Example.** The migration and queries below, and code that calls what was generated from them:

<!-- file: examples/app/migrations/0001_init.sql -->
```sql
CREATE TABLE notes (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    title text NOT NULL CONSTRAINT notes_title_key UNIQUE,
    body text,
    created_at timestamptz NOT NULL DEFAULT now()
);
```

<!-- file: examples/app/src/sql/notes.sql -->
```sql
-- name: add(title, body?) -> Id
INSERT INTO notes (title, body) VALUES ($1, $2) RETURNING id;

-- name: page(below?, limit) -> Note
SELECT id, title, body, created_at FROM notes
WHERE $1::bigint IS NULL OR id < $1
ORDER BY id DESC LIMIT $2;

-- name: store(title, body?) -> pipe
INSERT INTO notes (title, body) VALUES ($1, $2);
```

<!-- file: examples/cli.rs -->
```rust
//! Calling what `mote sql` generated from `app/src/sql/notes.sql`.
#[path = "app/src/db.rs"]
mod db;

use db::notes;
use mote_pg::{self as pg, Error};

/// Adds a note, then answers with the newest ones as a JSON array.
async fn add_and_list(title: &str) -> Result<Vec<u8>, Error> {
    let mut conn = pg::get().await?;
    let mut id = 0;
    notes::add(&mut conn, title, None, |row| id = row.id).await?;
    let mut out = b"[".to_vec();
    notes::page(&mut conn, None, 20, |row| {
        if out.len() > 1 {
            out.push(b',');
        }
        row.write_json(&mut out);
    })
    .await?;
    out.push(b']');
    Ok(out)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, db::MIGRATIONS).await?;
        let json = String::from_utf8(add_and_list("first").await?).unwrap();
        assert!(json.starts_with(r#"[{"id":1,"title":"first","body":null,"created_at":""#), "{json}");
        Ok(())
    });
}

#[test]
fn timestamps_are_ordered() {
    fn ordered<T: Copy + Ord + std::fmt::Debug>(early: T, late: T) {
        assert_eq!(early, early);
        assert!(early < late);
        assert_eq!(late.cmp(&early), std::cmp::Ordering::Greater);
    }
    ordered(db::Timestamp(-1), db::Timestamp(0));
}
```

**Errors** name the file, line and column the server pointed at, with its hint.

**Scratch database.** Each run creates `<database>_sql_<pid>` (a long database name is shortened) and drops it, which needs `CREATEDB`. An interrupted run (Ctrl-C) leaves it, and the next run drops it; an advisory lock marks the database of a run that is still going.

**Rollback marks.** A migration that starts with `-- mote:rollback-safe` lets the build from before it start on the new schema ([`mote_pg::migrate`](mote-pg.md)). `mote sql` tests that promise in the scratch database, for each marked migration except the first:

1. It compares the catalog before and after. Nothing that was there may be dropped, renamed or changed (an index that is not unique may come and go). Nothing new may refuse what the old build does to an old table or domain: a `NOT NULL` column without a default; a unique index, unless all its columns are new and NULL when left out; a check or foreign key over an old column; a trigger, policy or domain constraint; a foreign key that keeps a row of an old table from being deleted (give it `ON DELETE CASCADE` or `SET NULL`). Plain `mote sql` prints what it finds and still writes `db.rs`; `--check` fails.
2. With `--check`, it takes the previous release's `src/sql` and `migrations/` from git and prepares those queries on the old schema and again on the new one. Each must still prepare, with the same parameter types and the same columns, new ones only at the end: rows are read by position.

Name the previous release with `--previous <commit that is deployed>`. Without it, it is `HEAD` while the newest migration is not committed, and otherwise the commit before the one that added that migration. That is a guess: a release of several commits needs `--previous`. A shallow clone may lack the history.

**A deployed migration** can change only in comments and blank lines. `--check` compares each file with the previous release's and passes an edit only if the SQL is the same without them, the file lists the checksum of the old text in a [`-- mote:replaces` line](mote-pg.md#changing-the-comments-of-an-applied-file), keeps the lines the old text had, and has the same rollback mark. A change of SQL fails with or without the line, as a new database would differ from one that ran the old text. What stands inside a quoted function or `DO` body is SQL, comments and all.

For the same reason a wrong or misplaced mark in a file that the previous release has, unchanged, is printed as a note and does not fail `--check`. Name that release with `mote check --previous <commit that is deployed>`, or `mote sql --check --previous <commit>`. Without the option it is the guess above: every migration before the newest counts as deployed, and the newest does not once it is committed. So a wrong mark that is committed past the failing check is only a note after the next migration: mend it while the check fails. A migration that the previous release does not have still fails, and so does a file that was changed in any other way. The mark of a note is still obeyed when the app runs: a build from before that migration starts, so roll back that far only if you know it works.

What it cannot see: rows a migration changes (`UPDATE`, `DELETE`, a backfill) or that the new build writes and the old one misreads, such as a new enum value; a default of a new column that its own check refuses; privileges and settings; SQL that is not in `src/sql` (built in code, or run by a library), which only the first test covers; and releases before the previous one. When in doubt, leave the mark out.

**NULL.** A column is not `Option` only when it is a plain table column declared `NOT NULL` that no outer join or grouping set can null out (read from `EXPLAIN` of the prepared statement). Everything computed is `Option`; write `AS "n!"` for `count(*) AS "n!"`, or `AS "n?"` to force the other way. A NULL where the generated code expects a value is a query error, not a default.

<!-- section: starter | Follow the generated live updates and environment settings. -->
## A local database

Point `APP_DATABASE_URL` at a PostgreSQL server you can use. If you have none, one local option is `podman run --name mote-db -d -e POSTGRES_PASSWORD=postgres -p 127.0.0.1:5432:5432 docker.io/library/postgres:18-alpine`. This creates a development server bound to loopback. Run `mote t` or `mote check` to make the app database on that server. Reuse the server for other starter apps.

## Live updates in a new app

End each sample write with `finish(tx, done)`. It calls `tx.notify(CHANGES, "")` when rows changed, then commits. Each loop of the app has a [`mote_pg::Feed`](mote-pg.md): while pages are connected it holds one listening connection (beside its pool) and sends each page a server-sent event when it starts listening, after changes and after a reconnect. So copies sharing a database stay in step, and an app nobody looks at holds no connection.

## Settings in a new app

`APP_DATABASE_URL` (required by the binary), `APP_LISTEN` (full address, overrides loopback with `PORT` or port 8080), `APP_DB_MAX` (2 for the whole process), `APP_DB_IDLE_SECS` (10; `0` or `keep` keeps connections open), read once through [`mote::conf`](mote.md).

Keep credentials in `conf::Secret` and out of logs. The `APP_` prefix is the app's choice: `conf::load("", ..)` reads `DATABASE_URL` and `PORT` as they are, for a host that sets those. `mote check` and `mote dev` start the app with both spellings, `APP_DATABASE_URL` and `DATABASE_URL`, `APP_LISTEN` and `PORT`. To point them at another database, set `APP_DATABASE_URL`; a `DATABASE_URL` in your shell is replaced.

<!-- section: build | Build a static musl binary with Cargo or the Podman builder. -->
## mote build

One static musl binary, `dist/<name>-<arch>`, for `--target`, else `target` in `mote.toml`, else this machine. The UI is already in the sources (`web/`, `src/ui.rs`), so bun is not needed. Cargo arguments go after `--`: `mote build -- --features x`. Build output is in `target/mote-musl/`.

**Load address.** A program that the kernel may load anywhere patches its tables of pointers at every start, and those pages become private memory (240 KB in a large app). `mote build` links for a fixed address instead and draws it at random for each build tree, so there is no common address for an attacker to rely on. Heap, stack and kernel mappings are still random at every start. The address is the same at each start and until `target/mote-musl` is deleted: do that now and then, and after a binary or a crash log with addresses got out. If `CARGO_TARGET_<TRIPLE>_LINKER` names your own linker, or you run cargo yourself, the linker's usual address is used. Native builds pass `-Ttext-segment`, which GNU ld knows and lld does not.

**With the local toolchain**, when the Rust target is installed (`rustup target add x86_64-unknown-linux-musl`) and, if the app has C code, there is a compiler for it. In mote that is `ring`, so apps that make HTTPS calls through `mote-tls`. The compiler is the one you name (`CC_x86_64_unknown_linux_musl` or `CC`), else `<arch>-linux-musl-gcc`, else, for this machine's own architecture, `musl-gcc`, `clang` or `gcc`. For another architecture the link uses rustc's own `rust-lld`, so an app without C code needs only the target. `musl-gcc` uses `ar` if `<arch>-linux-musl-ar` is missing.

**Otherwise in podman** (image `localhost/mote-builder`, made once) with both targets, clang and musl headers. The host runs `cargo fetch` with your credentials; the container mounts the downloaded crates and runs offline. The image keeps the Rust version it was made with: `podman rmi` it to get a newer one.

`--local` and `--podman` insist on one of the two.

By default `mote build` uses the app's Cargo `[profile.release]` as written. New apps use opt-level 2, 16 codegen units, incremental compilation and no LTO. The `mote` and `mote-pg` crates use opt-level 3 and one codegen unit. Existing apps keep their profile; to opt in, copy the release profile and both package overrides from a fresh starter's `Cargo.toml`.

Measured against the old fat-LTO default ([report](../research/bench/20261230T160728Z-28d54bb-fast-build-v05.md)), an edit reaches the first reply in 1.1 s instead of 5.0 in a new React app and 0.3 s instead of 5.0 in Notes. The file is 213 to 232 KB bigger, private memory after 1,000 requests is 108 to 172 KiB higher, and most routes need 4 to 10 % more instructions.

Use `mote build --shipping` (or `./build.sh --shipping`) for a release that should do the least work per request. It is an opt-level 3, fat-LTO build, takes 6 to 7 s after an edit and needs fewer instructions than either default on every measured route; older apps can copy the `[profile.shipping]` block and its overrides from a fresh starter.

### A build script that calls Cargo itself

On a GNU/Linux host with Cargo's default host target, plain `cargo build --release` links glibc dynamically and can use more private memory. Use the release profile and build for musl. On a clean starter the following host-target command produced a static binary with Rust's musl target and no extra C compiler or archiver. If the target is missing and Rust is managed by rustup, add it first.

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
```

For AArch64 from an x86-64 host, install the AArch64 target and direct Cargo to Rust's bundled linker.

```sh
rustup target add aarch64-unknown-linux-musl
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --target aarch64-unknown-linux-musl
```

If the system Rust has no musl target and no rustup, use `mote build --target x86_64 --podman` (or `--target aarch64`). The builder supplies both targets. It builds with its own Rust, also when the app pins another version in rust-toolchain.toml. For a build that compiles C code, use `mote build` to select the C toolchain described above. Verify the resulting ELF has no `INTERP` entry in `readelf -lW`.

An app that must link glibc should start with `GLIBC_TUNABLES=glibc.malloc.tcache_max=128` in its environment, for example in its systemd unit. mote calls `malloc_trim` when the app is idle, but glibc keeps small freed blocks in a cache for each thread, and a page with one of them is not given back. glibc reads the setting only at the start. Larger blocks then take the slower path, so measure an app that must be fast. Clear the variable for programs the app starts. Static musl builds do not need it.
