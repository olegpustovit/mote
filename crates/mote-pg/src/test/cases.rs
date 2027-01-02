use super::run;
use crate::schema::{HISTORY_KEY, LOCK_HISTORY};

// The bigint advisory namespace (objsubid 1), including both halves of a signed key.
macro_rules! history_lock_filter {
    () => { "locktype = 'advisory' AND objsubid = 1 AND classid::bigint = (($1::bigint >> 32) & 4294967295) AND objid::bigint = ($1::bigint & 4294967295)" };
}

async fn history_key(pg: &mut Pg) -> Result<i64, crate::Error> {
    let mut key = None;
    pg.query(HISTORY_KEY, &[], |mut row| key = row.int8().unwrap()).await?;
    Ok(key.expect("migration lock key is not NULL"))
}
use crate::{Param, Pg, adopt, configure, get, migrate, rt, settings};
use std::{future::{Future, poll_fn}, task::Poll};

#[test]
fn typed_parameters_and_rows() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let uuid = [0x12; 16];
        let text = ["a,b", "á", ""];
        let ints = [i64::MIN, 7, i64::MAX];
        let rows = pg.query("SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10::int8,
                    $11, $12, 'á' = ANY($11), 7::bigint = ANY($12), ARRAY['x', NULL]::text[]",
            &[Param::Text("å"), Param::Int2(-2), Param::Int4(-3), Param::Int8(-4), Param::Bool(true),
              Param::Bytea(b"\0\xff"), Param::TimestampTz(1234), Param::Uuid(uuid), Param::Jsonb("true"), Param::Null,
              Param::TextArray(&text), Param::Int8Array(&ints)], |mut r| {
                assert_eq!(r.text().unwrap(), Some("å"));
                assert_eq!(r.int2().unwrap(), Some(-2));
                assert_eq!(r.int4().unwrap(), Some(-3));
                assert_eq!(r.int8().unwrap(), Some(-4));
                assert_eq!(r.bool().unwrap(), Some(true));
                assert_eq!(r.bytea().unwrap(), Some(&b"\0\xff"[..]));
                assert_eq!(r.timestamptz().unwrap(), Some(1234));
                assert_eq!(r.uuid().unwrap(), Some(uuid));
                assert_eq!(r.jsonb().unwrap(), Some("true"));
                assert_eq!(r.int8().unwrap(), None);
                assert!(r.text_array().unwrap().unwrap().map(|t| t.unwrap().unwrap()).eq(text));
                assert!(r.int8_array().unwrap().unwrap().map(|n| n.unwrap().unwrap()).eq(ints));
                assert_eq!(r.bool().unwrap(), Some(true));
                assert_eq!(r.bool().unwrap(), Some(true));
                let mut a = r.text_array().unwrap().unwrap();
                assert_eq!(a.next().unwrap().unwrap(), Some("x"));
                assert_eq!(a.next().unwrap().unwrap(), None);
                assert!(a.next().is_none());
            }).await?;
        assert_eq!(rows, 1);
        pg.query("SELECT $1, 7::bigint = ANY($1)", &[Param::Int8Array(&[])], |mut r| {
            assert!(r.int8_array().unwrap().unwrap().next().is_none());
            assert_eq!(r.bool().unwrap(), Some(false));
        }).await?;
        Ok(())
    });
}

#[test]
fn query_reports_counts_without_returning() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch("CREATE TABLE changes (id int PRIMARY KEY, amount int)").await?;
        let mut tx = pg.transaction().await?;
        for (sql, count) in [
            ("INSERT INTO changes VALUES (1, 0), (2, 0), (3, 0)", 3),
            ("UPDATE changes SET amount = 1 WHERE id < 3", 2),
            ("DELETE FROM changes WHERE id = 2", 1),
            ("DELETE FROM changes WHERE id = 2", 0),
            ("MERGE INTO changes c USING (VALUES (1), (2)) v(id) ON c.id = v.id
              WHEN MATCHED THEN UPDATE SET amount = 2 WHEN NOT MATCHED THEN INSERT VALUES (v.id, 0)", 2),
            ("SELECT id INTO copied FROM changes", 3),
        ] {
            assert_eq!(tx.query(sql, &[], |_| panic!("unexpected row from {sql}")).await?, count, "{sql}");
        }
        let mut got = Vec::new();
        assert_eq!(tx.query("SELECT id FROM changes ORDER BY id", &[], |mut r| got.push(r.int4().unwrap().unwrap())).await?, 3);
        assert_eq!(got, [1, 2, 3]);
        assert_eq!(tx.query("UPDATE changes SET amount = 3 RETURNING id", &[], |_| {}).await?, 3);
        tx.commit().await
    });
}

