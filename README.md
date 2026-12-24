# mote

A tiny async engine for Rust web apps on small machines: one thread, one epoll loop, no Tokio.

An app is one static binary with its React bundle inside. It talks to PostgreSQL, streams server-sent events, relays AI answers and serves MCP.

**Status:** experimental. The network code has not been fuzzed or reviewed by others. Run it behind a reverse proxy. Linux only.

## Crates

An app depends only on what it uses.

| Crate | Contents |
| --- | --- |
| `mote` | runtime, HTTP/1.1 server and streaming client, JSON, logging |
| `mote-pg` | PostgreSQL client, small pool, migrations |
| `mote-tls` | TLS for outgoing calls (rustls); the only heavy dependency |

```toml
[dependencies]
mote = { git = "https://github.com/olegpustovit/mote", tag = "v0.1.0" }
mote-pg = { git = "https://github.com/olegpustovit/mote", tag = "v0.1.0" }
```

See [apps/notes](apps/notes) for a complete app and [bench](bench) for how size and speed are measured.
