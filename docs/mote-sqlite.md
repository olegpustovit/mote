# mote-sqlite

SQLite for an app that runs as one process on one server and keeps its state in a file. One connection writes, a few read, and all of it happens off the loop. With nothing to do it has no thread and keeps little but the schema in memory. Use [mote-pg](mote-pg.md) when several copies of an app share their data.

```toml
mote-sqlite = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.3" }
```

- An answered write is on the disk: the log is flushed at each commit. That flush is most of a write's time, so put writes that belong together in one transaction.
- Writes run one at a time in the order they were asked for. `read` sees every write that was answered before, and cannot write.
- A queued operation runs to its end even if its request is dropped. Keep operations short: a slow write holds up all others.
- End a transaction inside the operation that began it. One that is left open is rolled back and answered with `Error::Unfinished`.
- Use `prepare_cached` for statements that run often. Connections keep their statements until they are idle.
- After a panic the writer gets a new connection, and the setup given to `open` runs on it. Set up hooks there, never in an operation.
- `migrate` takes the full history each time. Never edit a version that has run.
- To copy a live database, use `VACUUM INTO` or rusqlite's `backup` feature in an operation. Copying the file alone loses what is still in the log.
- SQL is not checked at build time as it is with `mote sql`. Test every statement.

rusqlite builds SQLite with much that apps hardly use. These settings make the binary about 800 KB smaller and lose nothing in speed. They leave out full-text search (FTS), R-trees and loadable extensions, so drop the flag of anything you need. Keep FTS and R-trees if you run `quick_check` on databases of other apps: without those modules it passes over such tables, damaged or not.

In `.cargo/config.toml`:

```toml
[env]
LIBSQLITE3_FLAGS = "-USQLITE_ENABLE_API_ARMOR -USQLITE_ENABLE_COLUMN_METADATA -USQLITE_ENABLE_DBSTAT_VTAB -USQLITE_ENABLE_FTS3 -USQLITE_ENABLE_FTS3_PARENTHESIS -USQLITE_ENABLE_FTS5 -USQLITE_ENABLE_LOAD_EXTENSION -USQLITE_ENABLE_RTREE -USQLITE_ENABLE_STAT4 -USQLITE_SOUNDEX -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_OMIT_DEPRECATED -DSQLITE_OMIT_SHARED_CACHE -DSQLITE_DEFAULT_MEMSTATUS=0"
```

In `Cargo.toml`:

```toml
[profile.release.package.libsqlite3-sys]
opt-level = "s"
```

<!-- section: signatures | Look up how to open, read, write and migrate. -->
- `keep_writer: false` closes the writer too when idle, which frees the schema. In an app with 159 tables, indexes and triggers that took the heap in use from 1.13 MB to 0.79 MB. The first write after a rest then takes about 7 ms instead of 2, because the file is opened and `setup` runs again. Find out what wakes the database first: one poll every few seconds keeps it open.

## Signatures

```rust
pub struct Options { pub readers: usize, pub queue: usize, pub cache_kib: u32, pub idle: Duration, pub keep_writer: bool, pub busy: Duration } // 2, 32, 512, 5 s, true, 500 ms
impl Db { // Clone
    // Blocks: call it before serving. setup runs on the connection that writes.
    pub fn open<E: From<Error> + Display>(path: &Path, options: Options, setup: impl FnMut(&mut Connection) -> Result<(), E> + Send + 'static) -> Result<Self, E>;
    pub async fn write<T, E: From<Error>>(&self, f: impl FnOnce(&mut Connection) -> Result<T, E> + Send + 'static) -> Result<T, E>;
    pub async fn read<T, E: From<Error>>(&self, f: impl FnOnce(&mut Connection) -> Result<T, E> + Send + 'static) -> Result<T, E>;
}
pub fn migrate(c: &mut Connection, files: &[(i64, &str)]) -> Result<i64, Error>; // the version it is at
pub enum Error { Sqlite(rusqlite::Error), Panicked, Unfinished, Setup(String), Thread(io::Error), Migration(String) }
pub use rusqlite;
```

`queue` limits how many writes wait at once, and as many reads. Callers beyond that wait outside and give up their turn if they are dropped. The `hooks` feature adds rusqlite's update, commit and log hooks. A log hook of your own replaces SQLite's automatic checkpoint, so it has to run one.

<!-- section: example | Copy a store with migrations, a transaction and a test. -->
## Example

<!-- file: examples/sqlite.rs -->
```rust
//! Accounts in one SQLite file: migrations, cached statements and a transaction.
use mote_sqlite::{Db, Error, Options, migrate, rusqlite::OptionalExtension};
use std::path::Path;

// An app includes its files: (1, include_str!("../migrations/0001_init.sql")).
const MIGRATIONS: &[(i64, &str)] = &[(1, "CREATE TABLE accounts(name TEXT PRIMARY KEY, cents INTEGER NOT NULL CHECK (cents >= 0)) STRICT")];

#[derive(Clone)]
pub struct Store(Db);
impl Store {
    pub fn open(path: &Path) -> Result<Self, Error> {
        Ok(Self(Db::open(path, Options::default(), |c| migrate(c, MIGRATIONS).map(drop))?))
    }
    pub async fn add(&self, name: String, cents: i64) -> Result<(), Error> {
        self.0.write(move |c| Ok(c.prepare_cached("INSERT INTO accounts VALUES(?1, ?2)")?.execute((name, cents)).map(drop)?)).await
    }
    pub async fn cents(&self, name: String) -> Result<Option<i64>, Error> {
        self.0.read(move |c| Ok(c.prepare_cached("SELECT cents FROM accounts WHERE name = ?1")?.query_row([name], |r| r.get(0)).optional()?)).await
    }
    /// Both accounts change or neither does. False if one is missing. The CHECK refuses more than there is.
    pub async fn pay(&self, from: String, to: String, cents: i64) -> Result<bool, Error> {
        self.0.write(move |c| {
            // Dropped without commit, it is rolled back.
            let t = c.transaction()?;
            for (name, change) in [(from, -cents), (to, cents)] {
                if t.prepare_cached("UPDATE accounts SET cents = cents + ?2 WHERE name = ?1")?.execute((name, change))? == 0 { return Ok(false) }
            }
            t.commit()?;
            Ok(true)
        }).await
    }
}

#[test]
fn a_payment_happens_whole_or_not_at_all() {
    let file = std::env::temp_dir().join(format!("accounts-{}.db", std::process::id()));
    let store = Store::open(&file).unwrap();
    mote::rt::run(async move {
        let s = |name: &str| name.to_owned();
        store.add(s("ann"), 500).await.unwrap();
        store.add(s("bob"), 0).await.unwrap();
        assert!(store.pay(s("ann"), s("bob"), 200).await.unwrap());
        assert!(!store.pay(s("ann"), s("nobody"), 200).await.unwrap());
        assert!(store.pay(s("ann"), s("bob"), 900).await.is_err());
        assert_eq!((store.cents(s("ann")).await.unwrap(), store.cents(s("bob")).await.unwrap()), (Some(300), Some(200)));
        mote::rt::stop();
    }).unwrap();
    std::fs::remove_file(file).unwrap();
}
```