#[test]
fn errors_describe_and_cache() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch("CREATE TABLE t (id bigint PRIMARY KEY, detail text)").await?;
        let desc = pg.describe("SELECT id, detail AS renamed, upper(detail) AS computed FROM t WHERE id = $1").await?;
        assert_eq!(desc.params, [20]);
        assert_eq!(desc.columns.iter().map(|c| (c.name.as_str(), c.type_oid, c.nullable)).collect::<Vec<_>>(),
            [("id", 20, false), ("renamed", 25, true), ("computed", 25, true)]);
        let insert = "INSERT INTO t VALUES ($1, $2)";
        let row = [Param::Int8(1), Param::Text("one")];
        pg.query(insert, &row, |_| {}).await?;
        assert_eq!(pg.query(insert, &row, |_| {}).await.unwrap_err().sqlstate(), Some("23505"));
        let invalid = "SELECT id FROM no_such_table";
        assert_eq!(pg.query(invalid, &[], |_| {}).await.unwrap_err().sqlstate(), Some("42P01"));
        pg.batch("CREATE TABLE no_such_table (id bigint)").await?;
        assert_eq!(pg.query(invalid, &[], |_| {}).await?, 0);
        let select = "SELECT $1";
        pg.query(select, &[Param::Int8(i64::MAX)], |mut r| assert_eq!(r.int8().unwrap(), Some(i64::MAX))).await?;
        pg.query(select, &[Param::Text("hi")], |mut r| assert_eq!(r.text().unwrap(), Some("hi"))).await?;
        Ok(())
    });
}

#[test]
fn cached_query_validation() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let sql = "SELECT $1";
        let params = [Param::Int8(42)];
        for _ in 0..2 {
            assert_eq!(pg.query(sql, &params, |mut row| assert_eq!(row.int8().unwrap(), Some(42))).await?, 1);
        }
        assert!(pg.query("SELECT $1\0", &params, |_| {}).await.unwrap_err().sqlstate().is_none());
        let oversized: Vec<_> = (0..=i16::MAX).map(|_| Param::Int8(42)).collect();
        assert!(pg.query(sql, &oversized, |_| {}).await.unwrap_err().sqlstate().is_none());
        assert_eq!(pg.query(sql, &params, |mut row| assert_eq!(row.int8().unwrap(), Some(42))).await?, 1);
        Ok(())
    });
}

#[test]
fn cached_query_does_not_match_another_type_or_count() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let sql = "SELECT $1 + $2";
        let params = [Param::Int8(41), Param::Int8(1)];
        pg.query(sql, &params, |mut row| assert_eq!(row.int8().unwrap(), Some(42))).await?;
        let wrong_types = [Param::Text("41"), Param::Int8(1)];
        // A wrong-length bind would also fail on the server if it reused the cached name.
        for (args, sent) in [(&params[..], crate::Sent::Known), (&wrong_types[..], crate::Sent::Named), (&params[..1], crate::Sent::Named)] {
            let before = pg.stmts.len();
            assert!(pg.put(sql, args)? == sent);
            pg.w.clear();
            pg.stmts.truncate(before);
        }
        assert_eq!(pg.query(sql, &wrong_types, |_| panic!("wrong type matched")).await.unwrap_err().sqlstate(), Some("42883"));
        assert_eq!(pg.query(sql, &params[..1], |_| panic!("wrong count matched")).await.unwrap_err().sqlstate(), Some("08P01"));
        assert_eq!(pg.query(sql, &params, |mut row| assert_eq!(row.int8().unwrap(), Some(42))).await?, 1);
        Ok(())
    });
}

#[test]
fn floats_dates_and_numerics_go_both_ways() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        const SQL: &str = "SELECT $1, $2, $3, $4, $4::text, $3::text";
        for (number, days, day) in [("0", 0, "2000-01-01"), ("-12.50", -1, "1999-12-31"), ("10000", 366, "2001-01-01"),
            ("123456789012345678.000000009", 1, "2000-01-02"), ("0.00000001", 2, "2000-01-03"), ("-0.5", i32::MAX, "infinity"),
            ("100000000.0000", i32::MIN, "-infinity"), ("NaN", 0, "2000-01-01"), ("-Infinity", 0, "2000-01-01")]
        {
            pg.query(SQL, &[Param::Float4(-1.5), Param::Float8(f64::MIN_POSITIVE), Param::Date(days), Param::Numeric(number)], |mut r| {
                assert_eq!(r.float4().unwrap(), Some(-1.5));
                assert_eq!(r.float8().unwrap(), Some(f64::MIN_POSITIVE));
                assert_eq!(r.date().unwrap(), Some(days));
                assert_eq!(r.numeric().unwrap().as_deref(), Some(number));
                assert_eq!(r.text().unwrap(), Some(number));
                assert_eq!(r.text().unwrap(), Some(day));
            }).await?;
        }
        // Exponents are read by the server and written out in full.
        pg.query("SELECT $1", &[Param::Numeric("1.5e3")], |mut r| assert_eq!(r.numeric().unwrap().as_deref(), Some("1500"))).await?;
        let wrong = pg.query("SELECT $1", &[Param::Numeric("twelve")], |_| {}).await.unwrap_err();
        assert_eq!(wrong.sqlstate(), Some("22P02"));
        Ok(())
    });
}

