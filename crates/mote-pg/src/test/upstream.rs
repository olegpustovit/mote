//! Review of command counts, startup settings, owned transactions and adopt.
use super::{run, run_with};
use crate::{Error, OwnedTransaction, Param, Pg, WAIT, adopt, configure, get, migrate, rt, settings};
use std::{future::{Future, poll_fn}, pin::pin, task::Poll, time::Duration};

const FILES: [(i64, &str); 3] = [
    (1, "CREATE TABLE kept (id int PRIMARY KEY)"), (2, "INSERT INTO kept VALUES (2)"), (3, "INSERT INTO kept VALUES (3)"),
];
const LOCK: &str = "SELECT pg_catalog.pg_advisory_xact_lock(7236001)";

/// Polls at most `most` times, then drops the future. None if it was not done by then.
async fn cut<F: Future>(most: usize, f: F) -> Option<F::Output> {
    let mut f = Box::pin(f);
    let mut polls = 0;
    poll_fn(|cx| {
        if polls == most { return Poll::Ready(None); }
        polls += 1;
        match f.as_mut().poll(cx) {
            Poll::Ready(v) => Poll::Ready(Some(v)),
            Poll::Pending if polls == most => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }).await
}
async fn both<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut x, mut y) = (None, None);
    poll_fn(|cx| {
        if x.is_none() && let Poll::Ready(v) = a.as_mut().poll(cx) { x = Some(v); }
        if y.is_none() && let Poll::Ready(v) = b.as_mut().poll(cx) { y = Some(v); }
        if x.is_some() && y.is_some() { Poll::Ready(()) } else { Poll::Pending }
    }).await;
    (x.unwrap(), y.unwrap())
}
/// Runs both while a third connection holds the migrate lock, so that each waits for it.
async fn behind_the_lock<A, B>(lock: &mut Pg, a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B) {
    let mut tx = lock.transaction().await.unwrap();
    tx.batch(LOCK).await.unwrap();
    both(both(a, b), async {
        rt::sleep(Duration::from_millis(300)).await;
        tx.commit().await.unwrap();
    }).await.0
}
async fn versions(pg: &mut Pg) -> Vec<i64> {
    let mut v = Vec::new();
    pg.query("SELECT version FROM _lean_migrations ORDER BY version", &[], |mut r| v.push(r.int8().unwrap().unwrap())).await.unwrap();
    v
}
fn repeatable_read() { settings(&[("default_transaction_isolation", "repeatable read")]); }

#[test]
fn two_migrations_at_once_when_transactions_are_repeatable_read() {
    run_with(repeatable_read, async |schema| {
        let (mut a, mut b, mut c) = (schema.connect().await?, schema.connect().await?, schema.connect().await?);
        // The table of the history exists, as on every start but the first.
        assert_eq!(migrate(&mut a, &FILES[..1]).await?, 1);
        let (x, y) = behind_the_lock(&mut c, migrate(&mut a, &FILES), migrate(&mut b, &FILES)).await;
        assert!(matches!((&x, &y), (Ok(3), Ok(3))), "{x:?} {y:?}");
        Ok(())
    });
}

#[test]
fn two_adopts_at_once_when_transactions_are_repeatable_read() {
    run_with(repeatable_read, async |schema| {
        let (mut a, mut b, mut c) = (schema.connect().await?, schema.connect().await?, schema.connect().await?);
        a.batch(FILES[0].1).await?;
        let (x, y) = behind_the_lock(&mut c, adopt(&mut a, &FILES, 1), adopt(&mut b, &FILES, 1)).await;
        assert!(x.is_ok() && y.is_ok(), "{x:?} {y:?}");
        Ok(())
    });
}

#[test]
fn adopt_beside_a_migrate_keeps_one_whole_history() {
    run(async |schema| {
        for adopt_first in [true, false] {
            let (mut a, mut b, mut c) = (schema.connect().await?, schema.connect().await?, schema.connect().await?);
            c.batch("DROP TABLE IF EXISTS kept, _lean_migrations; CREATE TABLE kept (id int PRIMARY KEY); INSERT INTO kept VALUES (2)").await?;
            let (adopted, migrated) = behind_the_lock(&mut c, async {
                if !adopt_first { rt::sleep(Duration::from_millis(100)).await; }
                adopt(&mut a, &FILES, 2).await
            }, async {
                if adopt_first { rt::sleep(Duration::from_millis(100)).await; }
                migrate(&mut b, &FILES).await
            }).await;
            adopted?;
            assert_eq!(migrated.is_ok(), adopt_first, "{migrated:?}");
            assert_eq!(versions(&mut c).await, if adopt_first { vec![1, 2, 3] } else { vec![1, 2] });
            assert_eq!(migrate(&mut b, &FILES).await?, 3);
            assert_eq!((a.wait, b.wait), (WAIT, WAIT));
            assert_eq!(c.query("SELECT id FROM kept", &[], |_| {}).await?, 2);
        }
        Ok(())
    });
}

