//! A build that is older than the database: what it starts on and what it refuses.
use super::run;
use crate::{Error, Param, Pg, migrate, sha256};

const ONE: (i64, &str) = (1, "CREATE TABLE notes (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text NOT NULL)");
const SAFE: (i64, &str) = (2, "-- Pins.\n-- mote:rollback-safe\nALTER TABLE notes ADD COLUMN pinned boolean NOT NULL DEFAULT false");
const LATER: (i64, &str) = (3, "-- mote:rollback-safe\nCREATE TABLE tags (name text PRIMARY KEY)");
const UNMARKED: (i64, &str) = (3, "CREATE TABLE tags (name text PRIMARY KEY)");

async fn count(pg: &mut Pg, sql: &'static str) -> Result<i64, Error> {
    let mut n = -1;
    pg.query(sql, &[], |mut row| n = row.int8().ok().flatten().unwrap_or(-1)).await?;
    Ok(n)
}

async fn refused(pg: &mut Pg, files: &[(i64, &str)]) -> String {
    migrate(pg, files).await.expect_err("an older build started").to_string()
}

#[test]
fn an_older_build_starts_on_additions_that_are_marked_and_on_no_others() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        assert_eq!(migrate(&mut pg, &[ONE, SAFE]).await?, 2);
        assert_eq!(migrate(&mut pg, &[ONE]).await?, 2);
        assert_eq!(migrate(&mut pg, &[]).await.map_err(|_| ()), Err(()), "the first migration is not marked");
        assert_eq!(migrate(&mut pg, &[ONE, SAFE, LATER]).await?, 3);
        assert_eq!(migrate(&mut pg, &[ONE]).await?, 3, "two releases back");
        // Nothing was applied or removed by starting old builds.
        assert_eq!(count(&mut pg, "SELECT count(*) FROM _lean_migrations").await?, 3);
        // What it does not know is after what it knows: a history that branched is still refused.
        assert!(refused(&mut pg, &[ONE, LATER]).await.contains("differs"));
        assert!(refused(&mut pg, &[(1, "SELECT 1")]).await.contains("differs"));
        // Adding or removing the mark changes the file.
        assert!(refused(&mut pg, &[ONE, (2, "ALTER TABLE notes ADD COLUMN pinned boolean NOT NULL DEFAULT false")]).await.contains("differs"));
        Ok(())
    });
}

#[test]
fn one_unmarked_migration_among_the_newer_ones_refuses() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        migrate(&mut pg, &[ONE, SAFE, UNMARKED]).await?;
        for older in [&[ONE][..], &[ONE, SAFE]] {
            assert!(refused(&mut pg, older).await.contains("migration 3, which this build does not, and it is not marked"));
        }
        // A marked one after it changes nothing.
        migrate(&mut pg, &[ONE, SAFE, UNMARKED, (4, "-- mote:rollback-safe\nCREATE TABLE more ()")]).await?;
        assert!(refused(&mut pg, &[ONE, SAFE]).await.contains("migration 3"));
        assert_eq!(migrate(&mut pg, &[ONE, SAFE, UNMARKED]).await?, 4);
        Ok(())
    });
}

/// The history as mote 0.1 and 0.2 wrote it: no `rollback_safe` column.
async fn written_by_an_older_mote(pg: &mut Pg, files: &[(i64, &str)]) -> Result<(), Error> {
    pg.batch("CREATE TABLE _lean_migrations (version bigint PRIMARY KEY, at timestamptz NOT NULL DEFAULT now(), checksum bytea NOT NULL)").await?;
    for &(version, sql) in files {
        pg.batch(sql).await?;
        older_insert(pg, version, sql).await?;
    }
    Ok(())
}

async fn older_insert(pg: &mut Pg, version: i64, sql: &str) -> Result<(), Error> {
    pg.query("INSERT INTO _lean_migrations (version, checksum) VALUES ($1, $2)", &[Param::Int8(version), Param::Bytea(&sha256(sql.as_bytes()))], |_| {}).await?;
    Ok(())
}

#[test]
fn a_history_from_an_older_mote_gets_the_column_and_the_marks_it_missed() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        written_by_an_older_mote(&mut pg, &[ONE, SAFE]).await?;
        // Without a record of a mark, a newer version is refused.
        assert!(refused(&mut pg, &[ONE]).await.contains("migration 2"));
        // A build that has the file reads the mark in it and records it.
        assert_eq!(migrate(&mut pg, &[ONE, SAFE]).await?, 2);
        assert_eq!(count(&mut pg, "SELECT count(*) FROM _lean_migrations WHERE rollback_safe").await?, 1);
        assert_eq!(migrate(&mut pg, &[ONE]).await?, 2);
        // An older mote can still write to the table, and what it writes is unmarked.
        older_insert(&mut pg, 3, "SELECT 1").await?;
        assert!(refused(&mut pg, &[ONE, SAFE]).await.contains("migration 3"));
        Ok(())
    });
}

#[test]
fn two_builds_run_side_by_side() {
    run(async |schema| {
        let (mut old, mut new) = (schema.connect().await?, schema.connect().await?);
        migrate(&mut old, &[ONE]).await?;
        static ADD: &str = "INSERT INTO notes (body) VALUES ('old') RETURNING id";
        static READ: &str = "SELECT count(*) FROM notes WHERE body = 'old'";
        static ALL: &str = "SELECT * FROM notes";
        old.query(ADD, &[], |_| {}).await?;
        old.query(ALL, &[], |_| {}).await?;
        assert_eq!(count(&mut old, READ).await?, 1);
        // The new build migrates while the old one has its statements prepared.
        assert_eq!(migrate(&mut new, &[ONE, SAFE]).await?, 2);
        old.query(ADD, &[], |_| {}).await?;
        assert_eq!(count(&mut old, READ).await?, 2);
        // `*` changed its result: PostgreSQL refuses the prepared statement once, then it is read anew.
        assert_eq!(old.query(ALL, &[], |_| {}).await.err().unwrap().sqlstate(), Some("0A000"));
        assert_eq!(old.query(ALL, &[], |mut row| {
            // An old build reads the columns it knows and passes over what was added after them.
            assert!(row.int8().unwrap().is_some());
            assert_eq!(row.text().unwrap(), Some("old"));
        }).await?, 2);
        // And the old build restarts, or is rolled back to, while the new one runs.
        assert_eq!(migrate(&mut old, &[ONE]).await?, 2);
        Ok(())
    });
}
