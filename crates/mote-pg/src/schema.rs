use crate::{Error, Param, Pg, WAIT, bad, scram::sha256, types::Read};
use mote::log::{self, F};
use std::io;

/// The types inferred by PostgreSQL for a prepared statement. Types are PostgreSQL OIDs.
#[derive(Debug, PartialEq, Eq)]
pub struct Description { pub params: Vec<u32>, pub columns: Vec<Column> }

/// One column of a statement's result.
#[derive(Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub type_oid: u32,
    /// Whether the source is nullable in pg_attribute, or has no identifiable table column.
    /// An outer join or grouping set can still emit NULL for a NOT NULL source column.
    pub nullable: bool,
    /// Relation OID and attribute number from RowDescription, when reported by PostgreSQL.
    pub source: Option<(u32, i16)>,
}

impl Pg {
    /// Prepares and describes one statement without executing it.
    /// Parameter and result types are OIDs. Column nullability describes the source declaration.
    /// Treat the columns of outer joins and grouping sets as potentially NULL.
    pub async fn describe(&mut self, sql: &str) -> Result<Description, Error> {
        self.begin_now().await?;
        if sql.contains('\0') { return Err(bad("NUL in PostgreSQL statement").into()); }
        let at = self.begin(b'P');
        self.w.push(0);
        self.w.extend_from_slice(sql.as_bytes());
        self.w.extend_from_slice(&[0, 0, 0]);
        if let Err(e) = self.finish(at) { self.w.clear(); return Err(e.into()); }
        self.w.extend_from_slice(b"D\0\0\0\x06S\0S\0\0\0\x04");
        let mut desc = Description { params: Vec::new(), columns: Vec::new() };
        self.exchange(&mut |kind, bytes| {
            let mut r = Read(bytes);
            match kind {
                b't' => {
                    let n = u16::from_be_bytes(r.take()?);
                    for _ in 0..n { desc.params.push(u32::from_be_bytes(r.take()?)); }
                    r.end()?;
                }
                b'T' => {
                    let n = u16::from_be_bytes(r.take()?);
                    for _ in 0..n {
                        let name = r.cstr()?.to_owned();
                        let relation = u32::from_be_bytes(r.take()?);
                        let attnum = i16::from_be_bytes(r.take()?);
                        let type_oid = u32::from_be_bytes(r.take()?);
                        r.bytes(8)?; // type size, modifier and format code
                        let source = (relation != 0 && attnum != 0).then_some((relation, attnum));
                        desc.columns.push(Column { name, type_oid, nullable: true, source });
                    }
                    r.end()?;
                }
                _ => {}
            }
            Ok(())
        }).await?;
        let mut tables: Vec<_> = desc.columns.iter().filter_map(|c| c.source.map(|(oid, _)| i64::from(oid))).collect();
        tables.sort_unstable();
        tables.dedup();
        if !tables.is_empty() {
            let mut error = None;
            self.query("SELECT attrelid::bigint, attnum FROM pg_catalog.pg_attribute WHERE attrelid = ANY($1::oid[]) AND attnotnull AND NOT attisdropped",
                &[Param::Int8Array(&tables)], |mut row| {
                    let source = (|| Ok::<_, io::Error>(row.int8()?.zip(row.int2()?)))();
                    match source {
                        Ok(Some((oid, att))) => for c in &mut desc.columns { if c.source == Some((oid as u32, att)) { c.nullable = false; } },
                        Ok(None) => error = Some(bad("unexpected NULL in pg_attribute")),
                        Err(e) => error = Some(e),
                    }
                }).await?;
            if let Some(e) = error { return Err(e.into()); }
        }
        Ok(desc)
    }
}

/// Whether a migration says that builds without it can run on the schema it leaves: the line
/// `-- mote:rollback-safe` among the comments it starts with. `mote sql --check` tests the claim.
pub fn rollback_safe(sql: &str) -> bool {
    leading(sql).any(|l| l == "-- mote:rollback-safe")
}

