# Changes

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
