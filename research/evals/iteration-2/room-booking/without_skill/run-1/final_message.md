The booking app is built in `/work/app`, and `build.sh` leaves a single static executable at `app/dist/server`.

```sh
DATABASE_URL=postgres://... PORT=9780 /work/app/dist/server
```

**Double-booking:** the database itself rejects overlapping bookings, so this holds across any number of copies of the app. Live page updates also reach people connected to either copy.

**What I checked**
- **Tests and build:** all 15 tests pass, clippy and rustfmt are clean, and `build.sh` works from a fresh copy of the source.
- **Simultaneous booking:** I sent 1,000 requests for one slot across two copies, three times. Each time exactly one got 201 and the other 999 got 409.
- **Browser:** in headless Firefox, with two windows on different copies, bookings and cancellations appeared in the other window without reloading. A page also caught up after its server was restarted.
- **Calendar feed:** an independent iCalendar library (ical.js) read back a very long title with commas, semicolons and line breaks exactly.
- **Database outage:** requests returned 503 while it was unreachable, and the app recovered by itself.

**Before you let people use it**
- **There is no login.** You didn't ask for one, so anyone who can reach the app can book a room or cancel anyone's booking.
- **It only listens on `127.0.0.1`, as you specified.** Colleagues will need a reverse proxy in front of it. Their calendar programs also need to reach it to subscribe, and an online service such as Google Calendar needs a publicly reachable address.

**Choices I made that you might change**
- Bookings in the past are accepted.
- The calendar feed leaves out bookings that have already ended.
- A booking that ends exactly when a requested time window starts is not listed in that window, in line with "back to back is fine".
- Room names are sorted alphabetically in the app, because your development database would have put "Ärger" after "Walnut".

I haven't tried the feed in a real calendar program (Outlook, Google or Apple), the UI in Chrome or Safari, or an encrypted database connection. `app/README.md` covers the API, limits and how to run the tests.