#[test]
fn errors_say_which_constraint_and_where() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch("CREATE TABLE t (title text CONSTRAINT t_title_key UNIQUE); INSERT INTO t VALUES ('a')").await?;
        let taken = pg.query("INSERT INTO t VALUES ($1)", &[Param::Text("a")], |_| {}).await.unwrap_err();
        assert_eq!((taken.sqlstate(), taken.constraint(), taken.position()), (Some("23505"), Some("t_title_key"), None));
        let unknown = pg.describe("SELECT 'é',\n  titel FROM t").await.unwrap_err();
        assert_eq!((unknown.position(), unknown.constraint()), (Some(15), None));
        assert!(unknown.hint().is_some_and(|h| h.contains("title")), "{:?}", unknown.hint());
        Ok(())
    });
}

#[test]
fn a_changed_table_recovers_on_the_same_connection() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        const SQL: &str = "SELECT * FROM changing";
        pg.batch("CREATE TABLE changing (a int); INSERT INTO changing VALUES (1)").await?;
        assert_eq!(pg.query(SQL, &[], |_| {}).await?, 1);
        pg.batch("ALTER TABLE changing ADD COLUMN b int").await?;
        assert_eq!(pg.query(SQL, &[], |_| {}).await.unwrap_err().sqlstate(), Some("0A000"));
        assert_eq!(pg.query(SQL, &[], |_| {}).await?, 1);
        Ok(())
    });
}

#[test]
fn statements_dropped_by_hand_are_prepared_again() {
    run(async |schema| {
        for sql in ["DEALLOCATE ALL", "DISCARD ALL", "DISCARD ALL; SELECT 1"] {
            let mut pg = schema.connect().await?;
            const SQL: &str = "SELECT 7";
            assert_eq!(pg.query(SQL, &[], |_| {}).await?, 1);
            if pg.batch(sql).await.is_ok() { assert_eq!(pg.query(SQL, &[], |_| {}).await?, 1, "{sql}"); }
        }
        Ok(())
    });
}

#[test]
fn transactions_discard_cancelled_and_failed_sessions() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let mut other = schema.connect().await?;
        pg.batch("CREATE TABLE sample (id int PRIMARY KEY)").await?;
        let mut txn = pg.transaction().await?;
        txn.batch("INSERT INTO sample VALUES (1)").await?;
        txn.commit().await?;
        let mut txn = pg.transaction().await?;
        assert_eq!(txn.batch("INSERT INTO sample VALUES (1)").await.unwrap_err().sqlstate(), Some("23505"));
        assert!(txn.commit().await.is_err());
        let mut txn = pg.transaction().await?;
        txn.batch("INSERT INTO sample VALUES (2)").await?;
        drop(txn);
        assert!(!pg.healthy());
        assert_eq!(other.query("SELECT id FROM sample", &[], |_| {}).await?, 1);

        let mut lock = other.transaction().await?;
        lock.batch("SELECT pg_advisory_xact_lock(9151010)").await?;
        configure(schema.url().to_owned().leak(), 1);
        let mut pooled = get().await?;
        let mut before = None;
        pooled.query("SELECT pg_backend_pid()", &[], |mut r| before = r.int4().unwrap()).await?;
        {
            let mut query = std::pin::pin!(pooled.query("SELECT pg_advisory_xact_lock(9151010)", &[], |_| {}));
            poll_fn(|cx| { assert!(query.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        }
        drop(pooled);
        lock.commit().await?;
        let mut pooled = get().await?;
        let mut after = None;
        pooled.query("SELECT pg_backend_pid()", &[], |mut r| after = r.int4().unwrap()).await?;
        assert_ne!(before, after);
        Ok(())
    });
}

#[test]
fn migrations_serialize_verify_history_and_rollback() {
    run(async |schema| {
        let mut a = schema.connect().await?;
        let mut b = schema.connect().await?;
        let files = [(1, "CREATE TABLE sample (id int PRIMARY KEY); INSERT INTO sample VALUES (1)")];
        {
            let mut left = std::pin::pin!(migrate(&mut a, &files));
            let mut right = std::pin::pin!(migrate(&mut b, &files));
            let (mut aa, mut bb) = (None, None);
            let (aa, bb) = poll_fn(|cx| {
                if aa.is_none() && let Poll::Ready(v) = left.as_mut().poll(cx) { aa = Some(v); }
                if bb.is_none() && let Poll::Ready(v) = right.as_mut().poll(cx) { bb = Some(v); }
                if aa.is_some() && bb.is_some() { Poll::Ready((aa.take().unwrap(), bb.take().unwrap())) } else { Poll::Pending }
            }).await;
            assert_eq!((aa?, bb?), (1, 1));
        }
        assert!(migrate(&mut a, &[(1, "SELECT 1")]).await.is_err());
        assert!(migrate(&mut a, &[]).await.is_err());
        assert!(migrate(&mut a, &[files[0], (2, "INSERT INTO sample VALUES (2); COMMIT")]).await.is_err());
        assert_eq!(a.query("SELECT id FROM sample", &[], |_| {}).await?, 1);
        assert_eq!(migrate(&mut a, &[files[0], (2, "INSERT INTO sample VALUES (2)")]).await?, 2);
        assert_eq!(a.query("SELECT id FROM sample", &[], |_| {}).await?, 2);
        Ok(())
    });
}

