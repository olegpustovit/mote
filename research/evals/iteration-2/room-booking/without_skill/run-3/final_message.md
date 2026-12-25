The room booking app is built and working. The source is in `/work/app/`, and `./build.sh` produces `/work/app/dist/server`, a single static x86-64 executable of about 4.7 MB with the UI inside.

```
DATABASE_URL=postgres://… PORT=8080 /work/app/dist/server
```

**Double booking:** the database itself rejects overlapping bookings for a room, so it holds across any number of copies. I fired 2,000 overlapping requests at two copies at once: 129 were booked, 1,871 got a 409, and nothing stored overlapped.

**What I checked**
- **Tests:** 6 unit tests and 10 end-to-end tests pass, the latter also against the shipped executable. Run them with `TEST_DATABASE_URL=… ./test.sh`.
- **UI:** in headless Firefox, I added a room, booked and cancelled, and saw changes from elsewhere (including the second copy) appear without a reload. It also caught up after a server restart.
- **Running it:** it works with nothing else in its directory tree, stops cleanly on SIGTERM, answers 503 while the database is unreachable and then recovers. TLS to the database works (tested through a proxy with a self-signed certificate).
- **Calendar feed:** a standard iCalendar library reads titles with commas, line breaks and long non-English text back exactly. I haven't subscribed to it from a real calendar program.

**Before your colleagues use it**
- **There is no login**, since you didn't ask for one. Anyone who can reach the app can book, or cancel anyone's booking.
- **Only this machine can reach it**, because it listens on 127.0.0.1 as you specified. Others need a reverse proxy in front, which is also the place for HTTPS and a password. I haven't tested it behind one.
- **Cloud calendars** such as Google Calendar can only subscribe if the feed address is reachable from the internet.

**Decisions I made where you didn't say**
- Bookings in the past are allowed.
- Fractions of a second are dropped from times.
- A booking that only touches the edge of a `from`/`to` window is not listed.
- Rooms can't be renamed or deleted.

The README in `app/` covers the API, these choices and the size limits.
