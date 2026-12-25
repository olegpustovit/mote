The reading list is built and working. `app/build.sh` leaves a single static 953 KB executable at `app/dist/server`, with the UI inside.

I built it on `mote` rather than Tokio/axum, to suit your 1 GB box:

| | Measured |
| --- | --- |
| Private memory, quiet | 48 KB (about 780 KB RSS) |
| Private memory with 100 open event streams | 196 KB |
| Release build from an empty `target/`, dependencies already downloaded | 6 s |
| Debug rebuild after touching a source file | under 0.1 s |

Across forty apps, PostgreSQL will likely cost you more than the apps do: roughly 2 MB per open connection. This one closes its connections after 10 quiet seconds, but keeps listening while a tab is open.

**What I checked**
- The 14 tests pass, as do format and clippy.
- I ran two copies of the real binary on one database. Changes made on either reached both, and SIGTERM stopped it cleanly.
- In headless Firefox, with 8 tabs on one copy and 2 on the other, adding, editing, marking read and deleting showed up everywhere without reloading. Tabs also caught up after both copies restarted.
- `mote check` picks a random port to measure memory and allocations, so I ran it without those two budgets and measured them myself on port 9719. Both are within budget.

**Choices you might change**
- **No sign-in.** Anyone who can reach it can edit the list, so control access at your proxy.
- **Events:** each one means "read the list again". 60 concurrent writes gave 60 events, but changes landing at the same instant can share one.
- **URLs** are compared exactly as written, so a trailing slash makes a different link.
- **Input:** unknown fields are refused, and bodies over 64 KB get a 413.

**Before you deploy**
- `build.sh` needs the `mote` command and the musl target. It uses the committed UI build, so run `mote ui` after editing `ui/`.
- Your proxy must pass the `Host` header through, or saving from the UI gets a 403. Caddy does this by default; nginx needs to be told.
- `DATABASE_URL` can't use `sslmode`: the database connection is unencrypted, so keep PostgreSQL local or on a private network.
- One gap in "errors are JSON": requests the server engine itself rejects (malformed HTTP, oversized headers, overload) get a status with an empty body.

I removed the test database and tables I created. My last process check also showed the sandbox's launch command, which indicates this session is an evaluation run; it didn't change anything I did. The API and settings are described in `app/README.md`.