// Poll all three operations while the database lock is held, with no sleep to order them.
async fn both<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B) {
    let (mut a, mut b) = (std::pin::pin!(a), std::pin::pin!(b));
    let (mut x, mut y) = (None, None);
    poll_fn(|cx| {
        if x.is_none() && let Poll::Ready(v) = a.as_mut().poll(cx) { x = Some(v); }
        if y.is_none() && let Poll::Ready(v) = b.as_mut().poll(cx) { y = Some(v); }
        if x.is_some() && y.is_some() { Poll::Ready((x.take().unwrap(), y.take().unwrap())) } else { Poll::Pending }
    }).await
}

#[test]
fn waiting_migrations_see_new_history_with_repeatable_read_defaults() {
    run(async |schema| {
        let (mut a, mut b, mut c) = (schema.connect().await?, schema.connect().await?, schema.connect().await?);
        let files = [(1, "CREATE TABLE repeated (id int PRIMARY KEY)"), (2, "INSERT INTO repeated VALUES (1)")];
        assert_eq!(migrate(&mut a, &files[..1]).await?, 1);
        let mut pids = Vec::new();
        for pg in [&mut a, &mut b] {
            pg.batch("SET default_transaction_isolation = 'repeatable read'").await?;
            pg.query("SELECT pg_backend_pid()", &[], |mut row| pids.push(row.int4().unwrap().unwrap())).await?;
        }
        let key = history_key(&mut c).await?;
        let waiting = concat!("SELECT count(*) FROM pg_catalog.pg_locks WHERE ", history_lock_filter!(), " AND NOT granted AND pid IN ($2, $3)");
        let mut lock = c.transaction().await?;
        lock.batch(LOCK_HISTORY).await?;
        let wait = async {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
            let mut n = 0;
            while n != 2 {
                lock.query(waiting, &[Param::Int8(key), Param::Int4(pids[0]), Param::Int4(pids[1])], |mut row| n = row.int8().unwrap().unwrap()).await?;
                assert!(std::time::Instant::now() < until, "both migrations should wait on the lock");
            }
            lock.commit().await
        };
        let ((a, b), released) = both(both(migrate(&mut a, &files), migrate(&mut b, &files)), wait).await;
        released?;
        assert_eq!((a?, b?), (2, 2));
        assert_eq!(schema.connect().await?.query("SELECT id FROM repeated", &[], |_| {}).await?, 1);
        Ok(())
    });
}

#[test]
fn a_migration_refused_at_commit_leaves_the_time_limit() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let bad = [(1, "CREATE TABLE late (id int UNIQUE DEFERRABLE INITIALLY DEFERRED); INSERT INTO late VALUES (1), (1)")];
        assert_eq!(migrate(&mut pg, &bad).await.unwrap_err().sqlstate(), Some("23505"));
        assert!(pg.healthy());
        assert_eq!(pg.wait, crate::WAIT);
        Ok(())
    });
}

#[test]
fn adopt_records_a_checked_prefix_once_and_migrate_runs_the_rest() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch(ADOPT_FILES[0].1).await?;
        pg.batch(ADOPT_FILES[1].1).await?;
        pg.batch("CREATE TABLE _previous_history (version int); INSERT INTO _previous_history VALUES (12)").await?;
        for through in [-1, 0, 4] { assert!(adopt(&mut pg, &ADOPT_FILES, through).await.is_err()); }
        assert!(adopt(&mut pg, &[ADOPT_FILES[0], ADOPT_FILES[2]], 2).await.is_err());
        adopt(&mut pg, &ADOPT_FILES, 2).await?;
        adopt(&mut pg, &ADOPT_FILES, 3).await?;
        assert_eq!(pg.query("SELECT version FROM _lean_migrations", &[], |_| {}).await?, 2);
        let mut edited = ADOPT_FILES;
        edited[0].1 = "CREATE TABLE adopted (id bigint PRIMARY KEY)";
        assert!(migrate(&mut pg, &edited).await.is_err());
        assert_eq!(migrate(&mut pg, &ADOPT_FILES).await?, 3);
        assert_eq!(pg.query("SELECT id FROM adopted ORDER BY id", &[], |_| {}).await?, 2);
        assert_eq!(pg.query("SELECT version FROM _previous_history", &[], |mut row| {
            assert_eq!(row.int4().unwrap(), Some(12));
        }).await?, 1);
        Ok(())
    });
}