#[test]
fn an_adopt_cut_at_any_poll_leaves_nothing_or_everything() {
    run(async |schema| {
        let mut other = schema.connect().await?;
        for polls in 1..200 {
            other.batch("DROP TABLE IF EXISTS _lean_migrations").await?;
            let mut pg = schema.connect().await?;
            let done = cut(polls, adopt(&mut pg, &FILES, 3)).await;
            assert!(pg.state != crate::State::Idle || pg.wait == WAIT, "no time limit after {polls} polls");
            let mut tx = other.transaction().await?;
            tx.batch(LOCK).await?;
            tx.commit().await?;
            let mut n = 0;
            other.query("SELECT count(*) FROM pg_catalog.pg_class WHERE oid = to_regclass('_lean_migrations')", &[], |mut r| n = r.int8().unwrap().unwrap()).await?;
            if n == 1 { assert_eq!(versions(&mut other).await, [1, 2, 3], "after {polls} polls"); }
            if let Some(done) = done { eprintln!("adopt took {polls} polls"); return done; }
        }
        panic!("adopt never ended");
    });
}

#[test]
fn adopt_and_migrate_mean_the_same_history_table() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        // Another app's history, in a schema later in the path.
        migrate(&mut pg, &[(1, "CREATE TABLE foreign_app (id int)")]).await?;
        let own = format!("{}_own", schema.name());
        pg.batch(&format!("CREATE SCHEMA {own}; SET search_path = {own}, {}; {}; {}", schema.name(), FILES[0].1, FILES[1].1)).await?;
        let adopted = adopt(&mut pg, &FILES, 2).await;
        let migrated = migrate(&mut pg, &FILES).await;
        pg.batch(&format!("DROP SCHEMA {own} CASCADE")).await?;
        assert!(adopted.is_err() || migrated.is_ok(), "adopt {adopted:?}, then migrate {migrated:?}");
        Ok(())
    });
}

#[test]
fn a_migration_refused_at_commit_leaves_the_time_limit() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let bad = [(1, "CREATE TABLE late (id int UNIQUE DEFERRABLE INITIALLY DEFERRED); INSERT INTO late VALUES (1), (1)")];
        assert_eq!(migrate(&mut pg, &bad).await.unwrap_err().sqlstate(), Some("23505"));
        assert!(!pg.healthy() || pg.wait == WAIT, "a usable connection without a time limit");
        Ok(())
    });
}

const ADD: &str = "INSERT INTO owned VALUES ($1)";
#[derive(Clone, Copy, Debug, PartialEq)]
enum End { Commit, CommitWith, CommitWithOnly, Rollback, Drop, Refused, Failed }

async fn work(end: End, mut tx: OwnedTransaction) -> Result<(), Error> {
    if end != End::CommitWithOnly {
        tx.query(ADD, &[Param::Int4(1)], |_| {}).await?;
        tx.query(ADD, &[Param::Int4(2)], |_| {}).await?;
    }
    match end {
        End::Commit => tx.commit().await,
        End::CommitWith => tx.commit_with(|p| p.query(ADD, &[Param::Int4(3)])).await,
        End::CommitWithOnly => tx.commit_with(|p| { for n in 1..=3 { p.query(ADD, &[Param::Int4(n)])?; } Ok(()) }).await,
        End::Rollback => tx.rollback().await,
        End::Drop => { drop(tx); Ok(()) }
        End::Refused => { assert!(tx.commit_with(|p| { p.query(ADD, &[Param::Int4(3)])?; Err(crate::bad("no").into()) }).await.is_err()); Ok(()) }
        End::Failed => {
            assert!(tx.query(ADD, &[Param::Int4(1)], |_| {}).await.is_err());
            assert!(tx.commit().await.is_err());
            Ok(())
        }
    }
}

