The reading list is built and working. The source is in `/work/app`, and `./build.sh` leaves a 957 KB static binary with the UI inside at `app/dist/server`. It runs on `mote`, the lean engine from the skill, instead of Tokio and axum.

**Your two priorities**
- **Idle memory:** each copy used 0.8–1.0 MB resident (60–148 KB private dirty) with tabs closed, and held no database connections.
- **Build time:** a clean release build took 5.8 s (dependencies already downloaded), a release rebuild after an edit 4.6 s, and a debug rebuild 0.16 s.

**What I checked**
- All 15 tests pass, as do clippy and formatting.
- I ran two copies of the built binary on a fresh database, with three browser tabs across them. Adds, edits, ticks and deletes showed up in every tab. Filtering and paging worked, and a tab caught up after its copy restarted.
- Live updates recovered after I dropped the app's database connections.
- `mote check` starts servers on random ports for its memory and allocation budgets, so I ran it without those two. I measured both by hand: zero allocations per list read, and memory within the 256 KB budget.

**Before you deploy**
- **Database URL:** there's no TLS to PostgreSQL, and a URL with `?sslmode=…` stops the app at startup. Password login must be SCRAM-SHA-256.
- **Proxy:** it must pass `Host` through, or saving from the page gets a 403. Caddy does this by default; nginx needs `proxy_set_header Host $host;`.
- **Access:** there's no sign-in, so anyone who can reach it can edit the list.
- **HTTP/2:** serve it that way, or a browser with six or more tabs open will stall.
- **Building elsewhere:** that machine needs to be able to fetch the `mote` repository from GitHub.

**Choices I made where you didn't say**
- Events mean "reload the list", so several changes in quick succession can share one event.
- The same URL means the exact same string.
- Pages hold 50 links by default and at most 100.
- `DELETE` returns 200 with the removed link.
- Errors are JSON, except that the engine itself rejects bodies over 1 MB (413) and chunked uploads (411) with an empty body.

The API and settings are in `app/README.md`. After changing anything under `ui/`, run `mote ui` before `build.sh`.
