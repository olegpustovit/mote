The room booking app is built, in `/work/app`, with the executable at `/work/app/dist/server`: one static x86-64 file of about 1 MB with the UI inside. It has everything in your list.

```sh
cd /work/app && ./build.sh
DATABASE_URL=postgres://user:pass@host:5432/db PORT=8080 dist/server
```

**Double booking** is ruled out by PostgreSQL itself, with a constraint that rejects overlapping bookings of a room, so it holds across any number of copies. The app also locks the room while booking, so people who collide wait their turn.

**What I checked**
- **Tests:** all 19 pass, 20 runs in a row, and format and lint checks are clean.
- **Racing requests:** 1,800 random bookings sent to two copies on one database produced no overlaps and no errors.
- **The race test itself:** without the constraint, all 40 competing requests got the same hour; without the lock, some got a 500. The test caught both.
- **Browser:** in headless Firefox, booking and cancelling work, and changes made through the other copy appear without a reload.
- **Calendar feed:** ical.js, the parser Thunderbird uses, read back long, multi-line titles with commas exactly. No real calendar program has subscribed to it yet.
- **Restarts:** it reconnects after its database connections are killed, and stops cleanly on SIGTERM.

**Before you put it into use**
- **No sign-in:** anyone who can reach it can book or cancel anything. It listens on 127.0.0.1 only, so put a proxy in front that limits access and passes the `Host` header through unchanged. Colleagues' calendar programs need that proxy too.
- **No encryption to the database:** keep PostgreSQL on the same machine or a private network. A URL with `sslmode=require` is refused, and password login must use SCRAM, not md5.
- **Building it:** it uses `mote` (the lean Rust engine from the skill in this folder) instead of the usual Rust web libraries. Any machine that builds it needs access to the `olegpustovit/mote` repository.

**Choices I made where you didn't say**
- A booking that ends exactly when a `from`–`to` window opens is not listed, matching the back-to-back rule.
- Unreadable input gets 400; values out of range get 422 (names up to 100 characters, titles up to 10,000).
- Past bookings can be entered and cancelled; the calendar feed only shows ones that haven't ended.
- Errors are JSON, except that requests over 1 MB or malformed HTTP get a status with an empty body.

`README.md` documents the API and settings.
