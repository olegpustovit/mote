//! Isolated PostgreSQL schemas for application tests. Enable the test feature to use this module.
use crate::{Error, Param, Pg};
use mote::rt;
use std::{future::poll_fn, panic::{AssertUnwindSafe, catch_unwind, resume_unwind}, sync::{Mutex, atomic::{AtomicU64, Ordering::Relaxed}}, task::Poll, time::{SystemTime, UNIX_EPOCH}};

static SERIAL: AtomicU64 = AtomicU64::new(0);
static RUNTIME: Mutex<()> = Mutex::new(());

// Test-only cap. PostgreSQL releases these slots on commit, rollback or process death.
// Use the two-int namespace so they cannot collide with the schema's bigint lock.
pub(crate) const LOCK_MIGRATION_SLOT: &str = "DO $mote$ BEGIN
    IF pg_catalog.current_schema() LIKE 'mote#_test#_%' ESCAPE '#' THEN
        LOOP
            EXIT WHEN EXISTS (SELECT 1 FROM pg_catalog.generate_series(1, 4) AS slot
                WHERE pg_catalog.pg_try_advisory_xact_lock(7236002, slot));
            PERFORM pg_catalog.pg_sleep(0.005);
        END LOOP;
    END IF;
END $mote$";

/// Runs a large test fixture's DDL in one transaction, using the same slots as test migrations.
/// Use this instead of a raw batch to load fixtures with many tables or indexes in parallel.
/// The SQL must not issue its own transaction control commands.
pub async fn fixture(pg: &mut Pg, sql: &str) -> Result<(), Error> {
    let mut tx = pg.transaction().await?;
    let result = async {
        tx.batch(LOCK_MIGRATION_SLOT).await?;
        // SPI refuses transaction control inside the fixture, preserving the slot until the end.
        let mut tags = (0..).map(|i| format!("$fixture{i}$")).filter(|tag| !sql.contains(tag));
        let (body, literal) = (tags.next().unwrap(), tags.next().unwrap());
        tx.batch(&format!("DO {body}BEGIN EXECUTE {literal}{sql}{literal}; END{body}")).await?;
        Ok(())
    }.await;
    match result {
        Ok(()) => tx.commit().await,
        Err(e) => { let _ = tx.rollback().await; Err(e) }
    }
}

/// A unique schema in an existing test database. All connections start with its search_path.
pub struct Schema { url: String, name: String }
impl Schema {
    pub async fn create(url: &str) -> Result<Self, Error> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let name = format!("mote_test_{}_{stamp}_{}", std::process::id(), SERIAL.fetch_add(1, Relaxed));
        Pg::connect(url).await?.batch(&format!("CREATE SCHEMA {name}")).await?;
        Ok(Self { url: format!("{url}?search_path={name}"), name })
    }
    pub fn name(&self) -> &str { &self.name }
    /// A URL whose connections start in this schema: give it to `configure`, a `Listener` or a
    /// `Worker` and they work on the test's own tables.
    pub fn url(&self) -> &str { &self.url }
    pub async fn connect(&self) -> Result<Pg, Error> { Pg::connect(&self.url).await }
    pub async fn drop_schema(self) -> Result<(), Error> {
        drop_named_schema(&mut self.connect().await?, &self.name).await
    }
}

