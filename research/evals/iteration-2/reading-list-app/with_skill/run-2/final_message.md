The reading list is built in `/work/app`. `./build.sh` leaves a 952 KB static binary at `app/dist/server`, with the UI inside. It's built on mote, so there's no Tokio or axum.

| What you care about | Measured |
| --- | --- |
| Idle memory, per copy | 48 KB private (772 KB resident), measured just before a final UI-only fix |
| Heap allocations per list read | 0 |
| Clean release build | 6–8 s |
| Rebuild after touching `main.rs` | 0.2 s debug, 4.5 s release |

**Checked**
- Format, clippy, the SQL check and all 12 tests pass. The tests cover the API, two copies on one database, a dropped database listener, and SIGTERM followed by a restart.
- In headless Firefox, with a window on each of two copies, adding, editing, ticking off and deleting showed up in the other window. Tag filtering, "Older links" and catching up after a restart also worked. That browser script was a one-off and isn't in the repo.
- The browser run found one bug, now fixed: a finishing save could wipe the next link you had started typing.
- `mote check` measures its budgets on a random port, outside your allowed range, so I ran it without them and measured by hand.

**Choices I made that you might change**
- **Events:** changes that arrive almost together can share one event. A tab still ends up current, but don't count events to count changes.
- **Paging:** the list returns 50 links by default and at most 100 per page.
- **Duplicates:** "same URL" means the exact same text, so `http://a.com` and `http://a.com/` are two links.
- **Foreign origins:** writes from a web page on another host get a 403. Your proxy must pass `Host` through (in nginx, `proxy_set_header Host $host`).

**Before you deploy**
- **No sign-in:** anyone who can reach it through your proxy can edit the list.
- **One gap in JSON errors:** bodies over 1 MB get a 413 with an empty body, because mote refuses them before the app sees them. Malformed HTTP and chunked uploads are refused the same way. Bodies between 64 KB and 1 MB get a JSON 413.
- **UI edits:** `build.sh` uses the already-built UI, so run `mote ui` after changing anything in `ui/`.
- **New build machine:** the first build needs access to the mote repository on GitHub.

To run the tests: `APP_DATABASE_URL=postgres://… mote t`.
