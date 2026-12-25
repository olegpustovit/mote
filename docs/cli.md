# mote-cli: the `mote` command

```sh
cargo install --git https://github.com/olegpustovit/mote mote-cli
```

It is installed once. No app depends on it, so it is never part of an app's build. Cargo applies this workspace's fat-LTO release profile to it, which the tool does not need; to install about three times faster, add `--config 'profile.release.lto=false' --config 'profile.release.codegen-units=16'`.

| Command | Does | Also needs |
| --- | --- | --- |
| `mote new <name> [--path <checkout>] [--no-ui]` | writes a new app | bun for the UI (otherwise a placeholder page) |
| `mote sql [--check]` | generates `src/db.rs`; `--check` fails when it is stale | PostgreSQL (tested on 18), rustfmt |
| `mote dev [vite options]` | runs the app and Vite, rebuilding on change | PostgreSQL, bun |
| `mote t [cargo args] [filter]` | runs tests, killing any case over 2 s | PostgreSQL if they use it |
| `mote ui` | builds `ui/`, writes `web/` and `src/ui.rs` | bun, rustfmt |
| `mote docs [page]` | lists these pages, or prints one | |
| `mote help`, `mote --version` | | |
| `mote build [--target aarch64\|x86_64] [-- cargo args]` | a static binary in `dist/` | the musl target, or podman |
| `mote check` | format, clippy, `sql --check`, tests, budgets | all of the above but bun |

A new app depends on the repository by the tag that matches the CLI's version. `--path` points it at a local checkout instead. While the repository is private, cargo needs your git credentials: put `[net] git-fetch-with-cli = true` in `~/.cargo/config.toml`.

## mote.toml

Read from the app's root by every command: flat `key = value` lines.

| Key | Meaning |
| --- | --- |
| `name` | the package and binary name |
| `database` | used when `APP_DATABASE_URL` is unset |
| `target` | what `mote build` builds without `--target`; otherwise the host's architecture |
| `read_path` | a GET that reads the database, used by the budgets |
| `idle_memory_kb` | private dirty memory of the release binary after traffic, once quiet (at most 12 s) |
| `allocs_per_read` | heap allocations per request to `read_path`, measured on a debug build with `--features count` |
| `binary_kb` | size of the static release binary for the host's architecture |
| `rebuild_ms` | best of three `cargo build`s after touching `src/main.rs` |

A budget that is left out is not measured. `idle_memory_kb` is one process's own memory; `bench/density.sh` in this repository measures the other thing, a cgroup of many apps including kernel memory.

## mote dev

The app on `APP_LISTEN` (127.0.0.1:8080) and Vite beside it; open Vite's address. Vite proxies `/api` and `/mcp` to the app, live-update streams included.

- A change under `ui/` shows at once (Vite's hot reload).
- A change to `src/`, `Cargo.toml` or `build.rs` rebuilds and restarts the app; a change to `src/sql/` or `migrations/` runs `mote sql` first. When that fails, the running app stays.
- One Ctrl-C stops both and everything they started. Source files are polled ten times a second.

## The UI in the binary

`mote ui` runs `bun run build` in `ui/`, then stores each text asset as brotli and as gzip in `web/` and writes `src/ui.rs`, which embeds them. Both are committed, so building the app needs no bun.

- A client that names brotli gets brotli, any other gets gzip. `index.html` is sent as it is.
- Files under `/assets/` are cached for good (their names hold a hash); the rest is `no-cache`.
- A missing `/assets/` file and an unknown `/api/` path are 404. Every other GET is `index.html`, so deep links and reloads work.
- An open tab that asks for a chunk the last deploy removed reloads itself once.

A new app's frontend is React with React Compiler, TanStack Router (file routes, one chunk each) and Query, Tailwind v4, Vite and Bun: the layout of the `build-react-stack` skill. Its `bun run build` fails above 170 KB of compressed JavaScript on the first page, 30 KB of CSS or 100 KB for a lazy chunk. For shadcn/ui run `bunx --bun shadcn@latest init -t vite -b base -p nova` in `ui/` once, then `bunx --bun shadcn@latest add <name>`.

## SQL

Each `src/sql/<module>.sql` becomes `db::<module>`. A query starts at a header:

```sql
-- name: search(text, before?) -> Item
SELECT id, title FROM items WHERE title ILIKE $1 AND ($2::bigint IS NULL OR id < $2) ORDER BY id DESC LIMIT 20;
```

- Names in parentheses are the function's arguments, in the order of `$1`, `$2`, … . `name?` takes an `Option`.
- `-> Item` names the row struct; queries with the same columns may share it. Without it the struct is named after the query.
- A query with columns is `async fn(db, args…, row: impl FnMut(Row)) -> Result<u32, Error>`; without columns it is `-> Result<(), Error>`. To learn whether an `UPDATE` or `DELETE` matched, add `RETURNING`.
- Every row struct has `write_json(&self, out: &mut Vec<u8>)`, keyed by column name.
- `db.rs` also holds `MIGRATIONS`, every `migrations/NNNN_name.sql` in order, for `mote_pg::migrate`.

**Result types.** `bool`, `int2`, `int4`, `int8`, `float4`, `float8`, `text`, `varchar`, `bpchar`, `name`, enums, `citext`, `bytea`, `uuid`, `json`, `jsonb`, `date`, `timestamptz`, `numeric` (a `String`, and a string in JSON, so no digit is lost) and domains over them. Anything else is an error that asks for a cast: `interval::text`, `to_jsonb(tags)`.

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
```

**Errors** name the file, line and column the server pointed at, with its hint.

**Scratch database.** Each run creates `<database>_sql_<pid>` and drops it. An interrupted run (Ctrl-C) leaves it, and the next run drops it; an advisory lock marks the database of a run that is still going.

**NULL.** A column is not `Option` only when it is a plain table column declared `NOT NULL` that no outer join or grouping set can null out (read from `EXPLAIN` of the prepared statement). Everything computed is `Option`; write `AS "n!"` for `count(*) AS "n!"`, or `AS "n?"` to force the other way. A NULL where the generated code expects a value is a query error, not a default.

## Live updates in a new app

A write calls `tx.notify(CHANGES, "")` in the transaction that makes it. Each copy of the app has a [`mote_pg::Feed`](mote-pg.md): while pages are connected it holds one listening connection (beside its pool) and sends each page a server-sent event once it listens, after every write and after a reconnect. So copies sharing a database stay in step, and an app nobody looks at holds no connection.

## Settings in a new app

`APP_DATABASE_URL` (required), `APP_LISTEN` (127.0.0.1:8080), `APP_DB_MAX` (2), `APP_DB_IDLE_SECS` (10; `0` or `keep` keeps connections open), read once through [`mote::conf`](mote.md).

## How `mote build` cross-compiles

With the musl target installed (`rustup target add aarch64-unknown-linux-musl`) it is plain cargo, linked with rustc's own `rust-lld` when the architecture differs. Crates with C code (`ring`, through `mote-tls`) then also need a C cross compiler, set with `CC_aarch64_unknown_linux_musl`.

Without it, the same build runs in a podman container (image `localhost/mote-builder`, made once) with both targets, clang and musl headers. The host runs `cargo fetch` with your credentials; the container mounts the downloaded crates and runs offline. Its output is in `target/mote-musl/`. The image keeps the Rust version it was made with: `podman rmi` it to get a newer one.
