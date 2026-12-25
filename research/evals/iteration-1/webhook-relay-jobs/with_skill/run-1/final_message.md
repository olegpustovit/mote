The webhook relay is in `/work/app`, and `./build.sh` leaves a static binary with the UI inside at `app/dist/server`. It's built on mote, the lean Rust stack (one thread, no Tokio).

```sh
DATABASE_URL=postgres://user:pass@127.0.0.1:5432/relay PORT=8080 \
WEBHOOK_SECRET=... TARGET_URL=http://127.0.0.1:3000/in ./dist/server
```

| Footprint | Measured here |
| --- | --- |
| Idle memory | 1.3 MB resident, about 180 kB private |
| Binary | 1.9 MB (0.9 MB if you build without `https` targets) |
| Release build | 14 s from empty, 7 s after an edit |
| Debug rebuild after an edit | 0.14 s |

**Checked**
- All 16 tests pass (`DATABASE_URL=... ./test.sh`), and clippy is clean.
- With default settings, a failing target was tried at 0, 1, 3, 7 and 15 s, then marked `failed`; manual retry delivered it.
- I killed it with SIGKILL during a burst: every accepted event was delivered after restart.
- Two copies on one database took 4000 events and delivered each exactly once.
- In headless Firefox the page updated without reloading and the Retry button worked.

**Before you deploy**
- **A crash can cause repeat deliveries.** In the SIGKILL run, 15 events reached the target twice, because the process died before recording them. No relay can fully prevent this, so the target should ignore repeats of `X-Webhook-Source` + `X-Event-Id`.
- **The page and `/api` have no login.** Expose only `/hooks/` publicly, or put authentication in front of the rest.
- **The database connection has no TLS.** A managed database that requires it (RDS does by default on recent versions) won't work.
- **The signature doesn't cover `X-Event-Id`.** Someone who captures a signed request can replay it under a new ID. That follows from the protocol you described.
- **Some rejections aren't JSON.** Bodies over 4 MB, malformed requests and slow requests get an empty error reply from mote itself; bodies just over 1 MB get a JSON 413.
- **Chunked requests are refused (411).** nginx's default request buffering avoids this.

**Choices I made**
- A 4xx from the target (except 408 and 429) is marked `failed` at once, since you only asked for retries on errors and 5xx.
- Deliveries also carry `X-Webhook-Source`, because two sources can use the same event ID.
- `GET /api/events` returns at most the newest 1000.
- Events are never deleted, so the table will keep growing.
- I wrote a small queue instead of using mote's job queue. Without a permanently open database connection, mote's can run a retry late when several deliveries are in progress. That is worth fixing in mote.

The first build on another machine needs access to `github.com/olegpustovit/mote`. I didn't run `mote check`'s automated budgets, because they open ports outside 9750–9759; the figures above I measured by hand.
