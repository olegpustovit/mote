# mote-pg

`mote docs api mote-pg` lists every public item. A PostgreSQL client, a small pool, migrations, notifications and durable jobs, on the engine's loops. Plaintext only: the database is on the same host or private network.

```toml
mote-pg = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.2", features = ["listen"] }
[dev-dependencies]
mote-pg = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.2", features = ["test"] }
```

| Feature | Adds |
| --- | --- |
| `listen` | `Feed`, `Listener`, `Pg::notify` |
| `jobs` | `jobs`, `Listener::worker` (includes `listen`) |
| `test` | `test`, a schema per test |
| `saslprep` | non-ASCII passwords |

Apps usually do not write queries by hand: [`mote sql`](cli.md#sql) generates typed functions from `.sql` files.

## Connect, query and commit

Call `pg::configure(url, max)` at startup. Two pooled connections suffice for many small apps. Set session parameters with `pg::settings` before connecting. Keep a connection only while working with the database. `pg::get().await?` gives a pooled connection. Use generated functions or a static statement with bound `Param`s. Pass a row callback to write directly into the response with `row.write_json(&mut c.out)`. `query` returns the number of delivered rows or the affected count from the command tag, capped at `u32::MAX`.

Start a transaction with `conn.transaction().await?`. PostgreSQL sees `BEGIN` with the first statement. Explicitly roll back when a condition calls for an early return. A failed statement must not flow into `commit`. Dropping an unfinished transaction closes its connection if work was sent, so PostgreSQL rolls back an open transaction. Losing the response after sending `COMMIT` leaves the outcome unknown. Make retries safe. In a write handler, check whether the statement matched before sending a notification. Return success only after `tx.commit().await?`. Read `mote docs mote-pg transaction` for both an early return and an error.

Use `tx.notify` inside the write transaction, then commit. Notifications have no replay. A payload is a hint. Several notifications may arrive as one, so reload everything you show, or compare versions. On reconnect reload the current data. Use a `Feed` for a listener that closes when idle, or `Listener` for a dedicated connection. Listening connections do not count against the pool limit. For work that must survive the reply or a restart, enqueue a job in the write transaction. Delivery is at least once, so make the effect safe to repeat.

## Migrate before serving

Run `pg::migrate` before taking traffic. It locks and applies new files in one transaction. Never edit an applied file, except its comments as [described below](#changing-the-comments-of-an-applied-file). Keep transaction control and commands such as `CREATE INDEX CONCURRENTLY` out of migration files. For an existing schema, verify it matches the applied files before calling `pg::adopt`. Mark a migration `-- mote:rollback-safe` only before it has run and only when the older build can still read and write the resulting data. Test against the deployed commit. Catalog and statement checks cannot prove a data change safe. When in doubt, leave the mark out.

For tests enable `test` and use `pg::test::run`. It creates a fresh schema in the test database and removes it when done. Use its `schema.connect().await?` for query tests, or configure the pool with the schema URL before testing a handler. Await work that uses the schema inside the test.

<!-- section: signatures | Look up client, pool, migrations, jobs and test types. -->
## Signatures

```rust
pub fn loops(most: usize);                        // opt in to more than one loop before rt::run
pub fn configure(url: &'static str, max: usize);   // once, before the first get
pub fn settings(pairs: &'static [(&'static str, &'static str)]); // once, before connecting
pub async fn get() -> Result<Conn, Error>;         // Conn derefs to Pg; waits 10 s at most
pub fn set_idle(idle: Idle);                       // how long quiet connections stay open
pub fn keep_open(min: usize);                      // pooled connections that are never closed
pub struct Idle(pub Option<Duration>);             // None: for ever. Parses "10", "0.5", "keep" (0 too)
pub async fn migrate(pg: &mut Pg, files: &[(i64, &str)]) -> Result<i64, Error>; // the whole history
pub async fn adopt(pg: &mut Pg, files: &[(i64, &str)], through: i64) -> Result<(), Error>;
pub fn rollback_safe(sql: &str) -> bool;          // whether a file has the mark below
pub fn replaces(sql: &str) -> Result<Vec<[u8; 32]>, Error>; // the checksums it lists, below
pub fn sha256(input: &[u8]) -> [u8; 32];
pub fn hmac_sha256(key: &[u8], input: &[u8]) -> [u8; 32];

impl Pg {
    // postgres://user:password@host:port/db, optionally ?search_path=name
    pub async fn connect(url: &str) -> Result<Pg, Error>;
    pub async fn connect_unix(socket: &Path, user: &str, password: &str, database: &str) -> Result<Pg, Error>;
    pub async fn query(&mut self, sql: &'static str, params: &[Param<'_>], f: impl FnMut(Row<'_>)) -> Result<u32, Error>; // rows returned or affected
    pub async fn batch(&mut self, sql: &str) -> Result<u32, Error>; // several statements, no parameters
    pub async fn transaction(&mut self) -> Result<Transaction<'_>, Error>; // BEGIN goes out with its first statement
    pub fn pipe(&mut self) -> Result<Pipe<'_>, Error>;   // several statements in one round trip
    pub async fn notify(&mut self, channel: &str, payload: &str) -> Result<(), Error>; // on commit
    pub async fn describe(&mut self, sql: &str) -> Result<Description, Error>;
    pub fn healthy(&self) -> bool;
}
impl Conn {
    pub fn into_transaction(self) -> Result<OwnedTransaction, Error>;
}
impl Transaction<'_> {             // OwnedTransaction has the same methods and derefs to Pg too
    pub async fn commit(self) -> Result<(), Error>;
    pub async fn commit_with(self, build: impl FnOnce(&mut Pipe<'_>) -> Result<(), Error>) -> Result<(), Error>; // last statements and COMMIT together
    pub async fn rollback(self) -> Result<(), Error>;
}
impl Pipe<'_> {                    // at most 32 statements, 16 KB together
    pub fn query(&mut self, sql: &'static str, params: &[Param<'_>]) -> Result<(), Error>;      // only adds it
    pub async fn run(self, f: impl FnMut(usize, Row<'_>)) -> Result<(), Error>; // the statement's number, from 0, and a row
}

pub enum Param<'a> {
    Null, Text(&'a str), Int2(i16), Int4(i32), Int8(i64), Float4(f32), Float8(f64), Bool(bool),
    Bytea(&'a [u8]), Uuid([u8; 16]), Jsonb(&'a str), TextArray(&'a [&'a str]), Int8Array(&'a [i64]),
    TimestampTz(i64),              // microseconds since 2000-01-01 UTC
    Date(i32),                     // days since 2000-01-01
    Numeric(&'a str),              // "-12.50"
}

// One call per column, left to right. NULL is Ok(None).
impl<'a> Row<'a> {
    pub fn text(&mut self) -> io::Result<Option<&'a str>>;   // text, varchar, enums
    pub fn int2(&mut self) -> io::Result<Option<i16>>;
    pub fn int4(&mut self) -> io::Result<Option<i32>>;
    pub fn int8(&mut self) -> io::Result<Option<i64>>;
    pub fn float4(&mut self) -> io::Result<Option<f32>>;
    pub fn float8(&mut self) -> io::Result<Option<f64>>;
    pub fn bool(&mut self) -> io::Result<Option<bool>>;
    pub fn bytea(&mut self) -> io::Result<Option<&'a [u8]>>;
    pub fn uuid(&mut self) -> io::Result<Option<[u8; 16]>>;
    pub fn jsonb(&mut self) -> io::Result<Option<&'a str>>;
    pub fn timestamptz(&mut self) -> io::Result<Option<i64>>;
    pub fn date(&mut self) -> io::Result<Option<i32>>;
    pub fn numeric(&mut self) -> io::Result<Option<String>>; // every digit kept
    pub fn text_array(&mut self) -> io::Result<Option<Array<'a, &'a str>>>; // items: io::Result<Option<_>>
    pub fn int8_array(&mut self) -> io::Result<Option<Array<'a, i64>>>;
    pub fn raw(&mut self) -> io::Result<Option<&'a [u8]>>;
}

pub enum Error { Io(io::Error), Db { code: [u8; 5], msg: String, constraint: Option<Box<str>>, hint: Option<Box<str>>, position: Option<u32> } }
impl Error {
    pub fn sqlstate(&self) -> Option<&str>;    // "23505" is a unique violation
    pub fn constraint(&self) -> Option<&str>;  // by its name in the schema
    pub fn hint(&self) -> Option<&str>;
    pub fn position(&self) -> Option<u32>;     // characters from 1 into the statement
}

// feature "listen"
impl Feed {                                                 // one per channel per loop, in a thread_local
    pub fn new(channel: &'static str) -> Feed;              // on the URL given to configure
    pub fn subscribe(&self) -> Changes;                     // dropping it unsubscribes
}
impl Changes {
    // "" means load again: once LISTEN is in effect, and after a reconnect. Then each
    // notification's payload, the newest if several came since the last call. None at shutdown.
    pub async fn next(&mut self) -> Option<Rc<str>>;
}
impl Listener {                                             // always connected
    pub async fn connect(url: &str, channel: &str) -> Result<Listener, Error>; // its own connection
    pub async fn also(&mut self, channel: &str, topic: Rc<Topic>) -> Result<(), Error>;
    pub async fn next(&mut self) -> Result<String, Error>;    // the first channel's payload
    pub async fn run(self, topic: Rc<Topic>);                 // forwards and reconnects until shutdown
    pub async fn worker(&mut self, lease: Duration) -> Result<jobs::Worker, Error>; // feature "jobs"
}

// feature "jobs": mote_pg::jobs
pub const SCHEMA: &str;                             // copy into a migration
pub async fn enqueue(pg: &mut Pg, payload: &str, run_at: Option<i64>, max_attempts: i32) -> Result<i64, Error>;
pub async fn retry(pg: &mut Pg, id: i64, more: i32) -> Result<bool, Error>; // a failed job, again
impl Worker {
    pub fn new(lease: Duration) -> Result<Worker, Error>;     // on the pool: holds no connection
    pub async fn connect(url: &str, lease: Duration) -> Result<Worker, Error>; // its own, listening
    pub fn check_every(self, every: Duration) -> Worker;      // a minute unless said
    pub async fn next(&mut self) -> Result<Option<Job>, Error>;               // None at shutdown
}
pub struct Job { pub id: i64, pub payload: String, .. }
impl Job {
    pub fn attempt(&self) -> i32;
    pub async fn complete(&self, pg: &mut Pg) -> Result<bool, Error>; // false: the lease was lost
    pub async fn fail(&self, pg: &mut Pg) -> Result<bool, Error>;     // retry later, or keep as failed
}

// feature "test": mote_pg::test
pub fn run(test: impl AsyncFnOnce(&Schema) -> Result<(), Error> + Send + 'static);
pub fn database_url() -> String;                    // MOTE_TEST_URL, or the local lab with MOTE_DB
impl Schema {
    pub fn url(&self) -> &str;                      // connections start in the test's schema
    pub fn name(&self) -> &str;
    pub async fn connect(&self) -> Result<Pg, Error>;
}
```

<!-- section: connections | Configure sessions and the pool, and check errors and timeout behavior. -->
## Things to know

- `query` takes a `&'static str` and prepares it once per connection. Build no SQL at runtime; pass parameters.
- `query` returns the number of rows delivered or, for a statement without result rows, the command tag's count. `INSERT`, `UPDATE`, `DELETE` and `MERGE` thus report affected rows without `RETURNING`. Counts above `u32::MAX` saturate. `Pipe::run` provides row callbacks without counts.
- Statements that do not need each other's results can share a round trip: `pipe` below. `BEGIN` always shares that of the first statement, so a transaction whose server has gone fails there and not in `transaction()`.
- Use `pg::loops(n)` before `rt::run` to opt in to multiple loops and share the query pool. Use `http::serve_loops` or `upload::serve_loops` to serve HTTP on multiple loops. With `serve_on`, HTTP stays on one loop and any job workers share the query pool with it. `configure` sets the same limit for all loops started by that runtime. Two pooled connections are enough for a small app. Each active `Feed` or `Worker::connect` uses a separate connection outside the pool.
- Use `pg::get().await?.into_transaction()?` to pass an owned transaction between functions on the same loop. It has the same `commit`, `commit_with` and `rollback` methods as a borrowed transaction. Dropping it unfinished closes the connection if anything was sent, so PostgreSQL rolls back an open transaction. If a commit was sent and the future is cancelled before the answer, its outcome is unknown to the caller.
- PostgreSQL stops a query after 4 s by default. A migration disables that timeout, and the app serves nothing until it is done. Build an index on a large table with care.
- Call `pg::settings` before the first connection to set session parameters such as `application_name`, `TimeZone` and `statement_timeout`. The pool, feeds, listeners and jobs all send them at startup without a separate round trip. Unknown parameters give PostgreSQL's error. A URL's `search_path` takes precedence over the same setting. The engine reserves `user`, `database`, `client_encoding`, `options` and `replication`. The client's I/O deadline is separate from the server's statement timeout.
- A database URL is `postgres://user:password@host:port/database` (or `postgresql://`); the port is 5432 if left out. Percent-encode `@ : / %` in the user and password. A host such as `%2Frun%2Fpostgresql` is a Unix socket directory. The one option is `?search_path=name`: there is no `sslmode`, the connection is plaintext, and the server must ask for SCRAM-SHA-256 or nothing.
- When PostgreSQL refuses a connection (too many clients, starting or stopping), `get` tries again within its 10 s.
- `migrate` runs the files that have not run yet in one transaction under a lock, so copies starting together wait and each file runs once. So a file cannot use `BEGIN`, `COMMIT` or what refuses a transaction (`CREATE INDEX CONCURRENTLY`, `VACUUM`).
- What has run is recorded in `_lean_migrations` with a checksum: change the schema with a new file. `migrate` fails if an applied file was changed, or if the database has one that this build does not and it is not marked (below).
- To bring an existing schema under mote's migration tracking, verify that it matches files 1 through `through`, then call `pg::adopt(pg, files, through)` before `migrate`. Adoption records those file checksums under the migration lock without running their SQL or consulting any other tool's ledger. Existing mote history rows are left alone. Later runs of `migrate` check the recorded files and run the new ones.
- Notifications sent while nobody listens are lost. The empty message of `Feed` (and of `Listener::run` after a reconnect) means: reload. A server that vanished without closing the connection is noticed after a minute and a half.

<!-- section: pipe | Batch independent statements and check claims before committing. -->
## One round trip for several statements

```rust
let mut tx = db.transaction().await?;
let (mut claimed, mut client) = (false, None);
let mut p = tx.pipe()?;
p.query(CLAIM_CODE, &[Param::Bytea(&hash)])?;   // UPDATE .. WHERE hash = $1 AND used_at IS NULL RETURNING ..
p.query(CLIENT, &[Param::Text(id)])?;
p.run(|n, mut row| if n == 0 { claimed = true } else { client = row.text().ok().flatten().map(str::to_owned) }).await?;
if !claimed { return tx.rollback().await; }
tx.commit_with(|p| { p.query(ADD_ACCESS, &[..])?; p.query(ADD_REFRESH, &[..]) }).await?;
```

- Two round trips, where one by one it would be six. It helps where a transaction holds locks or the database is far; on a local one a round trip is about 25 µs, so look first at what else takes time (a commit waits for the disk).
- An `UPDATE` that finds no row is not an error, and what comes after it in the same pipe still runs. Check a claim before you send `commit_with`.
- After a statement that fails the rest are skipped. Outside a transaction the whole group is undone. The error does not say which statement it was; its `constraint()` often does.

<!-- section: rollback | Check what a rollback-safe migration promises and what old builds accept. -->
## Going back to an older build

A build refuses a database with migrations it does not have, unless each of them starts with this mark:

```sql
-- mote:rollback-safe
ALTER TABLE items ADD COLUMN pinned boolean NOT NULL DEFAULT false;
```

The mark is a line of its own among the comments above the first statement. It promises that the builds from before this file still work once it has run: the file only adds. Such a build then starts, logs `the schema is newer than this build`, and `migrate` returns the database's newest version. So a release is rolled back by starting the previous binary. A changed file, or a different file under the same number, is refused as before.

- Nothing checks the promise when the app runs. [`mote sql --check`](cli.md) tests it before the release.
- The mark is part of the file's checksum: add it before the file has run anywhere you keep.
- The build you go back to must itself know marks. One made with mote 0.2.0 or earlier refuses every newer migration, so release the upgrade of mote on its own first, with no migration. A database written by such a build needs nothing: the first newer build adds the column it records marks in. What such a build applied counts as unmarked.
- While two versions run side by side, a `SELECT *` of the older one fails once on each connection after a column is added (`cached plan must not change result type`) and works from then on.

## Changing the comments of an applied file

A database keeps the SHA-256 of each file it ran, so taking out even a comment makes `migrate` refuse it. List the checksum of the old text among the comments above the first statement:

```sql
-- mote:replaces <64 hex digits>
CREATE TABLE items (id bigint PRIMARY KEY);
```

`sha256sum migrations/0001_init.sql` prints it before you edit; `SELECT version, encode(checksum, 'hex') FROM _lean_migrations` says what a database has. Where that checksum is recorded, the new file counts as applied: it is not run, and the record stays, so the build with the old text still starts on a rollback. A database that runs the file afresh records the new checksum, and the build with the old text refuses it. A line that is not 64 hex digits is an error; a file is read for these lines only when it is run or its checksum differs.

- Change comments and blank lines only. `migrate` cannot tell whether the SQL changed: [`mote sql --check`](cli.md) does.
- Keep every line a file has had, and add one for each further edit: a database keeps the checksum of the text it ran.
- Leave `-- mote:rollback-safe` as it was: a database that ran the file does not learn a change to it.
- The build with the new text must be made with mote 0.7.0 or later.

<!-- section: idle | Choose when pooled and listening connections close. -->
## Quiet connections

By default a connection that has been quiet for 10 s is closed, the listening one included, so an idle app holds none. Each open one costs PostgreSQL about 1.7 MB (listening) to 2 MB (after queries). Opening one costs the next request about 6 ms at the median and 15 ms at p99, against 25 µs on a kept connection, over TCP on localhost or a Unix socket, with SCRAM at 4,096 iterations (measured on a loaded machine: `research/bench/*-connect-cost.txt` and `*-connection-memory.txt`).

| You want | Set |
| --- | --- |
| many small apps on one server | nothing |
| a fast first request after a pause | `pg::keep_open(1)`: one pooled connection is never closed |
| an ordinary pool, or one server for one busy app | `pg::set_idle(Idle(None))` |

`keep_open` keeps connections that were opened, it does not open them ahead of the first request. A new app reads the idle time from `APP_DB_IDLE_SECS` (seconds; `0` or `keep` for never closing).

<!-- section: transaction | Roll back a rejected write and handle a PostgreSQL error. -->
## Commit, return early or fail

Roll back explicitly when rejecting work without an error. On a database error, propagate it and let the unfinished transaction drop. If it has sent work, the connection is closed. Borrowed `Pg` connections must be reopened before reuse in that case. The test verifies both rollbacks and a successful commit.

<!-- file: examples/transaction.rs -->
```rust
//! Roll back an early return and propagate a failed PostgreSQL statement.
use mote_pg::{self as pg, Error, Param, Pg};

async fn add(db: &mut Pg, id: i64, publish: bool) -> Result<bool, Error> {
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO items VALUES ($1)", &[Param::Int8(id)], |_| {}).await?;
    if !publish {
        tx.rollback().await?;
        return Ok(false);
    }
    // A statement error returns through ? and drops the unfinished transaction.
    tx.query("INSERT INTO published VALUES ($1)", &[Param::Int8(id)], |_| {}).await?;
    tx.commit().await?;
    Ok(true)
}

#[test]
fn only_the_committed_item_remains() {
    pg::test::run(async |schema| {
        let mut db = schema.connect().await?;
        db.batch("CREATE TABLE items (id bigint PRIMARY KEY); CREATE TABLE published (id bigint PRIMARY KEY); INSERT INTO published VALUES (2)").await?;
        assert!(!add(&mut db, 1, false).await?);
        assert!(add(&mut db, 2, true).await.is_err());
        // A dropped transaction can close its Pg connection. Get another before reading.
        let mut db = schema.connect().await?;
        assert!(add(&mut db, 3, true).await?);
        let mut ids = Vec::new();
        db.query("SELECT id FROM items ORDER BY id", &[], |mut row| ids.push(row.int8().unwrap().unwrap())).await?;
        assert_eq!(ids, [3]);
        Ok(())
    });
}
```

<!-- section: queries | Copy a complete example of reading rows, writing and handling errors. -->
## Queries

<!-- file: examples/pg.rs -->
```rust
//! Migrations, queries, a transaction, a unique violation and notifications.
use mote_pg::{self as pg, Error, Feed, Param};

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "CREATE TABLE products (
        id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        name text NOT NULL CONSTRAINT products_name_key UNIQUE,
        price numeric(10, 2) NOT NULL,
        sold_from date
    )",
)];

/// What the caller can act on; everything else is a server error.
#[derive(Debug, PartialEq)]
enum Added {
    Id(i64),
    NameTaken,
}

async fn add(name: &str, price: &str) -> Result<Added, Error> {
    let mut db = pg::get().await?;
    let mut tx = db.transaction().await?;
    let mut id = 0;
    // The statement must be a &'static str: it is prepared once per connection.
    let inserted = tx
        .query(
            "INSERT INTO products (name, price) VALUES ($1, $2) RETURNING id",
            &[Param::Text(name), Param::Numeric(price)],
            // One accessor per column, in order. NULL is None; the wrong accessor is an error.
            |mut row| id = row.int8().ok().flatten().unwrap_or_default(),
        )
        .await;
    match inserted {
        Ok(_) => {
            tx.notify("changes", &id.to_string()).await?; // sent at commit
            tx.commit().await?;
            Ok(Added::Id(id))
        }
        // Answer 409. Rolling back keeps the connection; dropping the transaction would close it.
        Err(e) if e.constraint() == Some("products_name_key") => {
            tx.rollback().await?;
            Ok(Added::NameTaken)
        }
        Err(e) => Err(e),
    }
}

async fn names_below(price: &str) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    let mut read = Ok(());
    pg::get()
        .await?
        .query("SELECT name, price FROM products WHERE price < $1 ORDER BY name", &[Param::Numeric(price)], |mut row| {
            // The row borrows the connection's buffer: copy what must outlive the callback.
            let columns = (|| Ok::<_, std::io::Error>((row.text()?, row.numeric()?)))();
            match columns {
                Ok((Some(name), Some(price))) => names.push(format!("{name} {price}")),
                Ok(_) => {}
                Err(e) => read = Err(e),
            }
        })
        .await?;
    read?;
    Ok(names)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        // An app calls these once at startup, with its database URL.
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
        // One per thread. It listens while it has a subscriber, on a connection of its own.
        let mut changes = Feed::new("changes").subscribe();
        assert_eq!(changes.next().await.as_deref(), Some("")); // listening: load now

        let Added::Id(id) = add("tea", "4.50").await? else { panic!("expected a new product") };
        assert_eq!(add("tea", "9.00").await?, Added::NameTaken);
        assert_eq!(names_below("5").await?, ["tea 4.50"]);
        assert_eq!(changes.next().await.as_deref(), Some(id.to_string().as_str()));

        let error = pg::get().await?.batch("SELECT nothing").await.unwrap_err();
        assert_eq!((error.sqlstate(), error.position()), (Some("42703"), Some(8)));
        Ok(())
    });
}
```

<!-- section: live | Send committed changes to the browser with a Feed or a Listener. -->
## From NOTIFY to the browser

### Feed

Use one `Feed` per channel per loop. This is what the starter uses. The first `Changes::next` returns an empty hint after `LISTEN` is active, and a reconnect gives the same hint. Any hint means reload the current view. An idle feed closes its listening connection after the configured idle time, unless you keep idle connections open indefinitely.

Read `mote docs mote streams` for `Out` and draining. In the browser, open the stream when the view starts and close it when leaving. Use the same authorization on the stream and the reads that it triggers. Refreshing on the initial event covers the subscription gap and each reconnect.

```js
function watchItems(refreshFromServer) {
  const updates = new EventSource('/events')
  updates.onmessage = () => refreshFromServer()
  return () => updates.close() // Call when leaving the view.
}
```

This test uses `mote_pg::test::run` and `schema.connect()` for an isolated database schema, and `mote::test::address()` to bind the HTTP server directly to its test address. Run with `mote t` and enable the `listen` and `test` features of `mote-pg` in the test build.

<!-- file: examples/feed.rs -->
```rust
//! The starter's model: one Feed per channel and loop, shared by that loop's streams.
use mote::{client, http::{self, Body, Ctx, Reply}, rt};
use mote_pg::{self as pg, Error, Feed, Pg};
use std::net::TcpListener;

const ITEMS: &str = "doc_feed_items_changed";
thread_local!(static ITEMS_FEED: Feed = Feed::new(ITEMS));

async fn add(db: &mut Pg) -> Result<(), Error> {
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO items DEFAULT VALUES", &[], |_| {}).await?;
    tx.notify(ITEMS, "reload").await?;
    tx.commit().await
}

fn events(c: &Ctx) -> Reply {
    let out = c.stream();
    let mut changes = ITEMS_FEED.with(Feed::subscribe);
    let body = Body::Stream(Box::pin(async move {
        // First event follows LISTEN. Initial load, later changes and reconnect all use the same event.
        while changes.next().await.is_some() {
            out.send(b"data: reload\n\n").await?;
        }
        Ok(()) // The runtime is draining. Disconnect also drops the future and subscription.
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

#[test]
fn feed_sends_initial_and_committed_updates() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        let mut db = schema.connect().await?;
        db.batch("CREATE TABLE items (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY)").await?;
        let at = mote::test::address();
        let listener = TcpListener::bind(at)?;
        rt::spawn(async move {
            http::serve_on(listener, Default::default(), &async |_, c| events(c)).await.unwrap();
        });
        let io = client::dial(&at.ip().to_string(), at.port()).await?;
        let mut stream = client::send(io, b"GET /events HTTP/1.1\r\nhost: localhost\r\n\r\n").await?;
        assert_eq!(stream.status, 200);
        for initial in [true, false] {
            if !initial { add(&mut db).await?; }
            let mut event = Vec::new();
            while !event.ends_with(b"\n\n") {
                event.extend_from_slice(stream.next().await?.expect("stream ended before event"));
            }
            assert_eq!(event, b"data: reload\n\n");
        }
        Ok(())
    });
}
```

### Listener with a Topic

Use a `Listener` when you want to keep listening or listen to several channels on one connection. `Listener::connect` completes `LISTEN` before returning. Start its forwarding task before accepting clients. `Listener::run` forwards into an `Rc<Topic>` on one loop and sends an empty hint after reconnect. The browser uses the same event handler as in the Feed example.

<!-- file: examples/live_updates.rs -->
```rust
//! Commit a change, forward NOTIFY to a Topic, and send an event to the browser.
use mote::{client, http::{self, Body, Ctx, Reply}, rt::{self, Topic}};
use mote_pg::{self as pg, Error, Listener, Pg};
use std::{net::TcpListener, rc::Rc};

// This server has one loop. Listener::run takes an Rc on that loop.
thread_local!(static CHANGES: Rc<Topic> = Rc::new(Topic::new()));

async fn add(db: &mut Pg, channel: &str) -> Result<(), Error> {
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO items DEFAULT VALUES", &[], |_| {}).await?;
    tx.notify(channel, "").await?;
    tx.commit().await
}

fn events(c: &Ctx) -> Reply {
    let changes = CHANGES.with(Rc::clone);
    let out = c.stream();
    let mut seen = changes.seq();
    let body = Body::Stream(Box::pin(async move {
        if out.closed() { return Ok(()); }
        // Refresh on connect as well as after each write or listener reconnect.
        out.send(b"data: reload\n\n").await?;
        while changes.next(&mut seen, &out).await.is_some() {
            out.send(b"data: reload\n\n").await?;
        }
        Ok(())
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

#[test]
fn a_committed_change_reaches_the_stream() {
    pg::test::run(async |schema| {
        let mut db = schema.connect().await?;
        db.batch("CREATE TABLE items (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY)").await?;
        let channel = schema.name(); // LISTEN channels are database-wide, even in a test schema.
        let listener = Listener::connect(schema.url(), channel).await?;
        rt::spawn(listener.run(CHANGES.with(Rc::clone)));

        let at = mote::test::address();
        let socket = TcpListener::bind(at)?;
        rt::spawn(async move {
            http::serve_on(socket, Default::default(), &async |_, c| events(c)).await.unwrap();
        });
        let io = client::dial(&at.ip().to_string(), at.port()).await?;
        let mut stream = client::send(io, b"GET /events HTTP/1.1\r\nhost: localhost\r\n\r\n").await?;
        assert_eq!(stream.status, 200);
        read_reload(&mut stream).await?;
        add(&mut db, channel).await?;
        read_reload(&mut stream).await?;
        Ok(())
    });
}

async fn read_reload(stream: &mut client::Response<rt::Io>) -> std::io::Result<()> {
    let mut event = Vec::new();
    while !event.ends_with(b"\n\n") {
        event.extend_from_slice(stream.next().await?.expect("stream ended before event"));
    }
    assert_eq!(event, b"data: reload\n\n");
    Ok(())
}

#[cfg(test)]
mod feed;
#[cfg(test)]
mod watched_documents;
```

<!-- section: jobs | Enqueue durable work, choose a worker and handle retries. -->
## Jobs

Delivery is at least once: a job whose worker died, or overran its lease, runs again. A failed job runs again after 1, 2, 4, ... seconds (at most an hour) until `max_attempts`, a lease that ran out counting as an attempt,, then stays in `_mote_jobs` with `failed_at` set. `run_at` delays a job. A row inserted by hand also needs `NOTIFY mote_jobs`, or it waits for the next check.

| Worker | Holds | Hears of another process's job |
| --- | --- | --- |
| `Worker::new` | nothing while waiting | at its next check: within `check_every`, a minute unless said |
| `Worker::connect` | one listening connection | at once |
| `Listener::worker` | shares the listener's | at once |

All three hear of this process's jobs when the enqueueing transaction commits, and wake when the next delayed job is due. The check also picks up jobs whose worker died (after the lease). Choose a listening worker when a job from another process must start at once; otherwise `new`, with a shorter `check_every` if a minute is too long. Each check is two small queries, and under a minute apart they keep a pooled connection open when the idle limit is longer than the interval.

<!-- file: examples/jobs.rs -->
```rust
//! Background work that is enqueued with the write that causes it, retried when it fails, and
//! run by a worker that holds no connection while there is nothing to do.
use mote::{
    json,
    log::{self, F},
    rt,
};
use mote_pg::{self as pg, Error, Param, jobs};
use std::time::Duration;

/// In an app: `jobs::SCHEMA` copied into a migration, beside the app's own tables.
const TABLES: &str = "CREATE TABLE accounts (email text PRIMARY KEY)";

/// The account and its welcome mail commit together: either both happen or neither.
async fn sign_up(email: &str) -> Result<(), Error> {
    let mut db = pg::get().await?;
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO accounts (email) VALUES ($1)", &[Param::Text(email)], |_| {}).await?;
    let mut payload = Vec::new(); // jsonb
    json::str(&mut payload, email.as_bytes());
    let payload = String::from_utf8_lossy(&payload);
    // None: run now. 5: attempts in all.
    jobs::enqueue(&mut tx, &payload, None, 5).await?;
    tx.commit().await
}

/// Stands for the slow or unreliable part. A job can run twice, so this must be safe to repeat.
async fn send_welcome(payload: &str) -> Result<(), &'static str> {
    if payload.ends_with(".invalid\"") { Err("no such domain") } else { Ok(()) }
}

/// Runs one job and records how it went. Take a connection after the slow part, not before.
async fn handle(job: jobs::Job) -> Result<(), Error> {
    let sent = send_welcome(&job.payload).await;
    let mut db = pg::get().await?;
    match sent {
        Ok(()) => job.complete(&mut db).await?,
        Err(why) => {
            log::event("error", "job failed", &[("id", F::N(job.id)), ("error", F::S(why))]);
            // Runs again after 1, 2, 4, ... seconds; after the last attempt it stays, marked failed.
            job.fail(&mut db).await?
        }
    };
    Ok(())
}

/// The worker loop: one job at a time until the app stops.
async fn work(mut worker: jobs::Worker) -> Result<(), Error> {
    while let Some(job) = worker.next().await? {
        let _live = rt::live(); // shutdown waits (up to 4 s) for the job in hand
        if let Err(e) = handle(job).await {
            // The database was gone for a moment. The lease runs out, and then the job runs again.
            log::event("error", "job not settled", &[("error", F::S(&e.to_string()))]);
        }
    }
    Ok(())
}

/// In the app's `serve`.
fn start() -> Result<jobs::Worker, Error> {
    // The lease must outlast the slowest job: after it the job is handed out again. The worker takes
    // its connections from the pool. It hears of this process's jobs when they commit and of other
    // processes' jobs within a minute: `check_every` changes that.
    jobs::Worker::new(Duration::from_secs(60))
}
// The app then does: rt::spawn(async move { if let Err(e) = work(worker).await { /* log */ } })

async fn count(sql: &'static str) -> Result<i64, Error> {
    let mut n = 0;
    pg::get().await?.query(sql, &[], |mut row| n = row.int8().ok().flatten().unwrap_or_default()).await?;
    Ok(n)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        schema.connect().await?.batch(&format!("{}{TABLES}", jobs::SCHEMA)).await?;
        pg::configure(schema.url().to_owned().leak(), 2);
        let mut worker = start()?;

        sign_up("ada@example.org").await?;
        assert!(sign_up("ada@example.org").await.is_err()); // and no second job
        handle(worker.next().await?.unwrap()).await?;
        assert_eq!(count("SELECT count(*) FROM _mote_jobs").await?, 0);

        sign_up("bob@example.invalid").await?;
        handle(worker.next().await?.unwrap()).await?;
        assert_eq!(count("SELECT count(*) FROM _mote_jobs WHERE attempts = 1 AND run_at > now()").await?, 1);
        Ok(())
    });
    // `work` is `handle` in a loop that ends at shutdown.
    let _ = work;
}
```
