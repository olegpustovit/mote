//! A build that is older than the database: what it starts on and what it refuses.
use super::run;
use crate::{Error, Param, Pg, adopt, migrate, sha256};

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
fn a_history_from_an_older_mote_gets_the_column() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        written_by_an_older_mote(&mut pg, &[ONE]).await?;
        assert_eq!(migrate(&mut pg, &[ONE, SAFE]).await?, 2);
        assert_eq!(migrate(&mut pg, &[ONE]).await?, 2);
        // An older mote can still write to the table, and what it writes counts as unmarked.
        older_insert(&mut pg, 3, "-- mote:rollback-safe\nSELECT 1").await?;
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

/// ONE as first released, with a comment that a tool left.
const OLD: (i64, &str) = (1, "-- +goose Up\nCREATE TABLE notes (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text NOT NULL)");

fn hex(sql: &str) -> String {
    sha256(sql.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// ONE without that comment, listing the checksums of `old`.
fn tidied(old: &[&str]) -> String {
    old.iter().map(|sql| format!("-- mote:replaces {}\n", hex(sql))).chain([ONE.1.to_owned()]).collect()
}

async fn recorded(pg: &mut Pg) -> Result<Vec<u8>, Error> {
    let mut hash = Vec::new();
    pg.query("SELECT checksum FROM _lean_migrations WHERE version = 1", &[], |mut row| hash = row.bytea().unwrap().unwrap().to_vec()).await?;
    Ok(hash)
}

#[test]
fn a_text_that_replaces_the_applied_one_is_not_run_and_the_old_build_still_starts() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        migrate(&mut pg, &[OLD]).await?;
        let new = tidied(&[OLD.1]);
        // Running it again would fail: the table exists.
        assert_eq!(migrate(&mut pg, &[(1, &new), SAFE]).await?, 2);
        assert_eq!(recorded(&mut pg).await?, sha256(OLD.1.as_bytes()));
        assert_eq!(migrate(&mut pg, &[OLD]).await?, 2, "rolled back to the build with the old text");
        // Several lines, with the one needed anywhere among them.
        assert_eq!(migrate(&mut pg, &[(1, &tidied(&["SELECT 1", OLD.1, "SELECT 2"])), SAFE]).await?, 2);
        // The previous text is not what this database recorded.
        for unlisted in [tidied(&[]), tidied(&["SELECT 1"]), tidied(&[&new]), format!("SELECT 1;\n{new}")] {
            assert!(refused(&mut pg, &[(1, &unlisted), SAFE]).await.contains("differs from the supplied history"), "{unlisted}");
        }
        // A listed checksum does not excuse another version.
        assert!(refused(&mut pg, &[(2, &new)]).await.contains("differs"));
        Ok(())
    });
}

#[test]
fn a_fresh_database_records_the_new_text() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let new = tidied(&[OLD.1]);
        assert_eq!(migrate(&mut pg, &[(1, &new)]).await?, 1);
        assert_eq!(recorded(&mut pg).await?, sha256(new.as_bytes()));
        assert!(refused(&mut pg, &[OLD]).await.contains("differs"), "it never had the old text");
        Ok(())
    });
}

#[test]
fn adopt_records_the_new_text_and_leaves_a_history_alone() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let new = tidied(&[OLD.1]);
        pg.batch(OLD.1).await?;
        adopt(&mut pg, &[(1, &new)], 1).await?;
        assert_eq!(recorded(&mut pg).await?, sha256(new.as_bytes()));
        assert_eq!(migrate(&mut pg, &[(1, &new)]).await?, 1);
        // With a history already there, adopt does nothing and migrate reads the line.
        pg.query("UPDATE _lean_migrations SET checksum = $1", &[Param::Bytea(&sha256(OLD.1.as_bytes()))], |_| {}).await?;
        adopt(&mut pg, &[(1, &new)], 1).await?;
        assert_eq!(recorded(&mut pg).await?, sha256(OLD.1.as_bytes()));
        assert_eq!(migrate(&mut pg, &[(1, &new)]).await?, 1);
        Ok(())
    });
}

#[test]
fn a_malformed_replaces_line_is_refused() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        let good = hex(OLD.1);
        let bad = ["", "x", &good[1..], &format!("{good}0"), &format!("+{}", &good[1..]), &format!("{good} {good}"), &format!(" {good}")]
            .map(|h| format!("-- mote:replaces {h}\n{}", ONE.1));
        let bad = bad.into_iter().chain([format!("-- mote:replaces\n{}", ONE.1), format!("-- mote:replaces={good}\n{}", ONE.1)]);
        for sql in bad {
            assert!(refused(&mut pg, &[(1, &sql)]).await.contains("write `-- mote:replaces <64 hex digits>`"), "{sql}");
            assert!(adopt(&mut pg, &[(1, &sql)], 1).await.is_err(), "{sql}");
        }
        // Nothing was run or recorded, and an upgraded database refuses it too, even beside a right line.
        migrate(&mut pg, &[OLD]).await?;
        let sql = format!("-- mote:replaces {good}\n-- mote:replaces nope\n{}", ONE.1);
        assert!(refused(&mut pg, &[(1, &sql)]).await.contains("nope"));
        // After the first statement it is a comment like any other, and hex may be in capitals.
        assert!(crate::replaces("SELECT 1;\n-- mote:replaces nope")?.is_empty());
        assert_eq!(crate::replaces(&format!("-- about\n\n  -- mote:replaces {}  \nSELECT 1", good.to_uppercase()))?, [sha256(OLD.1.as_bytes())]);
        Ok(())
    });
}
