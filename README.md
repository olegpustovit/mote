# mote

Small web apps in Rust using epoll, with one loop by default and optional worker loops. An app is one static binary with its React frontend inside, about a megabyte, idle in well under one. It talks to PostgreSQL and streams live updates.

**Status:** experimental, and written by AI agents. It has been fuzzed, tested against hostile input and run under load for hours, but nobody outside the project has reviewed it, and it has served one small real app only since December 2026. Run it behind a reverse proxy that handles TLS. Linux only.

## Install

```sh
cargo install --git https://github.com/olegpustovit/mote --tag v0.7.5 mote-cli
```

You need Rust, and for a new app's frontend [bun](https://bun.sh).

## Five-minute start

```sh
mote new todo
cd todo
export APP_DATABASE_URL=postgres://localhost/todo  # use your development PostgreSQL
mote dev                    # http://localhost:5173
```

Edit `ui/src/routes/`, `src/items.rs` or `src/sql/` and watch it change. Then:

```sh
mote t       # tests, none over 2 s
mote check   # format, clippy, SQL, tests, size and memory budgets
./build.sh   # one static binary in dist/, for this host
```

Use `mote new todo --no-ui` for a plain page with live updates. Open the address printed by `./start.sh`. Run `mote docs cli starter` if you need a local PostgreSQL. The generated `AGENTS.md` explains the layout.

## With a coding agent

[`skills/build-lean-rust-stack`](skills/build-lean-rust-stack/SKILL.md) teaches an agent to build apps with mote. Copy the folder to `~/.claude/skills/` for Claude Code, or add `github.com/olegpustovit/mote/skills/build-lean-rust-stack` with [agentpack](https://github.com/olegpustovit/agentpack). How it compares with no skill is in [research/evals](research/evals).

## Crates

An app depends only on what it uses.

| Crate | Contents |
| --- | --- |
| [`mote`](docs/mote.md) | runtime, HTTP/1.1 server and streaming client, JSON, logging, settings |
| [`mote-pg`](docs/mote-pg.md) | PostgreSQL client, pool, migrations, notifications, jobs |
| [`mote-sqlite`](docs/mote-sqlite.md) | SQLite in one file, with writes in turn and no thread while idle |
| [`mote-tls`](docs/mote-tls.md) | TLS for outgoing calls (rustls); the only heavy dependency |
| [`mote-s3`](docs/mote-s3.md) | object storage over the S3 protocol, with uploads in parts |
| [`mote-mcp`](docs/mote-mcp.md) | a stateless MCP server over Streamable HTTP |
| [`mote-auth`](docs/mote-auth.md) | sign-in with OpenID Connect, sessions in PostgreSQL, cross-site refusal |
| [`mote-files`](docs/mote-files.md) | uploads to disk, forms with files, downloads |
| [`mote-cli`](docs/cli.md) | the `mote` command; installed, never a dependency |

Each linked page gives exact signatures and an example that the tests compile. [Patterns](docs/patterns.md) has complete code for what apps need again and again. `mote docs` prints the pages that match the installed version, and `mote docs api` every public signature.

## Budgets

Size, memory and speed are the point, and every change is measured against them: the table is in [AGENTS.md](AGENTS.md#budgets), the scripts in [bench](bench), the history in [research](research/milestones.md).
