The file drop is built and working. The source is in `/work/app`, and `./build.sh` leaves a 5 MB statically linked executable at `app/dist/server`, with the UI inside.

```sh
DATABASE_URL=postgres://… PORT=8080 FILES_DIR=/srv/filedrop ./dist/server
```

**Before the team uses it:** there is no login, since you didn't ask for one. Anyone who can reach it can download and delete everything. It listens only on 127.0.0.1, so you need a reverse proxy to share it, and authentication belongs there. The README has an nginx starting point, which I haven't tested.

**What I checked**
- **Tests:** all 21 passed in six consecutive runs, and clippy reports no warnings.
- **Large files:** three 3 GiB uploads at once took about 8 s on this machine, all hashes matched, and server memory peaked at 11 MB. A download broken partway resumed to an identical file.
- **Broken uploads:** dropped and reset connections, stalls, oversize files and SIGTERM left nothing in the list or on disk. A full disk returned 507, also leaving nothing. After `kill -9`, the next start removed the partial file.
- **UI:** in headless Firefox, choosing files, progress, cancel, download, delete and the size-limit message all worked. Drag and drop was tested with simulated events, not a real drag from the desktop. I didn't try Chrome or Safari.
- **TLS to PostgreSQL:** `sslmode=require` worked through a local test proxy. I didn't test `verify-full`.

**Choices I made that you might change**
- `FILES_DIR` is required, and `MAX_UPLOAD_BYTES` defaults to 10 GiB.
- An upload that sends nothing for 120 s is dropped.
- On SIGTERM, transfers get 10 s to finish and are then cut off. Downloads can be resumed, but uploads have to start again.
- A literal `+` in `?name=` means a space, as in a normal query string. `encodeURIComponent` handles this correctly.

**Two limits**
- If PostgreSQL disappears just as an upload finishes, the file stays on disk until the database is back. The server can't tell whether it was listed, so it retries rather than risk deleting a published file.
- Firefox saves `%` in a file name as `_`. The server sends the correct name; the browser changes it.

To run the tests, set `TEST_DATABASE_URL` to a database whose user can create databases, and build the UI first (the README shows how). I removed the test databases, scratch files and intermediate build folders afterwards.
