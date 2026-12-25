The shared reading list is finished and working. The source is in `/work/app`, and `./build.sh` produces `app/dist/server`, a 2.2 MB static executable with the React UI inside.

**Memory and build time**

| Measure | Result |
|---|---|
| Memory (RSS), freshly started | 1.7 MB |
| Memory, idle again after load | about 2 MB |
| Memory with 100 live event streams | 4.5 MB |
| Build from clean, dependencies already downloaded | about 10 s |
| Release rebuild after a small Rust edit | about 1 s |

Each copy also uses one PostgreSQL connection, so the database server spends one backend process on it.

**What I checked**
- **Tests:** `./test.sh` passes (UI type check, clippy, 5 unit and 7 end-to-end tests). They cover two copies on one database, losing the database connection and SIGTERM with clients connected. It needs `TEST_DATABASE_URL`.
- **Browser:** in headless Firefox against two copies, adding, editing, ticking off and deleting showed up in other tabs, including background ones. Tabs also caught up after a server restart. I didn't try Chrome or Safari.
- **More than six tabs:** browsers limit connections per server, so one tab holds the event stream and passes changes to the others. That works on `localhost` or HTTPS. Over plain HTTP on another hostname, each tab opens its own stream and a seventh would stall.

**Choices you might want to change**
- **No login:** anyone who can reach it can edit the list, so put access control in your proxy if that matters.
- **No TLS to PostgreSQL:** this keeps the build small and fast, but `sslmode=require` won't work.
- **Page size:** `GET /api/links` without `limit` returns at most 100 links plus a `next` cursor.
- **Stricter input:** a POST or PATCH without `Content-Type: application/json` gets a 415. The API requires a title, and the UI fills in the URL if you leave it blank.
- **Duplicates:** `HTTP://Example.com` and `http://example.com/` count as the same link.
- **Pinned dependency:** I pinned `idna_adapter` to a faster-compiling version. `cargo update` would undo that, and the README has the command to restore it.

I dropped the tables and test databases I created, and left nothing running. One thing you should know: my last process check also matched the command that launched this session, whose paths label it as an evaluation run. It didn't change anything in the work.