/// The checksums a migration lists in `-- mote:replaces <sha256>` lines among the comments it starts
/// with: earlier texts of it, which [`migrate`] accepts as applied. A line that does not read as 64 hex
/// digits is an error.
pub fn replaces(sql: &str) -> Result<Vec<[u8; 32]>, Error> {
    leading(sql).filter_map(|line| Some((line, line.strip_prefix("-- mote:replaces")?))).map(|(line, rest)| {
        let hex = rest.strip_prefix(' ').filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        let hex = hex.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("write `-- mote:replaces <64 hex digits>`, not `{line}`")))?;
        Ok(std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap_or_default()))
    }).collect()
}

/// The lines of the comments a file starts with, and the blank ones among them.
fn leading(sql: &str) -> impl Iterator<Item = &str> {
    sql.lines().map(str::trim).take_while(|l| l.is_empty() || l.starts_with("--"))
}

/// Applies ordered, positive versions atomically under a transaction-scoped advisory lock.
/// Pass the full history. An applied version that was edited, is unchecksummed or is missing from
/// `files` is an error, except newer ones that were all marked [`rollback_safe`]: an older build
/// starts on their schema. An edited file that [`replaces`] the recorded checksum counts as applied: it is
/// not run, and the record stays as it is. Returns the version the database is at.
/// Migration SQL runs through PL/pgSQL and must be usable inside a transaction. It may take as long as it needs,
/// and so may waiting for another instance that is migrating.
pub async fn migrate(pg: &mut Pg, files: &[(i64, &str)]) -> Result<i64, Error> {
    check_files(files)?;
    loop {
        let mut tx = pg.transaction().await?;
        tx.wait = 0;
        let result = apply(&mut tx, files).await;
        let result = match result {
            Ok(version) => tx.commit().await.map(|()| version),
            Err(e) => { let _ = tx.rollback().await; Err(e) }
        };
        pg.wait = WAIT;
        // CREATE EXTENSION IF NOT EXISTS fails if someone else, such as a test in another schema, has just created
        // the same one. It exists now, so this ends.
        if !matches!(&result, Err(e) if e.constraint() == Some("pg_extension_name_index")) { return result }
    }
}

/// Records files numbered 1 through `through` as applied if mote's migration history is empty.
/// The caller must first verify that the database already has the schema from those files.
/// Uses the migrate lock and transaction, without running any file or reading another migration ledger.
pub async fn adopt(pg: &mut Pg, files: &[(i64, &str)], through: i64) -> Result<(), Error> {
    check_files(files)?;
    let prefix = usize::try_from(through).ok().and_then(|n| files.get(..n))
        .filter(|files| files.last().is_some_and(|(version, _)| *version == through))
        .ok_or_else(|| bad("adopt requires migration files numbered 1 through the requested version"))?;
    let mut tx = pg.transaction().await?;
    tx.wait = 0;
    let result = async {
        tx.batch(LOCK_HISTORY).await?;
        tx.batch(PREPARE_HISTORY).await?;
        if tx.query("SELECT 1 FROM _lean_migrations LIMIT 1", &[], |_| {}).await? != 0 { return Ok(()) }
        for &(version, sql) in prefix {
            replaces(sql)?;
            let checksum = sha256(sql.as_bytes());
            tx.query(RECORD_MIGRATION, &[Param::Int8(version), Param::Bytea(&checksum), Param::Bool(rollback_safe(sql))], |_| {}).await?;
        }
        Ok(())
    }.await;
    let result = match result {
        Ok(()) => tx.commit().await,
        Err(e) => { let _ = tx.rollback().await; Err(e) }
    };
    pg.wait = WAIT;
    result
}

fn check_files(files: &[(i64, &str)]) -> Result<(), Error> {
    let mut previous = 0;
    for &(version, sql) in files {
        if version <= previous || sql.contains('\0') { return Err(bad("migrations must have strictly increasing positive versions and valid SQL").into()); }
        previous = version;
    }
    Ok(())
}

