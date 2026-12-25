I'm finished and writing up the results now.

The reading list is built and working. The source is in `/work/app`, and `./build.sh` produces `app/dist/server`, a 2.0 MB static binary with the UI inside.

**Memory and build time**

| | |
| --- | --- |
| Idle memory | about 1.8 MB, one thread |
| Under load (50 concurrent clients) | about 4.5 MB, peak 5.7 MB |
| 200 open event streams | 7.7 MB, falling to 2.2 MB after they closed |
| Clean build | 11 s |
| Rebuild after a one-line Rust edit | under 1 s |

Build times are from this 24-core machine with packages already downloaded, so expect slower on a small box.

**What I checked**
- **Tests:** 12 tests pass and clippy is clean. The 7 end-to-end tests also pass against the shipped binary. They cover two copies on one database, SIGTERM with open streams and a dropped database connection. `./test.sh` runs the type check, lint and tests.
- **Browser:** in headless Firefox, with ten tabs across two copies, adding, ticking off, editing and deleting showed up in the other tabs. Tabs also caught up after a server restart. I didn't try Chrome or Safari.
- **Outages:** while the database was unreachable, requests got a 503 and the app reconnected by itself.

**Choices I made that you might change**
- **Title** is required by the API. The UI uses the URL if you leave it blank.
- **Duplicates:** `HTTPS://Example.com:443` and `https://example.com/` count as the same URL.
- **Content type:** POST and PATCH must send `Content-Type: application/json` (otherwise 415), which stops other websites posting to it through a form.
- **Page size:** without `?limit`, the list returns 100 items plus a `next` cursor, not everything.
- **Many tabs:** one tab holds the event stream and passes updates to the rest, so many tabs don't hit the browser's connection limit. Over plain HTTP on a non-localhost address, each tab opens its own stream, and about six is the limit.

**Before you deploy**
- **No database TLS:** a `DATABASE_URL` with `sslmode=require` won't connect. I left it out to keep the build small; say if your database is remote and I'll add it.
- **No login:** anyone who can reach it can edit the list, so put it behind whatever protects your other apps.
- **Database connections:** each copy uses one, and it can't go through a pooler such as PgBouncer in transaction mode.

The API and these operating notes are in `app/README.md`. I also saved a short memory note about your 1 GB box and build-time preference for future sessions.
