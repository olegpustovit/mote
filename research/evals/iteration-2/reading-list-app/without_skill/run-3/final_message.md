The reading list is built and working: `/work/app/build.sh` produces `/work/app/dist/server`, a 2.3 MB static executable with the React UI inside.

**Checks run**
- 13 tests pass, including two copies on one database (each sees the other's changes), recovery after the database connections are killed, and clean shutdown on SIGTERM.
- Clippy and the format check are clean.
- In headless Firefox, with nine tabs across two copies, adding, editing, ticking off and deleting showed up in the other tabs. Tabs also caught up after a server restart.

**Memory and build time**

| Measure | Result |
| --- | --- |
| Idle after start | 1.8 MB RSS |
| After 5,000 requests, 32 at a time | 3.7 MB |
| With 200 live update streams open | 6.8 MB |
| 25 s after those closed | 2.3 MB |
| Clean build | 8–10 s here on 24 cores (48 s of CPU time, so much slower on a small box) |
| Rebuild after a code edit | 1–2 s |

To get there I used no web framework or ORM, and a lighter internationalised-domain library than the URL parser's default. Each copy opens one PostgreSQL connection. If Postgres runs on the same 1 GB box, that connection's server process will likely cost more memory than the app.

**Choices I made that you might change**
- `GET /api/links` returns 100 links unless you pass `limit` (maximum 500), with `next` for the rest.
- `title` is required by the API and `tags` is optional. Unknown fields are rejected with 422.
- `HTTPS://Example.com` and `https://example.com/` count as the same URL.
- Only one tab per browser holds the live connection and passes changes to the others, because browsers allow only six connections per site over HTTP/1.1.

**Limits**
- **No database encryption:** a `DATABASE_URL` with `sslmode=require` won't connect. If your database is on another host, I should add TLS, at some cost in build time and size.
- **No login:** anyone who can reach it through your proxy can edit the list.
- **PostgreSQL:** it needs version 14 or newer, but I only tested on 18. It also won't work through a transaction-pooling proxy such as PgBouncer in that mode.
- **Browsers:** I only tested the UI in Firefox.

`test.sh` runs the tests; it needs `TEST_DATABASE_URL` and ports 9720–9729. `README.md` documents the API.
