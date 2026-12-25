The booking app is built in `/work/app`, and `./build.sh` leaves a single static executable of about 1 MB at `app/dist/server`.

```sh
cd /work/app && ./build.sh
DATABASE_URL=postgres://user:password@127.0.0.1:5432/rooms PORT=8080 dist/server
```

Every endpoint in your list works, and there's a UI for adding rooms, booking and cancelling by day, and subscribing to a room's calendar. The database itself refuses overlapping bookings, so this holds across any number of app copies.

**What I checked**
- **Tests:** 17 Rust tests and 5 UI date tests pass, as do format and clippy. Removing either double-booking safeguard makes the simultaneous-booking test fail.
- **Burst:** 1000 simultaneous booking requests to two copies of the release build made exactly one booking per contested slot (20), refused the other 980 and caused no server errors.
- **Browser:** in headless Firefox, with two tabs on two copies, booking and cancelling in one tab updated the other without a reload.
- **Calendar:** titles with commas, line breaks and very long text came back intact through an independent iCalendar library. I didn't try a real calendar program.

**Before people use it**
- **There is no sign-in.** Anyone who can reach it can book or cancel anything.
- **Reverse proxy:** it listens only on localhost, so you need one in front. The proxy must pass the `Host` header through unchanged, or booking from the browser fails with a 403.
- **Database connection:** it isn't encrypted, and `sslmode` isn't supported. Keep PostgreSQL on the same machine or a private network.
- **Build dependency:** it's built on `mote`, fetched from `github.com/olegpustovit/mote`. On this machine git serves that from a local mirror, so I haven't confirmed the download from GitHub itself.

**Choices I made that you might change**
- A booking that ends exactly when the requested window starts isn't listed, matching the back-to-back rule.
- Bookings in the past are allowed, and titles can be up to 10,000 characters.
- Changes that happen at the same instant can arrive as one live-update event; the page still reloads the current state.
- Errors are JSON, except that the web server rejects a body over 1 MB, or one sent in chunks, with a status code and no body.
- Rooms can't be renamed or deleted, since you didn't ask for it.

`app/README.md` covers the settings and the API. `app/mote.toml` points at the development database you gave me, password included, so change it before sharing the code. I left that database empty.
