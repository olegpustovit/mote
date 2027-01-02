//! SQLite for apps that keep their state in one file: one connection that writes, a few that read, all off the loop.
//!
//! An idle database has no thread. Its readers are closed, and the writer's connection keeps little but the schema.
mod migrate;
mod pool;

pub use migrate::migrate;
pub use rusqlite;

use pool::Pool;
use rusqlite::{Connection, OpenFlags};
use std::{fmt::Display, io, path::Path, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Connections that read at one time. Each is opened when the ones there are busy.
    pub readers: usize,
    /// Operations that wait for the writer, and as many again for the readers. Further callers wait their turn outside.
    pub queue: usize,
    /// Pages each connection may keep in memory, in KiB.
    pub cache_kib: u32,
    /// How long without work before readers close and the writer lets go of its pages.
    pub idle: Duration,
    /// Whether the writer's connection outlives its thread. Closing it frees the schema too, a few hundred KB in an app with
    /// many tables. The first write, and the first after each rest, then opens the file again and repeats `setup`, so
    /// keep nothing in the connection, such as a temporary table.
    pub keep_writer: bool,
    /// How long SQLite waits for a lock that another process holds.
    pub busy: Duration,
}
impl Default for Options {
    fn default() -> Self {
        Self { readers: 2, queue: 32, cache_kib: 512, idle: Duration::from_secs(5), keep_writer: true, busy: Duration::from_millis(500) }
    }
}

#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    /// The operation panicked, and its transaction was rolled back. The next one gets a new connection.
    Panicked,
    /// No thread could be started.
    Thread(io::Error),
    /// The operation left a transaction open, so nothing in it was kept.
    Unfinished,
    /// After a panic the setup failed on the new connection of the writer. It is tried again for the next operation.
    Setup(String),
    /// An applied migration was edited or is missing from the list, or the database is from a newer version.
    Migration(String),
}
impl From<rusqlite::Error> for Error { fn from(e: rusqlite::Error) -> Self { Error::Sqlite(e) } }
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "database: {e}"),
            Error::Panicked => f.write_str("a database operation panicked"),
            Error::Unfinished => f.write_str("a database operation left its transaction open; it was rolled back"),
            Error::Setup(e) => write!(f, "database setup: {e}"),
            Error::Thread(e) => write!(f, "database thread: {e}"),
            Error::Migration(e) => write!(f, "migration: {e}"),
        }
    }
}
impl std::error::Error for Error {}

/// A database file. Clones share it.
#[derive(Clone)]
pub struct Db { writer: Arc<Pool>, readers: Arc<Pool> }

impl Db {
    /// Opens or creates the file in WAL mode, and runs `setup` on the writer, for example [`migrate`]. The same connection
    /// writes until the last clone is gone, unless an operation panics or [`Options::keep_writer`] is off; `setup` then
    /// runs on the one that replaces it.
    /// This blocks: call it before serving, or in `rt::blocking`.
    pub fn open<E: From<Error> + Display>(path: &Path, options: Options, mut setup: impl FnMut(&mut Connection) -> Result<(), E> + Send + 'static) -> Result<Self, E> {
        let file = path.to_owned();
        let first = writer(&file, options).map_err(E::from).and_then(|mut c| { setup(&mut c)?; Ok(c) })?;
        let again = move || { let mut c = writer(&file, options)?; setup(&mut c).map_err(|e| Error::Setup(e.to_string()))?; Ok(c) };
        let file = path.to_owned();
        Ok(Self {
            writer: Pool::new(1, options, options.keep_writer.then_some(first), Box::new(again)),
            readers: Pool::new(options.readers.max(1), options, None, Box::new(move || reader(&file, options))),
        })
    }

    /// Runs `f` on the connection that writes, after the writes that were asked for earlier. Once its turn in the queue
    /// has come it runs to its end, also if the caller is dropped. Use a transaction for more than one statement, and
    /// end it in `f`: one that is left open is rolled back, and the answer is [`Error::Unfinished`].
    pub async fn write<T: Send + 'static, E: From<Error> + Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> Result<T, E> + Send + 'static) -> Result<T, E> {
        self.writer.call(f).await
    }

    /// Runs `f` on a connection that cannot write. It sees every write that was answered before.
    pub async fn read<T: Send + 'static, E: From<Error> + Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> Result<T, E> + Send + 'static) -> Result<T, E> {
        self.readers.call(f).await
    }
}

fn prepare(c: &Connection, o: Options) -> rusqlite::Result<()> {
    c.busy_timeout(o.busy)?;
    c.pragma_update(None, "foreign_keys", true)?;
    c.pragma_update(None, "cache_size", -i64::from(o.cache_kib))
}
fn writer(path: &Path, o: Options) -> Result<Connection, Error> {
    let c = Connection::open(path)?;
    prepare(&c, o)?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    // In WAL mode the default can lose the last commits in a power cut.
    c.pragma_update(None, "synchronous", "FULL")?;
    // One large transaction would otherwise leave a log of its size behind for good.
    c.pragma_update(None, "journal_size_limit", 4 << 20)?;
    Ok(c)
}
fn reader(path: &Path, o: Options) -> Result<Connection, Error> {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    prepare(&c, o)?;
    Ok(c)
}

#[cfg(test)]
mod tests;
