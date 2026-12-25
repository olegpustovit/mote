The booking app is built and working. The source is in `/work/app`, and `./build.sh` produces `app/dist/server`, a single 1 MB static executable with the UI inside.

```sh
DATABASE_URL=postgres://user:password@127.0.0.1:5432/rooms PORT=8080 app/dist/server
```

It has a rooms page and a page per room, with a day timeline, booking and cancelling, a calendar subscription link and live updates. All the endpoints behave as you described.

**What I checked**
- **Tests:** all 20 pass. They include 60 simultaneous requests for one slot across two copies on one database: exactly one got 201 and the other 59 got 409. Overlaps are refused by the database itself.
- **Browser:** I ran the final build with two Firefox tabs. Bookings and cancellations appeared in the other tab without a reload, including after a server restart.
- **Calendar feed:** an independent iCalendar library (ical.js) read back titles with commas, line breaks, emoji and 10,000 characters exactly. I did not try it in a real calendar program.
- **Project checks:** `mote check` passes with its memory and allocation budgets switched off for that run, because it starts servers on random ports. I measured those two by hand on an allowed port, and both are within budget.

**Before people use it**
- **There is no sign-in.** Anyone who can reach it can book or cancel anything.
- **It needs a proxy for others to reach it**, since it listens only on 127.0.0.1. The proxy must pass the `Host` header through unchanged, or bookings from browsers get a 403. The README has the nginx settings.
- **The database connection is unencrypted**, with SCRAM passwords or none. Keep PostgreSQL on the same machine or a private network; `sslmode=require` won't work.
- **It is built on `mote`**, as this project's skill directs, rather than the usual Rust web libraries. The first build downloads it from GitHub, so the build machine needs access to that repository.

**Choices I made where you didn't say**
- Fractions of a second in booking times are dropped.
- An end before the start, or a booking over 8 hours, gets 422; unreadable input gets 400.
- A time window includes bookings that share time with it, not ones that only end or start exactly at its edge.
- Titles can be up to 10,000 characters.
- As "coming bookings" implies, finished meetings drop out of the calendar feed, so subscribers will see them disappear.
- One exception to JSON errors: a malformed request or a body over 1 MB is rejected with the right status but an empty body.
