The reading list is built and working in `/work/app`, and `./build.sh` leaves a static Linux x86-64 executable at `app/dist/server` with the UI inside. I used `mote`, the lean single-threaded Rust engine, with no Tokio.

**For your 1 GB box**

| | |
| --- | --- |
| Binary size | 975 KB |
| Private memory, idle | 72 KB (under 1 MB resident) |
| After 600 requests, one tab open | 232 KB private |
| Database connections once quiet | 0 |
| Debug rebuild after a change | about 0.3 s |
| `./build.sh` | about 11 s from clean, 7 s after a change |

**What I checked**
- **Tests:** all 15 pass, as do format, clippy and the SQL check. They cover the API, two copies on one database, SIGTERM and dropped database connections.
- **Real binary, two copies:** posting the same URL to both at once gave one `201` and one `409`, 20 times out of 20.
- **UI:** in headless Firefox, with a tab on each copy, adding, ticking, editing, deleting, filtering and loading more all showed up where expected. A tab also caught up after its server restarted.
- **Database outage:** API calls returned `503` after about 10 s, `/healthz` stayed `200`, and the app recovered on its own.
- **Budgets:** `mote check` picks a random port for its memory and allocation checks, so I left those two out of the run and measured them by hand (0 allocations per read).

**Choices I made that you might change**
- "Same URL" means the exact same text, so `…/a` and `…/a/` are two links.
- Changes that land at the same instant may share one event. The page re-reads the list, so nothing is missed.
- `DELETE` returns `204`, pages default to 50 (maximum 100), and unknown fields are rejected with `422`.

**Before you deploy**
- **There is no sign-in.** Anyone who can reach it can edit the list.
- **Proxy:** it should serve browsers over HTTP/2 and pass `Host` through. Otherwise more than six tabs stall, or edits from the page get `403`.
- **PostgreSQL:** the connection has no TLS, and password login must be SCRAM, not md5.
- **Connection limit:** an app in use can hold three connections. If all 40 did at once, that would exceed PostgreSQL's default limit of 100.
- **Non-JSON errors:** malformed HTTP or oversized headers are refused by the engine with an empty body. Every error from the app itself is JSON.
- **Dependency:** a first build fetches `mote` from GitHub. The built UI is committed, so `bun` is only needed if you change it.

The tests use only ports 9710–9719. Run them with `mote t`, after setting `APP_DATABASE_URL` to a user that can create databases. `README.md` has the API and settings.
