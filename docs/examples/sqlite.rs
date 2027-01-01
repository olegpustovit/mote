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
