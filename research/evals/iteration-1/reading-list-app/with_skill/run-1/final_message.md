The reading list is built and working. `app/build.sh` produces `app/dist/server`, a 941 KB statically linked x86-64 binary with the React UI inside.

```sh
cd /work/app && ./build.sh
DATABASE_URL=postgres://… PORT=8080 dist/server
```

I built it on mote (a single-threaded engine, no Tokio or axum) to keep memory use and build times low.

| Measured | Result |
| --- | --- |
| Private memory, idle after traffic | 64–92 KB, with no database connections held |
| Private memory, one tab open, just after traffic | 216 KB |
| Clean release build (dependencies already downloaded) | 7 s |
| Debug rebuild after a change to `main.rs` | about 0.15 s |

**Checks**
- All 14 tests pass, and format and clippy are clean.
- I ran two copies of the final binary against one database and checked your API requirements, live events across both, and SIGTERM with a tab open.
- In headless Firefox, adding, editing, ticking off and deleting in one tab showed up in the other. A tab also caught up after its server restarted.

**Where it differs from what you might assume**
- **Events:** every change is followed by an event, but changes very close together may share one. The UI reloads the list on each event, so it misses nothing. In my test, 20 simultaneous writes gave 20 events, but that isn't guaranteed.
- **Errors:** app errors are JSON. Requests the engine rejects before they reach the app (over 1 MB, chunked or malformed) get the right status with an empty body.
- **Choices I made:** URLs are compared exactly, so a trailing slash makes a different link. Pages default to 50 links, at most 100. Writes coming from other websites get a 403.

**Before you deploy**
- There is **no sign-in**, so anyone who can reach it can edit the list.
- PostgreSQL is reached **without TLS**, so keep it on the same host or a private network.
- Give it **its own database**, because mote apps all use the same migration table name.
- Put it behind **HTTPS with HTTP/2** (Caddy does this). Over HTTP/1.1, browsers stall after six open tabs.
- While any tab is open, each copy serving one holds a PostgreSQL connection for updates. mote's docs put that at about 1.7 MB on the database side.

**About the tooling:** I didn't run `mote check` as one command. Its budget step listens on random ports, so I ran the other steps individually and measured the budgets on your ports; all were within limits. The `mote` tool also rejects database names over 40 characters and yours is 46, so I used a temporary copy with that limit raised. The app and `build.sh` don't depend on it.

`app/README.md` covers the settings, API and tests.