fn owned(loops: usize) {
    run_with(move || crate::loops(loops), async |schema| {
        configure(schema.url().to_owned().leak(), 1);
        let mut other = schema.connect().await?;
        other.batch("CREATE TABLE owned (id int PRIMARY KEY)").await?;
        for end in [End::Commit, End::CommitWith, End::CommitWithOnly, End::Rollback, End::Drop, End::Refused, End::Failed] {
            let mut polls = 1;
            loop {
                assert!(polls < 60, "{end:?} never ends");
                other.batch("TRUNCATE owned").await?;
                let tx = get().await?.into_transaction()?;
                let done = cut(polls, work(end, tx)).await;
                // The only slot is free again at once, and what it gives is no part of an old transaction.
                let mut next = rt::timeout(Duration::from_secs(1), get()).await.expect("the slot came back")?;
                // PostgreSQL refuses this one inside a transaction.
                next.batch("VACUUM owned").await.unwrap_or_else(|e| panic!("{end:?} after {polls} polls: {e}"));
                assert_eq!(next.wait, WAIT);
                drop(next);
                // TRUNCATE's lock waits for whatever the server still runs.
                let mut tx = other.transaction().await?;
                tx.batch("LOCK TABLE owned").await?;
                let rows = tx.query("SELECT id FROM owned", &[], |_| {}).await?;
                tx.commit().await?;
                let whole = match end { End::Commit => 2, End::CommitWith | End::CommitWithOnly => 3, _ => 0 };
                assert!(rows == 0 || rows == whole, "{end:?} after {polls} polls: {rows} rows");
                if let Some(result) = done { result?; assert_eq!(rows, whole, "{end:?}"); break; }
                polls += 1;
            }
            eprintln!("{end:?}: {polls} polls");
        }
        // A statement that was cut off leaves a transaction that can only end.
        let mut tx = get().await?.into_transaction()?;
        assert!(cut(1, tx.query("SELECT pg_sleep(0.1)::text", &[], |_| {})).await.is_none());
        assert!(tx.query(ADD, &[Param::Int4(9)], |_| {}).await.is_err());
        assert!(tx.commit().await.is_err());
        // One without statements gives the same connection back.
        let mut conn = get().await?;
        let mut pid = [0; 2];
        conn.query("SELECT pg_backend_pid()", &[], |mut r| pid[0] = r.int4().unwrap().unwrap()).await?;
        conn.into_transaction()?.commit().await?;
        drop(get().await?.into_transaction()?);
        get().await?.into_transaction()?.rollback().await?;
        get().await?.query("SELECT pg_backend_pid()", &[], |mut r| pid[1] = r.int4().unwrap().unwrap()).await?;
        assert_eq!(pid[0], pid[1]);
        Ok(())
    });
}
#[test]
fn an_owned_transaction_cut_at_any_poll_is_whole_or_gone() { owned(1); }
#[test]
fn an_owned_transaction_cut_at_any_poll_on_a_shared_pool() { owned(2); }

#[test]
fn a_pipe_forgotten_in_a_new_transaction_spoils_the_connection() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch("CREATE TABLE owned (id int PRIMARY KEY)").await?;
        let mut tx = pg.transaction().await?;
        let mut pipe = tx.pipe()?;
        pipe.query(ADD, &[Param::Int4(1)])?;
        std::mem::forget(pipe);
        drop(tx);
        assert!(!pg.healthy(), "half a message waits on a connection that counts as idle");
        Ok(())
    });
}

#[test]
fn counts_of_statements_without_rows_or_effects() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        for (sql, count) in [
            ("CREATE TABLE t2024 (id int PRIMARY KEY)", 0), ("INSERT INTO t2024 VALUES (1), (2)", 2),
            ("INSERT INTO t2024 VALUES (1) ON CONFLICT DO NOTHING", 0), ("INSERT INTO t2024 VALUES (1) ON CONFLICT DO NOTHING RETURNING id", 0),
            ("SELECT id FROM t2024 WHERE id > 5", 0), ("UPDATE t2024 SET id = id WHERE id > 5 RETURNING id", 0),
            ("DELETE FROM t2024 WHERE id = 1 RETURNING id", 1), ("EXPLAIN (COSTS OFF) SELECT 1", 1), ("", 0), ("SET work_mem = 1024", 0),
            ("CREATE TABLE t3 AS SELECT generate_series(1, 7)", 7), ("DO 'BEGIN END'", 0),
        ] {
            assert_eq!(pg.query(sql, &[], |_| {}).await?, count, "{sql}");
        }
        Ok(())
    });
}

#[test]
fn the_search_path_of_the_url_wins_over_any_spelling() {
    run_with(|| settings(&[("Search_Path", "pg_catalog"), ("STATEMENT_TIMEOUT", "1234ms"), ("TimeZone", "Asia/Tokyo")]), async |schema| {
        let mut got = None;
        schema.connect().await?.query("SELECT current_schema() || current_setting('statement_timeout') || current_setting('timezone')", &[], |mut r| got = r.text().unwrap().map(str::to_owned)).await?;
        assert_eq!(got.unwrap(), format!("{}1234msAsia/Tokyo", schema.name()));
        Ok(())
    });
}