const ADOPT_FILES: [(i64, &str); 3] = [
    (1, "CREATE TABLE adopted (id int PRIMARY KEY)"), (2, "INSERT INTO adopted VALUES (2)"), (3, "INSERT INTO adopted VALUES (3)"),
];

#[test]
fn adopt_leaves_an_existing_mote_history_alone() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        assert_eq!(migrate(&mut pg, &ADOPT_FILES[..1]).await?, 1);
        adopt(&mut pg, &ADOPT_FILES, 2).await?;
        assert_eq!(pg.query("SELECT version FROM _lean_migrations", &[], |_| {}).await?, 1);
        assert_eq!(migrate(&mut pg, &ADOPT_FILES).await?, 3);
        assert_eq!(pg.query("SELECT id FROM adopted", &[], |_| {}).await?, 2);
        Ok(())
    });
}

#[test]
fn adopt_and_migrate_mean_the_same_history_table() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let foreign = [(1, "CREATE TABLE foreign_app (id int)")];
        migrate(&mut pg, &foreign).await?;
        let own = format!("{}_own", schema.name());
        pg.batch(&format!("CREATE SCHEMA {own}; SET search_path = {own}, {}; {}; {}", schema.name(), ADOPT_FILES[0].1, ADOPT_FILES[1].1)).await?;
        let adopted = adopt(&mut pg, &ADOPT_FILES, 2).await;
        let migrated = migrate(&mut pg, &ADOPT_FILES).await;
        pg.batch(&format!("DROP SCHEMA {own} CASCADE")).await?;
        adopted?;
        assert_eq!(migrated?, 3);
        assert_eq!(migrate(&mut pg, &foreign).await?, 1);
        Ok(())
    });
}

#[test]
#[cfg_attr(miri, ignore)]
fn adopt_serializes_two_processes_with_the_migration_lock() {
    const CHILD: &str = "MOTE_TEST_ADOPT_CHILD";
    if let Ok(url) = std::env::var(CHILD) {
        let schema: &'static str = url.rsplit_once('=').unwrap().1.to_owned().leak();
        settings(Box::leak(Box::new([("application_name", schema), ("default_transaction_isolation", "repeatable read")])));
        crate::fuzz::block_on(move || async move {
            adopt(&mut Pg::connect(&url).await.unwrap(), &ADOPT_FILES, 1).await.unwrap();
        });
        return;
    }
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch(ADOPT_FILES[0].1).await?;
        let key = history_key(&mut pg).await?;
        let waiting = concat!("SELECT count(*) FROM pg_catalog.pg_locks l JOIN pg_catalog.pg_stat_activity a USING (pid)
            WHERE a.application_name = $2 AND ", history_lock_filter!(), " AND NOT granted");
        let mut lock = pg.transaction().await?;
        lock.batch(LOCK_HISTORY).await?;
        let children: Vec<_> = (0..2).map(|_| std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "test::cases::adopt_serializes_two_processes_with_the_migration_lock", "--nocapture"])
            .env(CHILD, schema.url()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()).collect();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(750);
        let both_waited = loop {
            let mut n = 0;
            lock.query(waiting, &[Param::Int8(key), Param::Text(schema.name())], |mut row| n = row.int8().unwrap().unwrap()).await?;
            if n == 2 { break true }
            if std::time::Instant::now() >= until { break false }
            lock.batch("SELECT pg_catalog.pg_stat_clear_snapshot()").await?;
        };
        lock.commit().await?;
        rt::blocking(move || for child in children {
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }).await?;
        assert!(both_waited, "both adopters must wait for the migration lock");
        assert_eq!(pg.query("SELECT version FROM _lean_migrations", &[], |_| {}).await?, 1);
        assert_eq!(migrate(&mut pg, &ADOPT_FILES).await?, 3);
        Ok(())
    });
}

#[test]
fn a_migration_has_no_time_limit_and_later_queries_do() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let long = [(1, "DO $$ BEGIN ASSERT current_setting('statement_timeout') = '0'; END $$")];
        for (files, ok) in [(&long[..], true), (&[long[0], (2, "nonsense")], false)] {
            assert_eq!(migrate(&mut pg, files).await.is_ok(), ok);
            let mut limit = String::new();
            pg.query("SELECT current_setting('statement_timeout')", &[], |mut row| limit = row.text().unwrap().unwrap().to_owned()).await?;
            assert_eq!((limit.as_str(), pg.wait), ("4s", crate::WAIT));
        }
        Ok(())
    });
}

