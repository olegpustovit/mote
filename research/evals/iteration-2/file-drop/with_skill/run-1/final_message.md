The file drop is built in `/work/app`, and `./build.sh` leaves a static 1.1 MB executable at `app/dist/server` with the UI inside. It uses your mote engine, so building it needs access to `github.com/olegpustovit/mote`.

```sh
DATABASE_URL=postgres://… FILES_DIR=/var/lib/filedrop PORT=8080 app/dist/server
```

`MAX_UPLOAD_BYTES` defaults to 10 GiB.

**Checked**
- `mote check` passes, and the 13 tests passed 15 runs in a row after a clean build.
- Three 3 GB uploads at once finished in 17 s with matching SHA-256. Server memory peaked under 1 MB.
- A cut-off download resumed to an identical file.
- A killed client, `kill -9` of the server, and SIGTERM mid-upload left nothing in the list or on disk. SIGTERM exits cleanly after about 4 s, cutting off transfers still running.
- In headless Firefox, drop, progress, cancel, download, delete and live list updates worked, with no console errors. The drop was simulated by script, so try one real drag yourself.

**Before your team uses it**
- **There is no sign-in.** Anyone who can reach it can download and delete everything. Put it behind a proxy that controls access; `README.md` has the nginx settings, but not the access rule.
- **Errors aren't always JSON.** The app's own errors are, but the engine answers malformed or too-slow requests with an empty body.
- **Oversized uploads:** they get a 413, but a script that sends far more than the limit before reading the reply may see a dropped connection instead. The page checks the size before sending.
- **Speed:** one upload tops out around 140–190 MB/s here because the engine computes SHA-256 in software. That is still faster than a gigabit network.
- **Database URL:** the connection is unencrypted, and `?sslmode=` isn't accepted.

**Choices I made**
- A `+` in `?name=` means a space, as in web forms; send `%2B` for a real plus.
- The server sends the exact file name, but browsers adjust some characters when saving. Firefox turned `"` and `%` into `_`.
- Broken uploads start over; only downloads resume.
- I dropped the skeleton's idle-memory and allocation budgets, because `mote check` starts the app on a random port and this machine only allowed 9790–9799.
