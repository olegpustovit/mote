# mote-pg

A PostgreSQL client, a small pool, migrations, notifications and durable jobs, on the engine's one thread. Plaintext only: the database is on the same host or private network.

```toml
mote-pg = { git = "https://github.com/olegpustovit/mote", tag = "v0.1.0", features = ["listen"] }
[dev-dependencies]
mote-pg = { git = "https://github.com/olegpustovit/mote", tag = "v0.1.0", features = ["test"] }
```

| Feature | Adds |
| --- | --- |
| `listen` | `Listener`, `Pg::notify` |
| `jobs` | `jobs`, `Listener::worker` (includes `listen`) |
| `test` | `test`, a schema per test |
| `saslprep` | non-ASCII passwords |

Apps usually do not write queries by hand: [`mote sql`](cli.md#sql) generates typed functions from `.sql` files.

## Signatures

```rust
pub fn configure(url: &'static str, max: usize);   // once, before the first get
pub async fn get() -> Result<Conn, Error>;         // Conn derefs to Pg; waits 10 s at most
pub async fn migrate(pg: &mut Pg, files: &[(i64, &str)]) -> Result<i64, Error>; // the whole history
pub fn sha256(input: &[u8]) -> [u8; 32];
pub fn hmac_sha256(key: &[u8], input: &[u8]) -> [u8; 32];

impl Pg {
    // postgres://user:password@host:port/db, optionally ?search_path=name
    pub async fn connect(url: &str) -> Result<Pg, Error>;
    pub async fn connect_unix(socket: &Path, user: &str, password: &str, database: &str) -> Result<Pg, Error>;
    pub async fn query(&mut self, sql: &'static str, params: &[Param<'_>], f: impl FnMut(Row<'_>)) -> Result<u32, Error>; // rows
    pub async fn batch(&mut self, sql: &str) -> Result<u32, Error>; // several statements, no parameters
    pub async fn transaction(&mut self) -> Result<Transaction<'_>, Error>;
    pub async fn notify(&mut self, channel: &str, payload: &str) -> Result<(), Error>; // on commit
    pub async fn describe(&mut self, sql: &str) -> Result<Description, Error>;
    pub fn healthy(&self) -> bool;
}
impl Transaction<'_> {             // derefs to Pg; dropped unfinished, it closes the connection
    pub async fn commit(self) -> Result<(), Error>;
    pub async fn rollback(self) -> Result<(), Error>;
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
impl Listener {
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
    pub async fn connect(url: &str, lease: Duration) -> Result<Worker, Error>; // a jobs-only process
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

## Things to know

- `query` takes a `&'static str` and prepares it once per connection. Build no SQL at runtime; pass parameters.
- A pooled connection that sat idle for 5 s is closed. `configure` sets the limit; two is plenty for a small app.
- A query is stopped after 4 s. A migration is not, but the app serves nothing until it is done: build an index on a large table with care.
- A migration that has run is checksummed: change the schema with a new one.
- Notifications sent while a listener is disconnected are lost. After it reconnects, `run` publishes one empty message: reload.

## Queries

<!-- file: examples/pg.rs -->
```rust
//! Migrations, queries, a transaction, a unique violation and notifications.
use mote_pg::{self as pg, Error, Listener, Param};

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
        let mut listener = Listener::connect(schema.url(), "changes").await?;

        let Added::Id(id) = add("tea", "4.50").await? else { panic!("expected a new product") };
        assert_eq!(add("tea", "9.00").await?, Added::NameTaken);
        assert_eq!(names_below("5").await?, ["tea 4.50"]);
        assert_eq!(listener.next().await?, id.to_string());

        let error = pg::get().await?.batch("SELECT nothing").await.unwrap_err();
        assert_eq!((error.sqlstate(), error.position()), (Some("42703"), Some(8)));
        Ok(())
    });
}
```

## Jobs

Delivery is at least once: a job whose worker died, or overran its lease, runs again. A failed job runs again after 1, 2, 4, ... seconds (at most 4,096) until `max_attempts`, then stays in `_mote_jobs` with `failed_at` set. `run_at` delays a job. A row inserted by hand also needs `NOTIFY mote_jobs`, or it waits for the next check.

**Connections.** A `Listener` holds one PostgreSQL connection, and so does a `Worker::connect`. `Listener::worker` shares the listener's, so an app with live updates and jobs keeps one listening connection; its claims go over the pool.

**Idle cost.** A waiting worker wakes on a notification, when the next delayed job is due, and otherwise once a minute, running two small queries. A shared worker's once-a-minute check usually finds the pool empty and so opens a new connection (TCP and password exchange); `Worker::connect` uses the one it has.

<!-- file: examples/jobs.rs -->
```rust
//! Background work that is enqueued with the write that causes it, retried when it fails, and
//! heard of over the same listening connection as the app's live updates.
use mote::{
    json,
    log::{self, F},
    rt::{self, Topic},
};
use mote_pg::{self as pg, Error, Listener, Param, jobs};
use std::{rc::Rc, time::Duration};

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

/// In the app's `serve`: one connection listens both for live updates and for jobs.
async fn start(url: &str, heard: Rc<Topic>) -> Result<jobs::Worker, Error> {
    let mut listener = Listener::connect(url, "changes").await?;
    // The lease must outlast the slowest job: after it the job is handed out again.
    let worker = listener.worker(Duration::from_secs(60)).await?;
    // The worker hears of jobs only while the listener runs.
    rt::spawn(listener.run(heard));
    Ok(worker)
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
        let mut worker = start(schema.url(), Rc::default()).await?;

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