#[test]
fn a_pipe_forgotten_in_a_new_transaction_spoils_the_connection() {
    run(async |schema| {
        for finish in 0..3 {
            let mut pg = schema.connect().await?;
            let mut tx = pg.transaction().await?;
            let mut pipe = tx.pipe()?;
            pipe.query("SELECT 1", &[])?;
            std::mem::forget(pipe);
            match finish {
                0 => drop(tx),
                1 => assert!(tx.commit().await.is_err()),
                _ => assert!(tx.rollback().await.is_err()),
            }
            assert!(!pg.healthy(), "a half message stayed on an idle connection");
        }
        let mut pg = schema.connect().await?;
        let mut tx = pg.transaction().await?;
        drop(tx.pipe()?);
        tx.batch("CREATE TABLE rolled_back (id int)").await?;
        tx.rollback().await?;
        assert_eq!(pg.query("SELECT 1 FROM pg_catalog.pg_class WHERE oid = to_regclass('rolled_back')", &[], |_| {}).await?, 0);
        Ok(())
    });
}

#[test]
fn authentication_transports() {
    run(async |schema| {
        if let Ok(url) = std::env::var("MOTE_TEST_SCRAM_URL") {
            let mut pg = Pg::connect(&url).await?;
            assert_eq!(pg.batch("SELECT 1").await?, 1);
            let invalid = url.replacen(":lab@", ":incorrect@", 1);
            if invalid != url { assert_eq!(Pg::connect(&invalid).await.err().unwrap().sqlstate(), Some("28P01")); }
        }
        if let Ok(path) = std::env::var("MOTE_TEST_UNIX_SOCKET") {
            assert_eq!(Pg::connect_unix(path.as_ref(), "postgres", "lab", "mote_pg").await?.batch("SELECT 1").await?, 1);
        }
        assert_eq!(schema.connect().await?.batch("SELECT 1").await?, 1);
        Ok(())
    });
}

#[cfg(feature = "listen")]
#[test]
fn listener_receives_committed_notifications() {
    run(async |schema| {
        let mut listener = crate::Listener::connect(schema.url(), schema.name()).await?;
        let mut pg = schema.connect().await?;
        let mut tx = pg.transaction().await?;
        tx.notify(schema.name(), "rolled back").await?;
        tx.rollback().await?;
        pg.notify(schema.name(), "committed").await?;
        assert_eq!(listener.next().await?, "committed");
        // A second channel on the same connection goes to its own topic.
        let other = format!("{}_b", schema.name());
        let topic = std::rc::Rc::new(mote::rt::Topic::default());
        listener.also(&other, topic.clone()).await?;
        assert!(listener.also(&other, topic.clone()).await.is_err());
        pg.notify(&other, "for the topic").await?;
        pg.notify(schema.name(), "for the caller").await?;
        assert_eq!(listener.next().await?, "for the caller");
        assert_eq!(topic.seq(), 1);
        // Both channels are asked for again after the connection is lost.
        pg.query("SELECT pg_terminate_backend($1)", &[Param::Int4(backend(&mut listener).await?)], |_| {}).await?;
        assert!(listener.next().await.is_err());
        assert!(listener.reconnect().await);
        pg.notify(&other, "again").await?;
        pg.notify(schema.name(), "and again").await?;
        assert_eq!(listener.next().await?, "and again");
        assert_eq!(topic.seq(), 2);
        Ok(())
    });
}

#[cfg(feature = "listen")]
async fn backend(listener: &mut crate::Listener) -> Result<i32, crate::Error> {
    let mut pid = 0;
    listener.pg.query("SELECT pg_backend_pid()", &[], |mut r| pid = r.int4().unwrap().unwrap()).await?;
    Ok(pid)
}