async fn drop_named_schema(pg: &mut Pg, schema: &str) -> Result<(), Error> {
    loop {
        let mut drops = String::new();
        // Drop leaf relations first. CASCADE handles views, owned sequences and foreign keys;
        // the final DROP removes types, functions and any other objects still in the schema.
        pg.query("SELECT format('DROP %s IF EXISTS %I.%I CASCADE;', CASE c.relkind
                    WHEN 'f' THEN 'FOREIGN TABLE' WHEN 'v' THEN 'VIEW'
                    WHEN 'm' THEN 'MATERIALIZED VIEW' WHEN 'S' THEN 'SEQUENCE' ELSE 'TABLE' END,
                    n.nspname, c.relname)
                  FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                  WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'f', 'v', 'm', 'S')
                    AND NOT EXISTS (SELECT FROM pg_catalog.pg_inherits WHERE inhparent = c.oid)
                    AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend WHERE classid = 'pg_catalog.pg_class'::regclass
                        AND objid = c.oid AND (deptype IN ('e', 'i') OR (c.relkind = 'S' AND deptype = 'a')))
                  ORDER BY CASE c.relkind WHEN 'v' THEN 0 WHEN 'm' THEN 0 WHEN 'S' THEN 2 ELSE 1 END, c.oid
                  LIMIT 4", &[Param::Text(schema)], |mut row| drops.push_str(row.text().unwrap().unwrap())).await?;
        if drops.is_empty() { break; }
        pg.batch(&drops).await?;
    }
    let name = schema.replace('"', "\"\"");
    pg.batch(&format!("DROP SCHEMA IF EXISTS \"{name}\" CASCADE")).await?;
    Ok(())
}

/// Cleans schemas left by a test process that has been killed and reaped by the caller.
/// Call only after all of its children using the schemas have been stopped too.
pub async fn reap_test_schemas(url: &str, pid: u32) -> Result<(), Error> {
    let mut pg = Pg::connect(url).await?;
    let mut names = Vec::new();
    pg.query("SELECT nspname::text FROM pg_catalog.pg_namespace WHERE nspname ~ $1",
        &[Param::Text(&format!("^mote_test_{pid}_[0-9]+_[0-9]+$"))],
        |mut row| names.push(row.text().unwrap().unwrap().to_owned())).await?;
    for name in names { drop_named_schema(&mut pg, &name).await?; }
    Ok(())
}

/// The database tests use: MOTE_TEST_URL, or the local lab's with MOTE_DB (default mote_pg).
pub fn database_url() -> String {
    std::env::var("MOTE_TEST_URL").unwrap_or_else(|_| {
        let database = std::env::var("MOTE_DB").unwrap_or_else(|_| "mote_pg".into());
        format!("postgres://postgres:lab@127.0.0.1:55432/{database}")
    })
}

/// Runs a test in a fresh mote runtime and cleans the schema even if the test panics.
/// MOTE_TEST_URL overrides the local lab URL. MOTE_DB overrides its database (default mote_pg).
/// Await any work using the schema before returning from the closure.
pub fn run(test: impl AsyncFnOnce(&Schema) -> Result<(), Error> + Send + 'static) {
    run_with(|| {}, test);
}
pub(crate) fn run_with(setup: impl FnOnce() + Send + 'static, test: impl AsyncFnOnce(&Schema) -> Result<(), Error> + Send + 'static) {
    let _guard = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    let result = std::thread::spawn(move || {
        setup();
        let url = database_url();
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        rt::run(async move {
            let result = async {
                let schema = Schema::create(&url).await?;
                let outcome = {
                    let mut future = std::pin::pin!(test(&schema));
                    poll_fn(|cx| match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
                        Ok(result) => result.map(Ok),
                        Err(panic) => Poll::Ready(Err(panic)),
                    }).await
                };
                crate::pool::clear_idle();
                let cleanup = schema.drop_schema().await;
                Ok::<_, Error>((outcome, cleanup))
            }.await;
            let _ = send.send(result);
            // SAFETY: raise sends SIGTERM to this thread, where rt::run blocks it and receives it through signalfd.
            unsafe extern "C" { fn raise(sig: i32) -> i32; }
            unsafe { raise(15); }
        }).expect("start PostgreSQL test runtime");
        match receive.recv().expect("PostgreSQL test runtime stopped before completion").expect("set up PostgreSQL test schema") {
            (Err(panic), _) => resume_unwind(panic),
            (Ok(outcome), cleanup) => { outcome.expect("PostgreSQL test"); cleanup.expect("drop PostgreSQL test schema"); }
        }
    }).join();
    if let Err(panic) = result { resume_unwind(panic); }
}

#[cfg(test)]
mod upstream;
#[cfg(test)]
mod cases;
#[cfg(test)]
mod quiet;
#[cfg(test)]
mod rollback;

#[cfg(test)]
mod stress;
