The relay is built in `/work/app`, and `build.sh` produces `dist/server`, a 4.1 MB static executable with the React page inside.

**Testing:** 5 unit tests and 8 end-to-end tests pass, running the real binary against PostgreSQL. They cover SIGKILL with deliveries in flight, two copies on one database, retries, the size limit and the database going away. By hand I also checked HTTPS delivery, SIGTERM, and the page with its Retry button in headless Firefox.

**Footprint:**

| | Measured here |
|---|---|
| Idle RAM | about 3 MB |
| Peak RAM, bursts of 100 × 1 MB webhooks | 56 MB (189 MB before I capped it) |
| Clean release build, limited to 2 CPUs | 37 s (rebuild 5 s) |
| Largest compiler process | about 420 MB |

A t3.micro's CPUs are likely slower, so expect longer builds there.

**Check these before deploying**
- **No TLS to the database.** If yours is on RDS or another host that requires it, the app won't start. I had no TLS-enabled PostgreSQL to test against; I can add it if you need it.
- **A target outage over about 15 s marks events `failed`.** Retries wait 1, 2, 4 and 8 s, and you then retry each failed event by hand. If your target can be down for minutes, the delays should be longer.
- **A duplicate delivery is still possible** if the process dies after the target receives an event but before that is recorded. The target can drop repeats using `X-Event-Id` plus the `X-Webhook-Source` header I added.
- **After a SIGKILL**, events that were mid-delivery are resent up to 15 s later.
- **The page and `/api` have no login.** If a reverse proxy sits in front, expose only `/hooks/`.

**Choices I made where you didn't say**
- Other 4xx responses and redirects from the target fail at once; 408, 425 and 429 are retried.
- Bodies are deleted once delivered, but the rows are kept so duplicates are still recognised.
- You need to set `WEBHOOK_SECRET` and `TARGET_URL` along with `DATABASE_URL` and `PORT`.

`README.md` has the API and the remaining limits, and `test.sh` runs the checks (it needs `TEST_DATABASE_URL`).
