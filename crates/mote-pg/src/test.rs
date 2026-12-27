//! Isolated PostgreSQL schemas for application tests. Enable the test feature to use this module.
use crate::{Error, Pg};
use mote::rt;
use std::{future::poll_fn, panic::{AssertUnwindSafe, catch_unwind, resume_unwind}, sync::{Mutex, atomic::{AtomicU64, Ordering::Relaxed}}, task::Poll, time::{SystemTime, UNIX_EPOCH}};

static SERIAL: AtomicU64 = AtomicU64::new(0);
static RUNTIME: Mutex<()> = Mutex::new(());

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
        Pg::connect(&self.url).await?.batch(&format!("DROP SCHEMA {} CASCADE", self.name)).await?;
        Ok(())
    }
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
