The relay is built, in `/work/app`. `build.sh` produces `app/dist/server`, a static 3.3 MB binary with the React page inside. It also needs `WEBHOOK_SECRET` and `TARGET_URL` set, alongside `DATABASE_URL` and `PORT`.

| Footprint, measured here | |
|---|---|
| Idle RAM | 2.2 MB fresh, about 6.4 MB after bursts of 1 MB webhooks |
| Peak RAM | 54 MB, with 16 concurrent 1 MB uploads |
| Idle CPU | none measurable over 20 s |
| Clean release build | 12 s on 24 cores, 31 s limited to 2 jobs (crates already downloaded) |

A t3.micro will build more slowly than that, so you could build elsewhere and copy the binary over.

All 17 tests pass, including against the static release build, and clippy is clean. They cover SIGKILL mid-delivery and with a backlog, two copies on one database, and SIGTERM. I also checked the page's live updates and Retry button in Firefox, and delivery to an HTTPS target.

**Choices I made that you might want to change**
- **Short retry window:** retries wait 1, 2, 4 and 8 s, so a target that's down for more than about 15 s leaves events `failed`, to be retried one at a time. `RETRY_BASE_MS=2000` doubles the window and still retries within 2 seconds.
- **Refusals:** 4xx (except 408 and 429) and 3xx responses mark the event `failed` at once, without retrying.
- **Limits:** "1 MB" means 1,048,576 bytes. The event list returns the newest 1,000 unless you pass `?limit=` (up to 10,000).
- **Missing `X-Event-Id`:** the webhook is rejected with 400.

**Before you deploy**
- **No TLS to PostgreSQL.** If your database is RDS with its default "require SSL" setting, it won't connect. Tell me and I'll add it.
- **No login** on the page, event list or retry. It only listens on 127.0.0.1, so have your reverse proxy expose just `/hooks/`.
- **Rare duplicates are possible.** If the process is killed after your target accepts an event but before that's recorded, it's sent again (about 15 s later). Your target should ignore repeat IDs.
- **The table grows forever.** Nothing deletes old events or their bodies.

`app/README.md` has the settings and API, and `app/test.sh` runs the tests (set `TEST_DATABASE_URL`).