#[test]
fn piped_statements_are_one_transaction_and_a_claim_is_won_once() {
    run(async |schema| {
        let (mut a, mut b) = (schema.connect().await?, schema.connect().await?);
        a.batch("CREATE TABLE code (id int PRIMARY KEY, used bool NOT NULL DEFAULT false); CREATE TABLE token (id int PRIMARY KEY); INSERT INTO code VALUES (1), (2)").await?;
        const ADD: &str = "INSERT INTO token VALUES ($1)";
        const ALL: &str = "SELECT id FROM token ORDER BY id";
        const CLAIM: &str = "UPDATE code SET used = true WHERE id = $1 AND NOT used RETURNING id";
        // An error at each place undoes the whole group, and the connection and its statements stay good.
        for bad in 0..3 {
            let mut p = a.pipe()?;
            for i in 0..3 { p.query(ADD, &[Param::Int4(if i == bad { 7 } else { 10 + i })])?; p.query("INSERT INTO token VALUES (7)", &[])?; }
            assert_eq!(p.run(|_, _| {}).await.unwrap_err().sqlstate(), Some("23505"));
            assert!(a.healthy());
            assert_eq!(a.query(ALL, &[], |_| {}).await?, 0);
        }
        // Rows come with the number of their statement, also those of a statement used twice.
        let mut got = Vec::new();
        let mut p = a.pipe()?;
        p.query(ADD, &[Param::Int4(1)])?; p.query(ALL, &[])?; p.query(ADD, &[Param::Int4(2)])?; p.query(ALL, &[])?;
        p.run(|i, mut r| got.push((i, r.int4().unwrap().unwrap()))).await?;
        assert_eq!(got, [(1, 1), (3, 1), (3, 2)]);
        // In a transaction: BEGIN with the first group, COMMIT with the last. The second to claim waits and gets nothing.
        let mut won = 0;
        let mut one = a.transaction().await?;
        let mut p = one.pipe()?;
        p.query(CLAIM, &[Param::Int4(1)])?; p.query(ALL, &[])?;
        p.run(|i, _| won += i32::from(i == 0)).await?;
        assert_eq!(won, 1);
        let mut other = 0;
        {
            let mut two = b.transaction().await?;
            let mut p = two.pipe()?;
            p.query(CLAIM, &[Param::Int4(1)])?;
            let mut claim = std::pin::pin!(p.run(|_, _| other += 1));
            poll_fn(|cx| { assert!(claim.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
            one.commit_with(|p| { p.query(ADD, &[Param::Int4(3)])?; p.query(ADD, &[Param::Int4(4)]) }).await?;
            claim.await?;
        }
        assert_eq!(other, 0);
        assert_eq!(a.query(ALL, &[], |_| {}).await?, 4);
        // A last statement that fails, one after a failure, and one that was refused save nothing.
        let mut c = schema.connect().await?;
        let mut b = schema.connect().await?;
        let mut tx = a.transaction().await?;
        tx.query(ADD, &[Param::Int4(5)], |_| {}).await?;
        assert!(tx.commit_with(|p| p.query(ADD, &[Param::Int4(5)])).await.is_err());
        let mut tx = b.transaction().await?;
        let _ = tx.query("SELECT 1/0", &[], |_| {}).await;
        assert!(tx.commit_with(|p| p.query(ADD, &[Param::Int4(6)])).await.is_err());
        let mut tx = c.transaction().await?;
        tx.query(ADD, &[Param::Int4(8)], |_| {}).await?;
        assert!(tx.commit_with(|p| { p.query(ADD, &[Param::Int4(9)])?; let _ = p.query("a\0", &[]); Ok(()) }).await.is_err());
        let mut c = schema.connect().await?;
        assert_eq!(c.query(ALL, &[], |_| {}).await?, 4);
        c.transaction().await?.commit_with(|p| p.query(ADD, &[Param::Int4(20)])).await?;
        c.transaction().await?.commit_with(|_| Ok(())).await?;
        assert_eq!(c.query(ALL, &[], |_| {}).await?, 5);
        assert!(c.healthy());
        Ok(())
    });
}

/// The server answers a group at its end, so the wait for a byte grows with the number of statements.
#[test]
#[ignore = "takes six seconds"]
fn slow_piped_statements_each_have_their_time() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let mut p = pg.pipe()?;
        for _ in 0..2 { p.query("SELECT pg_sleep(3)::text", &[])?; }
        p.run(|_, _| {}).await
    });
}

#[test]
fn a_lock_in_one_schema_does_not_block_another_schema() {
    run(async |schema| {
        let other = crate::test::Schema::create(&crate::test::database_url()).await?;
        let mut connection = schema.connect().await?;
        let mut lock = connection.transaction().await?;
        lock.batch(LOCK_HISTORY).await?;
        let result = rt::timeout(std::time::Duration::from_secs(1), async {
            migrate(&mut other.connect().await?, &[(1, "CREATE TABLE independent (id int)")]).await
        }).await;
        lock.rollback().await?;
        other.drop_schema().await?;
        assert_eq!(result.expect("another schema waited for the migration lock")?, 1);
        Ok(())
    });
}

#[test]
fn public_and_missing_schemas_use_the_legacy_migration_lock() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        for path in ["public", "mote_nonexistent_schema"] {
            pg.batch(&format!("SET search_path = {path}")).await?;
            assert_eq!(history_key(&mut pg).await?, 7236001);
            let mut tx = pg.transaction().await?;
            tx.batch(LOCK_HISTORY).await?;
            let mut held = 0;
            tx.query("SELECT count(*) FROM pg_catalog.pg_locks WHERE pid = pg_catalog.pg_backend_pid()
                AND locktype = 'advisory' AND objsubid = 1 AND classid = 0 AND objid = 7236001 AND granted",
                &[], |mut row| held = row.int8().unwrap().unwrap()).await?;
            assert_eq!(held, 1);
            tx.rollback().await?;
        }
        Ok(())
    });
}