// A snapshot taken before waiting for the lock would miss the other migrator's changes.
macro_rules! history_key {
    () => { "COALESCE(pg_catalog.hashtextextended('mote:migrate:' || NULLIF(pg_catalog.current_schema(), 'public'), 0), 7236001)" };
}
pub(super) const LOCK_HISTORY: &str = concat!("SET TRANSACTION ISOLATION LEVEL READ COMMITTED; SET LOCAL statement_timeout = 0; SELECT pg_catalog.pg_advisory_xact_lock(", history_key!(), ")");
#[cfg(test)]
pub(super) const HISTORY_KEY: &str = concat!("SELECT ", history_key!());
const PREPARE_HISTORY: &str = "CREATE TABLE IF NOT EXISTS _lean_migrations (version bigint PRIMARY KEY, at timestamptz NOT NULL DEFAULT now(), checksum bytea NOT NULL); ALTER TABLE _lean_migrations ADD COLUMN IF NOT EXISTS checksum bytea, ADD COLUMN IF NOT EXISTS rollback_safe boolean";
const RECORD_MIGRATION: &str = "INSERT INTO _lean_migrations (version, checksum, rollback_safe) VALUES ($1, $2, $3)";

const DIFFERS: &str = "applied migration version or checksum differs from the supplied history";

async fn apply(pg: &mut Pg, files: &[(i64, &str)]) -> Result<i64, Error> {
    pg.batch(LOCK_HISTORY).await?;
    #[cfg(any(test, feature = "test"))]
    pg.batch(crate::test::LOCK_MIGRATION_SLOT).await?;
    pg.batch(PREPARE_HISTORY).await?;
    let last = files.last().map_or(0, |f| f.0);
    let mut applied = 0;
    let mut invalid = None;
    // The newest version that only a later build knows.
    let mut newer = None;
    pg.query("SELECT version, checksum, rollback_safe FROM _lean_migrations ORDER BY version", &[], |mut row| {
        if invalid.is_some() { return; }
        let version = row.int8().ok().flatten();
        let checksum = row.bytea().ok().flatten();
        let safe = row.bool().ok().flatten() == Some(true);
        match (files.get(applied), version, checksum) {
            (Some(&(want, sql)), Some(have), Some(hash)) if have == want && hash == sha256(sql.as_bytes()) => applied += 1,
            // Read only now that the text differs. The record is left alone, so the build with the old text still starts.
            (Some(&(want, sql)), Some(have), Some(hash)) if have == want => match replaces(sql) {
                Ok(old) if old.iter().any(|old| old == hash) => applied += 1,
                Ok(_) => invalid = Some(bad(DIFFERS).into()),
                Err(e) => invalid = Some(e),
            },
            (_, _, None) => invalid = Some(bad("applied migration has no checksum").into()),
            (None, Some(have), _) if safe => newer = Some(have),
            (None, Some(have), _) => invalid = Some(io::Error::new(io::ErrorKind::InvalidData,
                format!("the database has migration {have}, which this build does not, and it is not marked rollback-safe")).into()),
            _ => invalid = Some(bad(DIFFERS).into()),
        }
    }).await?;
    if let Some(e) = invalid { return Err(e); }
    for &(version, sql) in &files[applied..] {
        replaces(sql)?;
        // SPI executes the file inside this transaction and rejects its transaction-control commands.
        // Distinct dollar delimiters let the SQL contain quotes and its own DO blocks.
        let mut tags = (0..).map(|i| format!("$mote_{i}$")).filter(|tag| !sql.contains(tag));
        let (body, literal) = (tags.next().unwrap(), tags.next().unwrap());
        pg.batch(&format!("DO {body}BEGIN EXECUTE {literal}{sql}{literal}; END{body}")).await?;
        let checksum = sha256(sql.as_bytes());
        pg.query(RECORD_MIGRATION, &[Param::Int8(version), Param::Bytea(&checksum), Param::Bool(rollback_safe(sql))], |_| {}).await?;
    }
    if let Some(newer) = newer {
        log::event("info", "the schema is newer than this build", &[("schema", F::N(newer)), ("build", F::N(last))]);
    }
    Ok(newer.unwrap_or(last))
}
