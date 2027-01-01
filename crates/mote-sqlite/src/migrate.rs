use crate::Error;
use mote::hash::sha256;
use rusqlite::{Connection, TransactionBehavior, params};

/// Applies ordered, positive versions in one transaction, and returns the version the database is at. Pass the full
/// history: an applied version that was edited or is missing from `files` is an error, and so is a newer database.
/// Foreign keys are checked at the end instead of on the way, so that a migration can build a table anew.
pub fn migrate(c: &mut Connection, files: &[(i64, &str)]) -> Result<i64, Error> {
    let bad = |why: String| Err(Error::Migration(why));
    if files.first().is_some_and(|f| f.0 < 1) || files.windows(2).any(|f| f[0].0 >= f[1].0) { return bad("versions have to be positive and in order".into()) }
    // Inside a transaction this setting does nothing.
    c.pragma_update(None, "foreign_keys", false)?;
    let done = apply(c, files);
    c.pragma_update(None, "foreign_keys", true)?;
    done
}

fn apply(c: &mut Connection, files: &[(i64, &str)]) -> Result<i64, Error> {
    let bad = |why: String| Err(Error::Migration(why));
    let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    t.execute_batch("CREATE TABLE IF NOT EXISTS mote_migrations(version INTEGER PRIMARY KEY, sha256 BLOB NOT NULL, applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ')))")?;
    let applied: Vec<(i64, Vec<u8>)> = t.prepare("SELECT version, sha256 FROM mote_migrations ORDER BY version")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    for (version, sum) in &applied {
        match files.iter().find(|f| f.0 == *version) {
            None => return bad(format!("the database has version {version}, which this program does not know")),
            Some((_, sql)) if sha256(sql.as_bytes())[..] != sum[..] => return bad(format!("version {version} was edited after it was applied")),
            Some(_) => {}
        }
    }
    let at = applied.last().map_or(0, |a| a.0);
    let mut changed = false;
    for (version, sql) in files.iter().filter(|f| !applied.iter().any(|a| a.0 == f.0)) {
        if *version < at { return bad(format!("version {version} comes before {at}, which was already applied")) }
        t.execute_batch(sql).map_err(|e| Error::Migration(format!("version {version}: {e}")))?;
        if t.is_autocommit() { return bad(format!("version {version} ends the transaction that all of them share")) }
        t.execute("INSERT INTO mote_migrations(version, sha256) VALUES(?1, ?2)", params![version, &sha256(sql.as_bytes())[..]])?;
        changed = true;
    }
    if changed && t.prepare("PRAGMA foreign_key_check")?.exists([])? { return bad("a row refers to one that is not there".into()) }
    t.commit()?;
    Ok(files.last().map_or(at, |f| f.0.max(at)))
}