#[test]
fn batched_schema_cleanup_handles_dependencies_and_quoted_names() {
    run(async |outer| {
        let schema = crate::test::Schema::create(&crate::test::database_url()).await?;
        let name = schema.name().to_owned();
        let mut pg = schema.connect().await?;
        pg.batch(r#"
            CREATE TYPE status AS ENUM ('ready');
            CREATE TYPE coordinates AS (x int, y int);
            CREATE TABLE "a.b" (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, state status, point coordinates);
            CREATE TABLE child (id serial PRIMARY KEY, parent bigint REFERENCES "a.b");
            CREATE TABLE events (id int) PARTITION BY RANGE (id);
            CREATE TABLE events_first PARTITION OF events FOR VALUES FROM (0) TO (10);
            CREATE TABLE events_next PARTITION OF events FOR VALUES FROM (10) TO (20);
            CREATE VIEW "view'1" AS SELECT * FROM "a.b";
            CREATE MATERIALIZED VIEW "view 2" AS SELECT * FROM "view'1";
            CREATE SEQUENCE "single seq";
        "#).await?;
        drop(pg);
        schema.drop_schema().await?;
        assert_eq!(outer.connect().await?.query("SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = $1",
            &[Param::Text(&name)], |_| {}).await?, 0);
        Ok(())
    });
}

#[test]
fn schema_creation_needs_no_slot_and_killed_migrator_releases_its_slot() {
    const CHILD: &str = "MOTE_TEST_SLOT_CHILD";
    if let Ok(url) = std::env::var(CHILD) {
        crate::fuzz::block_on(move || async move {
            let schema = crate::test::Schema::create(&url).await.unwrap();
            migrate(&mut schema.connect().await.unwrap(), &[(1, "CREATE TABLE after_kill (id int); SELECT pg_advisory_xact_lock(7236003, 1)")]).await.unwrap();
        });
        return;
    }
    run(async |outer| {
        let url = crate::test::database_url();
        let mut pg = outer.connect().await?;
        pg.batch("SELECT pg_advisory_lock(7236003, 1)").await?;
        let mut tx = pg.transaction().await?;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "test::cases::schema_creation_needs_no_slot_and_killed_migrator_releases_its_slot"])
            .env(CHILD, &url).stdout(std::process::Stdio::null()).spawn().unwrap();
        let pid = child.id();
        let verify = rt::timeout(std::time::Duration::from_secs(1), async {
            let mut slot = None;
            while slot.is_none() {
                tx.query("SELECT objid::bigint FROM pg_locks WHERE locktype = 'advisory' AND objsubid = 2 AND classid = 7236002
                    AND pid IN (SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND objsubid = 2 AND classid = 7236003 AND NOT granted)",
                    &[], |mut row| slot = row.int8().unwrap()).await?;
            }
            // No other migration can use these keys once we have them; schema creation still works.
            tx.batch(&format!("SELECT pg_advisory_xact_lock(7236002, n) FROM generate_series(1, 4) n WHERE n <> {}", slot.unwrap())).await?;
            let second = crate::test::Schema::create(&url).await?;
            second.drop_schema().await?;
            Ok::<_, crate::Error>(slot.unwrap())
        }).await;
        child.kill().unwrap();
        child.wait().unwrap();
        let slot = verify??;
        tx.batch("SELECT pg_advisory_unlock(7236003, 1)").await?;
        tx.batch(&format!("SELECT pg_advisory_xact_lock(7236002, {slot})")).await?;
        tx.rollback().await?;
        crate::test::reap_test_schemas(&url, pid).await?;
        assert_eq!(pg.query("SELECT 1 FROM pg_namespace WHERE nspname ~ $1",
            &[Param::Text(&format!("^mote_test_{pid}_"))], |_| {}).await?, 0);
        Ok(())
    });
}

#[test]
fn an_extension_that_another_migration_has_just_created_is_no_error() {
    run(async |schema| {
        let mut other = schema.connect().await?;
        let mut pg = schema.connect().await?;
        other.batch("DROP EXTENSION IF EXISTS tcn").await?;
        let mut tx = other.transaction().await?;
        tx.batch("CREATE EXTENSION tcn WITH SCHEMA public").await?;
        let migrated = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = migrated.clone();
        rt::spawn(async move {
            let version = migrate(&mut pg, &[(1, "CREATE EXTENSION IF NOT EXISTS tcn WITH SCHEMA public"), (2, "CREATE TABLE after_it (id int)")]).await;
            *result.borrow_mut() = Some(version);
        });
        let ended = rt::timeout(std::time::Duration::from_secs(1), async {
            // Until the migration waits for this transaction. pg_stat_activity would stay as it was at the first look.
            while tx.query("SELECT 1 FROM pg_locks WHERE NOT granted AND locktype = 'transactionid' AND transactionid = pg_current_xact_id()::xid", &[], |_| {}).await? == 0 {
                rt::sleep(std::time::Duration::from_millis(2)).await;
            }
            tx.commit().await?;
            while migrated.borrow().is_none() { rt::sleep(std::time::Duration::from_millis(2)).await }
            Ok::<_, crate::Error>(())
        }).await;
        other.batch("DROP EXTENSION IF EXISTS tcn").await?;
        ended??;
        assert_eq!(migrated.take().unwrap()?, 2);
        Ok(())
    });
}
