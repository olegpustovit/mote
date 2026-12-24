# The `mote` command

```sh
cargo install --git https://github.com/olegpustovit/mote mote-cli
```

It is installed once. No app depends on it, so it is never part of an app's build. Cargo applies this workspace's fat-LTO release profile to it, which the tool does not need; to install about three times faster, add `--config 'profile.release.lto=false' --config 'profile.release.codegen-units=16'`.

| Command | Does | Also needs |
| --- | --- | --- |
| `mote new <name> [--path <checkout>] [--no-ui]` | writes a new app | bun for the UI (otherwise a placeholder page) |
| `mote sql [--check]` | generates `src/db.rs`; `--check` fails when it is stale | PostgreSQL (tested on 18), rustfmt |
| `mote t [cargo args] [filter]` | runs tests | |
| `mote ui` | builds `ui/`, writes `web/` and `src/ui.rs` | bun, rustfmt |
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

**Errors** name the file, line and column the server pointed at, with its hint.

**Scratch database.** Each run creates `<database>_sql_<pid>` and drops it. If a run is interrupted, the next one drops what it left; it can tell a live run's database by an advisory lock.

**NULL.** A column is not `Option` only when it is a plain table column declared `NOT NULL` that no outer join or grouping set can null out (read from `EXPLAIN` of the prepared statement). Everything computed is `Option`; write `AS "n!"` for `count(*) AS "n!"`, or `AS "n?"` to force the other way. A NULL where the generated code expects a value is a query error, not a default.

## Live updates in a new app

A write calls `tx.notify(CHANGES, "")` in the transaction that makes it. Each copy of the app holds one `mote_pg::Listener` connection (beside its pool) and forwards what it hears to the pages connected to it as server-sent events, also after it had to reconnect. So copies sharing a database stay in step.

## Settings: `mote::conf`

```rust
let settings = conf::load("APP_", |env| Settings {
    database: env.secret("DATABASE_URL"),           // required, never printed
    listen: env.text_or("LISTEN", "127.0.0.1:8080"),
    db_max: env.parse_or("DB_MAX", 2),
})?;                                                 // one error listing every problem
```

Also `text`, `opt`, `secret_opt`, `parse` and `fail` (for checks of your own). Empty counts as unset. Strings are `&'static str`; nothing is allocated after startup. `load_from` reads from any source, for tests.

## How `mote build` cross-compiles

With the musl target installed (`rustup target add aarch64-unknown-linux-musl`) it is plain cargo, linked with rustc's own `rust-lld` when the architecture differs. Crates with C code (`ring`, through `mote-tls`) then also need a C cross compiler, set with `CC_aarch64_unknown_linux_musl`.

Without it, the same build runs in a podman container (image `localhost/mote-builder`, made once) with both targets, clang and musl headers. The host runs `cargo fetch` with your credentials; the container mounts the downloaded crates and runs offline. Its output is in `target/mote-musl/`. The image keeps the Rust version it was made with: `podman rmi` it to get a newer one.
