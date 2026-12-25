The reading list is built in `/work/app`, and `dist/server` is ready to run. It's a 2.6 MB static executable with the UI inside.

**For your box**

| | |
|---|---|
| Memory, idle | about 2.1 MB resident |
| Memory after 800 requests | about 2.2 MB |
| Memory with 100 live event streams | about 4.3 MB, back to 2.2 MB when they close |
| Clean release build | about 10 s |
| Rebuild after a one-line change | about 1 s |

Build times are from this 24-core machine with crates already downloaded, so expect slower on a small box. Each copy also holds only **one** PostgreSQL connection, because each connection costs the database server several MB.

**What I checked**
- `./test.sh` passes: type check, format, clippy, 2 unit tests and 8 tests that run the real server against PostgreSQL. They cover two copies sharing events, racing duplicate URLs, dropped database connections and SIGTERM with streams open.
- In headless Firefox, with 9 tabs on one copy and 1 on another, adds, edits, done and delete showed up in the tabs without reloading. Tabs also caught up after a server restart.
- With the database cut off, the app answered 503 as JSON, then reconnected and told open tabs to reload.

**Choices I made that you might change**
- **Page size:** `GET /api/links` returns 100 items unless you pass `limit` (maximum 1000), so a large list can't inflate memory.
- **Duplicate URLs:** `HTTP://Example.com` and `http://example.com/` count as the same link.
- **Input rules:** `title` is required by the API (the UI falls back to the URL), and unknown fields are rejected with a 422.
- **Many tabs:** browsers allow only six plain HTTP/1.1 connections per site, so tabs share one event stream. That sharing needs HTTPS or localhost; over plain HTTP on a remote host, a seventh tab would stall.

**Before you deploy**
- There is **no login**: anyone who can reach it can edit the list.
- The database connection has **no TLS**, so a `DATABASE_URL` with `sslmode=require` won't work.
- Don't put a transaction-mode pooler such as PgBouncer in front of the database, or live updates will stop.

`app/README.md` covers the API and how to run it. I removed the build caches and test data, so the next `./build.sh` is a clean build and needs network access to fetch dependencies.
