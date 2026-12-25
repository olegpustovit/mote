The room booking app is finished. `app/build.sh` produces `app/dist/server`, a single static Linux x86-64 executable of about 5 MB with the UI inside.

```sh
cd /work/app
DATABASE_URL=postgres://user:password@host:5432/booking PORT=8080 dist/server
```

**Double booking** is blocked by a constraint in PostgreSQL itself, so it holds across several copies of the app. In the test, two copies got 60 simultaneous requests for the same hour, five times over. Each time exactly one got 201 and the other 59 got 409.

**Checks on this machine:**
- Clippy and rustfmt are clean, and the 7 unit tests and 6 tests against the real server passed 40 runs in a row.
- `build.sh` worked from a clean copy of the source.
- In headless Firefox I added a room, booked and cancelled. Changes made through a second copy appeared on the open page by themselves, and the page caught up after a server restart. That browser script was temporary and isn't among the tests in `app/`.

**Before your colleagues use it:**
- **There is no login.** Anyone who can reach it can book, and cancel anyone's booking.
- **It only listens on 127.0.0.1**, as you asked, so other people need a reverse proxy in front of it.
- **Calendar subscriptions:** if you add sign-in at the proxy, many calendar programs won't get past it. You would have to let `/api/rooms/{id}/calendar.ics` through, which makes meeting titles readable to anyone who can reach that address.

**Choices I made where you didn't say** (easy to change):
- Bookings in the past are accepted.
- A booking that ends exactly when the requested window starts, or starts when it ends, isn't listed.
- Room names are limited to 200 characters and titles to 10,000.
- Rooms can't be renamed or deleted.

I tested only with PostgreSQL 18 on this machine, without an encrypted database connection. `app/README.md` covers the API and how to run the tests (`app/test.sh`).
