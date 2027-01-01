//! `mote sql`: asks a real PostgreSQL what every query in `src/sql/*.sql` takes and returns, and
//! writes `src/db.rs`. The server it asks has the app's migrations applied to a throwaway database,
//! by the same `mote_pg::migrate` the app runs.
//!
//! ```sql
//! -- name: get(id) -> Item
//! SELECT id, title FROM items WHERE id = $1;
//! ```
//!
//! Parameters are named in order; `name?` may be NULL. `-> Item` names the row type, which queries
//! may share. A column is `Option` when it can be NULL; `AS "n!"` or `AS "n?"` overrules that.
//!
//! Migrations marked rollback-safe are tested for it (`compat`): `--check` fails on a wrong mark,
//! unless the previous release has the file, which then cannot be edited.
use crate::{Result, json, pg, project};
use mote_pg::{Param as Value, Pg};
use std::{collections::BTreeSet, fmt::Write as _, path::Path};

mod compat;
mod render;

pub fn run(args: &[String]) -> Result {
    let (check, previous) = match args {
        [] => (false, None),
        [flag] if flag == "--check" => (true, None),
        [flag, option, rev] if flag == "--check" && option == "--previous" => (true, Some(rev.clone())),
        _ => return Err("usage: mote sql [--check [--previous <commit that is deployed>]]".into()),
    };
    let project = project::Project::find()?;
    let path = project.root.join("src/db.rs");
    let (root, url) = (project.root.clone(), project.database_url()?);
    let told = previous.is_some();
    let (code, wrong, notes) = pg::run(async move || generate(&root, &url, check, previous).await)?;
    for note in &notes {
        println!("mote sql: {note}");
    }
    for wrong in &wrong {
        eprintln!("mote sql: {wrong}");
    }
    if check && !wrong.is_empty() {
        let deployed = if told { "" } else { ". A migration that is deployed cannot be edited: name the deployed commit, `mote check --previous <commit>` (or `mote sql --check --previous <commit>`)" };
        return Err(format!("a migration marked rollback-safe is not: fix it, or remove the mark{deployed}"));
    }
    let code = project::rustfmt(&project.root, code)?;
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if current == code {
        println!("src/db.rs is up to date");
        Ok(())
    } else if check {
        Err("src/db.rs is out of date: run `mote sql` and commit the result".into())
    } else {
        project::write(&path, code)?;
        println!("wrote src/db.rs");
        Ok(())
    }
}

pub struct Migration {
    pub version: i64,
    pub file: String,
}

#[derive(Clone)]
pub struct Param {
    pub name: String,
    pub optional: bool,
}

#[derive(Clone)]
pub struct Query {
    pub name: String,
    pub params: Vec<Param>,
    pub row: Option<String>,
    pub pipe: bool,
    pub sql: String,
    /// Line of the file on which the statement starts.
    pub line: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Bool,
    I16,
    I32,
    I64,
    F32,
    F64,
    Text,
    TextArray,
    Bytes,
    Uuid,
    Json,
    Jsonb,
    Timestamp,
    Date,
    Numeric,
}

#[derive(PartialEq)]
pub struct Field {
    /// The column name without `!` or `?`: the JSON key.
    pub key: String,
    pub ident: String,
    pub kind: Kind,
    pub nullable: bool,
}

/// How a parameter is passed: a variant of `mote_pg::Param`, or text that the statement casts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Arg {
    Text,
    I16,
    I32,
    I64,
    Bool,
    Bytes,
    Timestamp,
    Uuid,
    Jsonb,
    TextArray,
    I64Array,
    F32,
    F64,
    Date,
    Numeric,
    /// A type `Param` has no variant for, such as an enum or `json`.
    Cast,
}

impl Arg {
    fn of(base: u32) -> Self {
        match base {
            19 | 25 | 705 | 1043 => Arg::Text,
            21 => Arg::I16,
            23 => Arg::I32,
            20 => Arg::I64,
            16 => Arg::Bool,
            17 => Arg::Bytes,
            1184 => Arg::Timestamp,
            2950 => Arg::Uuid,
            3802 => Arg::Jsonb,
            1009 | 1015 => Arg::TextArray,
            1016 => Arg::I64Array,
            700 => Arg::F32,
            701 => Arg::F64,
            1082 => Arg::Date,
            1700 => Arg::Numeric,
            _ => Arg::Cast,
        }
    }

    /// The type the server is told when the generated code sends this.
    fn declared(self) -> &'static str {
        match self {
            Arg::I16 => "int2",
            Arg::I32 => "int4",
            Arg::I64 => "int8",
            Arg::Bool => "bool",
            Arg::Bytes => "bytea",
            Arg::Timestamp => "timestamptz",
            Arg::Uuid => "uuid",
            Arg::Jsonb => "jsonb",
            Arg::TextArray => "text[]",
            Arg::I64Array => "int8[]",
            Arg::F32 => "float4",
            Arg::F64 => "float8",
            Arg::Date => "date",
            Arg::Numeric => "numeric",
            Arg::Text | Arg::Cast => "text",
        }
    }
}

pub struct Typed {
    /// Its `sql` is what will be sent, with any casts added.
    pub query: Query,
    pub params: Vec<Arg>,
    pub fields: Vec<Field>,
}

/// The code, what is wrong with the marks on migrations, and what would be if their files could still
/// be edited.
async fn generate(root: &Path, url: &str, check: bool, previous: Option<String>) -> Result<(String, Vec<String>, Vec<String>)> {
    let migrations = migrations(root)?;
    let modules = sql_files(root)?;
    let mut sources = Vec::new();
    for m in &migrations {
        sources.push((m.version, project::read(&root.join("migrations").join(&m.file))?));
    }

    // What is said about the mark of a migration, after the migration's index.
    let mut marks = Vec::new();
    for (i, (m, (_, sql))) in migrations.iter().zip(&sources).enumerate() {
        if let Some(line) = compat::misplaced(sql) {
            marks.push((i, format!("migrations/{}:{line}: this is not read as a mark: write `-- mote:rollback-safe` in the comments the file starts with", m.file)));
        }
    }
    let told = previous.is_some();
    let release = if check { previous_release(root, &migrations, &sources, previous)? } else { None };
    // The files the previous release has are as they were there, or it was refused above.
    let shipped = release.as_ref().map(|(release, _)| (release.len(), release.rev.clone()));

    let database = pg::scratch_base(pg::database_of(url)?);
    let [name, older] = scratch_names(&database, std::process::id());
    let mut admin = pg::connect(&pg::with_database(url, "postgres")).await?;
    drop_leftovers(&mut admin, &database).await?;
    // Held while this run lives, so that no other run takes its database for a leftover.
    lock(&mut admin, &name, "pg_advisory_lock").await?;
    let scratch = pg::with_database(url, &name);
    admin.batch(&format!("CREATE DATABASE \"{name}\"")).await.map_err(pg::say)?;
    // Whatever happens next, the database goes again.
    let typed = read_types(&scratch, &migrations, &sources, modules, &mut marks).await;
    drop_scratch(&mut admin, &name).await;
    let typed = typed?;
    let (has, rev) = shipped.unwrap_or_default();
    let (mut wrong, mut notes) = (Vec::new(), Vec::new());
    for (i, why) in marks {
        if i >= has {
            wrong.push(why);
            continue;
        }
        let taken = if told { "" } else { ", taken as deployed (`--previous` says which commit is)" };
        notes.push(format!("{why}\n  A note, not a failure: {rev} has this file{taken}, so it has run and cannot be edited. Its mark still lets a build from before it start: roll back that far only if you know that build works."));
    }
    if let Some((release, Some(upto))) = release {
        lock(&mut admin, &older, "pg_advisory_lock").await?;
        admin.batch(&format!("CREATE DATABASE \"{older}\"")).await.map_err(pg::say)?;
        let found = match pg::connect(&pg::with_database(url, &older)).await {
            Ok(mut db) => release.check(&mut db, &sources, upto).await,
            Err(e) => Err(e),
        };
        drop_scratch(&mut admin, &older).await;
        wrong.extend(found?);
    }
    Ok((render::file(&migrations, &typed)?, wrong, notes))
}

/// The two scratch databases a run may make. Each has a name of its own: a drop that takes longer
/// than a statement may leaves the first behind, and the second must not run into it. The second's
/// number is no process's, as Linux numbers them below 2^22.
fn scratch_names(database: &str, pid: u32) -> [String; 2] {
    [pid, pid + (1 << 22)].map(|n| format!("{database}_sql_{n}"))
}

async fn drop_scratch(admin: &mut Pg, name: &str) {
    if let Err(e) = admin.batch(&format!("DROP DATABASE \"{name}\" WITH (FORCE)")).await {
        eprintln!("mote sql: could not drop {name}: {}", pg::say(e));
    }
}

/// The previous release, and how much of the history it accepts if that is more than it has: then
/// its queries are held against that schema. Given by `--previous`, else read from git as the state
/// before the newest migration.
fn previous_release(root: &Path, migrations: &[Migration], sources: &[(i64, String)], rev: Option<String>) -> Result<Option<(compat::Release, Option<usize>)>> {
    let Some(newest) = migrations.last() else { return Ok(None) };
    let asked = rev.is_some();
    // A first migration has nothing before it.
    if !asked && migrations.len() < 2 {
        return Ok(None);
    }
    let marked = sources.iter().any(|s| mote_pg::rollback_safe(&s.1));
    let Some(rev) = rev.or_else(|| compat::before(root, &newest.file)) else {
        if marked {
            println!("mote sql: no commit before migrations/{} to take the previous queries from: they are not checked", newest.file);
        }
        return Ok(None);
    };
    let release = compat::release(root, &rev)?;
    let upto = release.accepts(sources)?;
    // Said where it can still be changed: before the commit, or when a release is being made.
    let refused = &migrations[upto.unwrap_or(release.len()).min(migrations.len())..];
    if (asked || rev == "HEAD") && !refused.is_empty() {
        println!("mote sql: a build of {rev} will refuse the database once migrations/{} has run: it is not marked rollback-safe", refused[0].file);
    }
    Ok(Some((release, upto)))
}

/// Scratch databases of runs that were interrupted before they could clean up: `<database>_sql_<pid>`
/// that nothing holds the lock of. The server frees a lock when its connection goes, however it goes.
async fn drop_leftovers(admin: &mut Pg, database: &str) -> Result {
    static SQL: &str = "SELECT datname::text FROM pg_catalog.pg_database \
                        WHERE starts_with(datname, $1) AND substr(datname, length($1) + 1) ~ '^[0-9]+$'";
    let mut found = Vec::new();
    let prefix = format!("{database}_sql_");
    let params = [Value::Text(&prefix)];
    admin.query(SQL, &params, |mut row| found.extend(row.text().ok().flatten().map(str::to_owned))).await.map_err(pg::say)?;
    for name in found {
        if lock(admin, &name, "pg_try_advisory_lock").await? {
            match admin.batch(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)")).await {
                Ok(_) => eprintln!("mote sql: dropped {name}, left behind by an interrupted run"),
                Err(e) => eprintln!("mote sql: could not drop {name}: {}", pg::say(e)),
            }
            lock(admin, &name, "pg_advisory_unlock").await?;
        }
    }
    Ok(())
}

/// One of PostgreSQL's advisory lock functions on a database name; false if it was not to be had.
async fn lock(admin: &mut Pg, name: &str, function: &str) -> Result<bool> {
    let sql = format!("SELECT {function}(hashtextextended($1, 0))::text");
    // The statement cache wants a static string; a command runs a few of these.
    let mut refused = false;
    admin.query(sql.leak(), &[Value::Text(name)], |mut row| refused = row.text().ok().flatten() == Some("false")).await.map_err(pg::say)?;
    Ok(!refused)
}

async fn read_types(
    url: &str,
    migrations: &[Migration],
    sources: &[(i64, String)],
    modules: Vec<(String, Vec<Query>)>,
    marks: &mut Vec<(usize, String)>,
) -> Result<Vec<(String, Vec<Typed>)>> {
    let mut db = pg::connect(url).await?;
    let history: Vec<(i64, &str)> = sources.iter().map(|(v, sql)| (*v, sql.as_str())).collect();
    for (i, m) in migrations.iter().enumerate() {
        // Nothing is older than the first.
        let before = if i > 0 && mote_pg::rollback_safe(&sources[i].1) { Some(compat::catalog(&mut db).await?) } else { None };
        // One more each time, so that a failure names its file.
        if let Err(e) = mote_pg::migrate(&mut db, &history[..=i]).await {
            return Err(migration_failed(&mut db, &m.file, &sources[i].1, e).await);
        }
        if let Some(before) = before {
            let after = compat::catalog(&mut db).await?;
            marks.extend(compat::broken(&before, &after).into_iter().map(|why| (i, format!("migrations/{}: {why}", m.file))));
        }
    }
    // The plan of a prepared statement must hold for every argument.
    db.batch("SET plan_cache_mode = force_generic_plan").await.map_err(pg::say)?;
    let mut typed = Vec::new();
    for (module, queries) in modules {
        let file = format!("src/sql/{module}.sql");
        let mut out = Vec::new();
        for query in queries {
            out.push(describe(&mut db, &file, query).await?);
        }
        typed.push((module, out));
    }
    Ok(typed)
}

/// `migrate` runs a file inside a function, where the server gives no position: run it again as it
/// stands, in the scratch database, to learn the line.
async fn migration_failed(db: &mut Pg, file: &str, sql: &str, first: mote_pg::Error) -> String {
    let again = match db.batch("BEGIN").await {
        Ok(_) => db.batch(sql).await.err(),
        Err(_) => None,
    };
    let at = again.as_ref().and_then(|e| e.position()).and_then(|p| place(sql, 0, p, &[], 1));
    let at = at.map(|(line, column)| format!(":{line}:{column}")).unwrap_or_default();
    format!("migrations/{file}{at}: {}", told(again.unwrap_or(first)))
}

async fn describe(db: &mut Pg, file: &str, mut query: Query) -> Result<Typed> {
    let at = format!("{file}:{}: {}", query.line, query.name);
    let mut found = db.describe(&query.sql).await.map_err(|e| at_query(file, &query, &query.sql, 0, &[], e))?;
    if found.params.len() != query.params.len() {
        return Err(format!(
            "{at}: the statement has {} parameters but the header names {}: write them as `-- name: {}(a, b)`",
            found.params.len(),
            query.params.len(),
            query.name
        ));
    }

    let (mut params, mut casts) = (Vec::new(), Vec::new());
    for &oid in &found.params {
        let kind = type_of(db, oid).await?;
        let arg = Arg::of(kind.base);
        params.push(arg);
        casts.push((arg == Arg::Cast).then_some(kind.sql));
    }
    let added;
    let written = std::mem::take(&mut query.sql);
    (query.sql, added) = cast_params(&written, &casts);

    // `SELECT pg_advisory_xact_lock($1)` has a column that holds nothing.
    if found.columns.iter().all(|c| c.type_oid == 2278) {
        found.columns.clear();
    }
    if query.pipe && !found.columns.is_empty() {
        return Err(format!("{at}: the pipe form requires a statement without result rows"));
    }
    if query.row.is_some() && found.columns.is_empty() {
        return Err(format!("{at}: names a row type but returns no columns"));
    }

    // Prepared with the types the generated code will send: a mismatch fails here, not at run time.
    // The plan then tells which side of an outer join each column is on.
    let plan = if params.is_empty() && found.columns.iter().all(|c| c.nullable) {
        Plan::unreadable()
    } else {
        let types: Vec<&str> = params.iter().map(|a| a.declared()).collect();
        let (types, nulls) = if params.is_empty() {
            (String::new(), String::new())
        } else {
            (format!("({})", types.join(", ")), format!("({})", vec!["NULL"; params.len()].join(", ")))
        };
        let prefix = format!("PREPARE mote_q{types} AS ");
        match db.batch(&format!("{prefix}{}", query.sql)).await {
            Ok(_) => {
                let plan = Plan::of(db, &format!("EXPLAIN (VERBOSE, FORMAT JSON) EXECUTE mote_q{nulls}")).await;
                db.batch("DEALLOCATE mote_q").await.map_err(pg::say)?;
                plan
            }
            // Only SELECT, INSERT, UPDATE, DELETE, MERGE and VALUES can be prepared; others have no parameters.
            Err(e) if e.sqlstate() == Some("42601") && params.is_empty() => Plan::unreadable(),
            Err(e) => return Err(at_query(file, &query, &query.sql, prefix.len(), &added, e)),
        }
    };

    let mut fields: Vec<Field> = Vec::new();
    for (i, column) in found.columns.iter().enumerate() {
        let (key, forced) = match column.name.as_bytes().last() {
            Some(b'!') => (&column.name[..column.name.len() - 1], Some(false)),
            Some(b'?') if column.name != "?column?" => (&column.name[..column.name.len() - 1], Some(true)),
            _ => (column.name.as_str(), None),
        };
        let ident = ident(&snake(key)).ok_or_else(|| format!("{at}: column {} needs a name: add `AS some_name`", i + 1))?;
        if fields.iter().any(|f| f.key == key || f.ident == ident) {
            return Err(format!("{at}: two columns are called {key}"));
        }
        let column_type = type_of(db, column.type_oid).await?;
        let kind = column_type.result().ok_or_else(|| {
            let cast = if column_type.sql.ends_with("[]") { format!("to_jsonb({key})") } else { format!("{key}::text") };
            format!("{at}: column {key} has type {}, which has no Rust mapping: cast it, as in `{cast}`", column_type.sql)
        })?;
        // `describe` knows the column's own NOT NULL; joins and grouping can still add NULLs.
        let nullable = forced.unwrap_or_else(|| column.nullable || plan.nullable(i));
        fields.push(Field { key: key.to_owned(), ident, kind, nullable });
    }
    Ok(Typed { query, params, fields })
}

struct Type {
    /// Behind any domains.
    base: u32,
    class: String,
    name: String,
    /// How the statement would write it.
    sql: String,
}

impl Type {
    /// The Rust mapping of a result column, if there is one.
    fn result(&self) -> Option<Kind> {
        Some(match self.base {
            16 => Kind::Bool,
            17 => Kind::Bytes,
            21 => Kind::I16,
            23 => Kind::I32,
            20 => Kind::I64,
            700 => Kind::F32,
            701 => Kind::F64,
            19 | 25 | 705 | 1042 | 1043 => Kind::Text,
            1009 => Kind::TextArray,
            114 => Kind::Json,
            3802 => Kind::Jsonb,
            1082 => Kind::Date,
            1700 => Kind::Numeric,
            1184 => Kind::Timestamp,
            2950 => Kind::Uuid,
            _ if self.class == "e" || self.name == "citext" => Kind::Text,
            _ => return None,
        })
    }
}

async fn type_of(db: &mut Pg, oid: u32) -> Result<Type> {
    static SQL: &str = "SELECT typtype::text, typbasetype::int8, typname::text, pg_catalog.format_type(oid, -1) \
                        FROM pg_catalog.pg_type WHERE oid = $1::int8::oid";
    let (mut base, mut written) = (oid, None);
    loop {
        let mut found = None;
        db.query(SQL, &[Value::Int8(base.into())], |mut row| {
            let mut read = || std::io::Result::Ok((row.text()?, row.int8()?, row.text()?, row.text()?));
            if let Ok((Some(class), Some(under), Some(name), Some(sql))) = read() {
                found = Some((class.to_owned(), under, name.to_owned(), sql.to_owned()));
            }
        })
        .await
        .map_err(pg::say)?;
        let (class, under, name, sql) = found.ok_or_else(|| format!("unknown type {base}"))?;
        let sql = written.take().unwrap_or(sql);
        if class == "d" {
            (base, written) = (u32::try_from(under).map_err(|_| "unknown domain type")?, Some(sql));
            continue;
        }
        return Ok(Type { base, class, name, sql });
    }
}

/// Where the string, quoted name, dollar quote or comment that starts at byte `i` of `sql` ends, and
/// whether it is a comment; None if none starts there.
fn opaque(sql: &str, i: usize) -> Option<(usize, bool)> {
    let b = sql.as_bytes();
    let past = |from: usize, end: &str| sql[from..].find(end).map_or(b.len(), |n| from + n + end.len());
    let end = match b[i] {
        quote @ (b'\'' | b'"') => {
            // In E'…' a backslash escapes; everywhere a doubled quote simply starts the next string.
            let escapes = quote == b'\'' && i > 0 && matches!(b[i - 1], b'e' | b'E') && !(i > 1 && word(b[i - 2]));
            let mut i = i + 1;
            loop {
                while i < b.len() && b[i] != quote {
                    i += if escapes && b[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
                match escapes.then(|| continued(b, i)).flatten() {
                    Some(next) => i = next,
                    None => break i.min(b.len()),
                }
            }
        }
        b'-' if b.get(i + 1) == Some(&b'-') => return Some((line_end(b, i), true)),
        b'/' if b.get(i + 1) == Some(&b'*') => {
            let (mut depth, mut i) = (0, i);
            while i < b.len() {
                match (b[i], b.get(i + 1)) {
                    (b'/', Some(b'*')) => (depth, i) = (depth + 1, i + 2),
                    (b'*', Some(b'/')) => (depth, i) = (depth - 1, i + 2),
                    _ => i += 1,
                }
                if depth == 0 {
                    break;
                }
            }
            return Some((i, true));
        }
        b'$' if (i == 0 || !word(b[i - 1])) && !b.get(i + 1).is_some_and(u8::is_ascii_digit) => {
            let tag = b[i + 1..].iter().take_while(|&&c| word(c) && c != b'$').count();
            match b.get(i + 1 + tag) {
                Some(b'$') => past(i + tag + 2, &sql[i..i + tag + 2]),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some((end, false))
}

/// A byte of an unquoted identifier.
fn word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// Where the line comment at `i` ends: PostgreSQL ends one at either line break.
fn line_end(b: &[u8], i: usize) -> usize {
    b[i..].iter().position(|&c| c == b'\n' || c == b'\r').map_or(b.len(), |n| i + n)
}

/// PostgreSQL reads `'a'`, a line break and `'b'` as one literal, with the escapes of the first: where
/// the second starts, past its quote, if one follows the literal that ended at `i`.
fn continued(b: &[u8], mut i: usize) -> Option<usize> {
    let mut broken = false;
    loop {
        match *b.get(i)? {
            b'\n' | b'\r' => (broken, i) = (true, i + 1),
            b' ' | b'\t' | 0x0c => i += 1,
            b'-' if b.get(i + 1) == Some(&b'-') => i = line_end(b, i),
            b'\'' => return broken.then_some(i + 1),
            _ => return None,
        }
    }
}

/// Turns `$n` into `$n::text::type` wherever `casts[n - 1]` names a type, leaving strings, quoted
/// names, dollar quotes and comments alone. Also says where it wrote them: the byte offset in the
/// result and the length of each, so that positions can be traced back.
fn cast_params(sql: &str, casts: &[Option<String>]) -> (String, Vec<(usize, usize)>) {
    let mut added = Vec::new();
    let b = sql.as_bytes();
    let (mut out, mut copied, mut i) = (String::new(), 0, 0);
    while i < b.len() {
        if let Some((end, _)) = opaque(sql, i) {
            i = end;
        } else if b[i] == b'$' && (i == 0 || !word(b[i - 1])) {
            let digits = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            let end = i + 1 + digits;
            let n: usize = sql[i + 1..end].parse().unwrap_or(0);
            if let Some(Some(cast)) = casts.get(n.wrapping_sub(1)) {
                out.push_str(&sql[copied..end]);
                let at = out.len();
                let _ = write!(out, "::text::{cast}");
                added.push((at, out.len() - at));
                copied = end;
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out.push_str(&sql[copied..]);
    (out, added)
}

/// The line and column of `file` for the server's position in `sql`, which began `prefix`
/// characters before the statement that starts on line `first`. `added` is what `cast_params` put in.
fn place(sql: &str, prefix: usize, position: u32, added: &[(usize, usize)], first: usize) -> Option<(usize, usize)> {
    let chars = (position as usize).checked_sub(prefix + 1)?;
    let mut byte = sql.char_indices().map(|c| c.0).chain([sql.len()]).nth(chars)?;
    // A position inside a cast, or after some, goes back to where the parameter was written.
    let mut removed = 0;
    for &(at, len) in added {
        if byte >= at + len {
            removed += len;
        } else if byte >= at {
            byte = at;
        }
    }
    byte -= removed;
    // The casts hold no newline, so lines and columns are those of the text without them.
    let mut plain = sql.to_owned();
    for &(at, len) in added.iter().rev() {
        plain.replace_range(at..at + len, "");
    }
    let before = plain.get(..byte)?;
    let line = before.matches('\n').count();
    let column = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
    Some((first + line, column))
}

/// What went wrong, as `file:line:column: name: message` when the server says where.
fn at_query(file: &str, query: &Query, sql: &str, prefix: usize, added: &[(usize, usize)], e: mote_pg::Error) -> String {
    let at = match e.position().and_then(|p| place(sql, prefix, p, added, query.line)) {
        Some((line, column)) => format!("{line}:{column}"),
        None => query.line.to_string(),
    };
    format!("{file}:{at}: {}: {}", query.name, told(e))
}

fn told(e: mote_pg::Error) -> String {
    let hint = e.hint().map(|h| format!("\n  hint: {h}")).unwrap_or_default();
    pg::say(e) + &hint
}

/// What the query plan says about NULLs added by joins and grouping sets.
#[derive(Default)]
struct Plan {
    /// Outer joins or grouping sets exist, so a NOT NULL column may still come out NULL.
    adds_nulls: bool,
    unreadable: bool,
    /// Aliases of tables that no outer join can null out.
    solid: BTreeSet<String>,
    /// The expression behind each output column.
    output: Vec<String>,
}

impl Plan {
    /// Claims nothing: any table column might be NULL.
    fn unreadable() -> Self {
        Self { unreadable: true, ..Self::default() }
    }

    async fn of(db: &mut Pg, explain: &str) -> Self {
        let mut text = None;
        // The statement cache wants a static string; a command runs once.
        let explain: &'static str = explain.to_owned().leak();
        let done = db.query(explain, &[], |mut row| text = row.text().ok().flatten().map(str::to_owned)).await;
        let Some(tree) = done.ok().and(text).and_then(|t| json::parse(&t)) else { return Self::unreadable() };
        let mut plan = Self::default();
        if let Some(root) = tree.list().first().and_then(|t| t.get("Plan")) {
            plan.output = root.get("Output").map_or(&[][..], json::Json::list).iter().filter_map(|o| o.str().map(str::to_owned)).collect();
            plan.walk(root, false);
        } else {
            plan.unreadable = true;
        }
        plan
    }

    fn walk(&mut self, node: &json::Json, nulled: bool) {
        let text = |key| node.get(key).and_then(json::Json::str);
        if let (false, Some(_), Some(alias)) = (nulled, text("Relation Name"), text("Alias")) {
            self.solid.insert(alias.to_owned());
        }
        let join = text("Join Type").unwrap_or("");
        self.adds_nulls |= matches!(join, "Left" | "Right" | "Full") || node.get("Grouping Sets").is_some();
        for child in node.get("Plans").map_or(&[][..], json::Json::list) {
            let side = child.get("Parent Relationship").and_then(json::Json::str).unwrap_or("");
            let lost = matches!((join, side), ("Left", "Inner") | ("Right", "Outer") | ("Full", "Inner" | "Outer"));
            self.walk(child, nulled || lost);
        }
    }

    /// Whether a NOT NULL table column in output position `i` can still be NULL.
    fn nullable(&self, i: usize) -> bool {
        if self.unreadable {
            return true;
        }
        let expression = self.output.get(i).map_or("", String::as_str);
        if expression.starts_with("NULL") {
            return true;
        }
        let alias = expression.split_once('.').map(|(a, _)| a.trim_matches('"'));
        self.adds_nulls && !alias.is_some_and(|a| self.solid.contains(a))
    }
}

/// `migrations/NNNN_name.sql`, in version order.
fn migrations(root: &Path) -> Result<Vec<Migration>> {
    versions(sql_names(&root.join("migrations"))?)
}

/// The files of a `migrations` directory by their numbers.
fn versions(files: Vec<String>) -> Result<Vec<Migration>> {
    let mut out = Vec::new();
    for file in files {
        let version = file.split('_').next().and_then(|v| v.parse().ok()).filter(|v| *v > 0);
        let version = version.ok_or_else(|| format!("migrations/{file}: name it like 0001_what_it_does.sql"))?;
        out.push(Migration { version, file });
    }
    out.sort_by_key(|m| m.version);
    if let Some(w) = out.windows(2).find(|w| w[0].version == w[1].version) {
        return Err(format!("migrations/{} and {} have the same number", w[0].file, w[1].file));
    }
    Ok(out)
}

fn sql_names(dir: &Path) -> Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut names: Vec<String> = entries.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with(".sql")).collect();
    names.sort();
    Ok(names)
}

fn sql_files(root: &Path) -> Result<Vec<(String, Vec<Query>)>> {
    let mut out = Vec::new();
    for file in sql_names(&root.join("src/sql"))? {
        let path = format!("src/sql/{file}");
        let module = file.trim_end_matches(".sql").to_owned();
        if ident(&module).as_deref() != Some(&module) {
            return Err(format!("{path}: the file name becomes a Rust module, so use letters, digits and _"));
        }
        let queries = queries(&project::read(&root.join(&path))?).map_err(|e| format!("{path}:{e}"))?;
        out.push((module, queries));
    }
    Ok(out)
}

/// Splits a file at its `-- name:` headers. Errors start with a line number.
fn queries(text: &str) -> Result<Vec<Query>> {
    let mut out: Vec<Query> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        if let Some(header) = line.trim().strip_prefix("-- name:") {
            let query = header_of(header).ok_or_else(|| format!("{n}: write `-- name: get(id) -> Item`"))?;
            if out.iter().any(|q| q.name == query.name) {
                return Err(format!("{n}: a second query called {}", query.name));
            }
            out.push(query);
        } else if let Some(q) = out.last_mut() {
            if q.sql.is_empty() {
                if line.trim().is_empty() || line.trim().starts_with("--") {
                    continue;
                }
                q.line = n;
            }
            let _ = writeln!(q.sql, "{line}");
        } else if !(line.trim().is_empty() || line.trim().starts_with("--")) {
            return Err(format!("{n}: SQL before the first `-- name:` header"));
        }
    }
    for q in &mut out {
        // Drop what follows the statement: blank lines, comments for the next query, the semicolon.
        let mut lines: Vec<&str> = q.sql.lines().collect();
        while lines.last().is_some_and(|l| l.trim().is_empty() || l.trim().starts_with("--")) {
            lines.pop();
        }
        q.sql = lines.join("\n").trim_end().trim_end_matches(';').trim_end().to_owned();
        if q.sql.is_empty() {
            return Err(format!("{}: {} has no statement", q.line, q.name));
        }
    }
    Ok(out)
}

fn header_of(header: &str) -> Option<Query> {
    let (head, row) = match header.split_once("->") {
        Some((h, r)) => (h.trim(), Some(r.trim().to_owned())),
        None => (header.trim(), None),
    };
    let pipe = row.as_deref() == Some("pipe");
    let row = if pipe { None } else { row };
    let (name, list) = match head.split_once('(') {
        Some((n, rest)) => (n.trim(), rest.strip_suffix(')')?),
        None => (head, ""),
    };
    let mut params = Vec::new();
    for p in list.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (p, optional) = p.strip_suffix('?').map_or((p, false), |p| (p, true));
        // `db` and `row` are the generated function's own arguments.
        let name = ident(p).filter(|n| n != "db" && n != "row" && n != "SQL" && !params.iter().any(|x: &Param| &x.name == n))?;
        params.push(Param { name, optional });
    }
    if row.as_deref().is_some_and(|r| ident(r).is_none() || !r.starts_with(|c: char| c.is_ascii_uppercase())) {
        return None;
    }
    Some(Query { name: ident(name)?, params, row, pipe, sql: String::new(), line: 0 })
}

/// A Rust identifier for `name`, raw if it is a keyword; None if it cannot be one.
pub(crate) fn ident(name: &str) -> Option<String> {
    const KEYWORDS: &str = " abstract as async await become box break const continue do dyn else enum extern false final fn for gen if impl in let loop macro match mod move mut override priv pub ref return static struct trait true try type typeof unsafe unsized use virtual where while yield ";
    let start = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    let rest = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !start || !rest || matches!(name, "_" | "self" | "Self" | "super" | "crate") {
        return None;
    }
    Some(if KEYWORDS.contains(&format!(" {name} ")) { format!("r#{name}") } else { name.to_owned() })
}

/// `createdAt` -> `created_at`.
fn snake(name: &str) -> String {
    let mut out = String::new();
    let mut after_small = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && after_small {
            out.push('_');
        }
        after_small = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(c.to_ascii_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_queries_and_reads_headers() {
        let text = "-- about\n-- name: get(id, note?) -> Item\n\n-- why\nSELECT $1,\n $2;\n\n-- next\n-- name: wipe\nDELETE FROM t\n";
        let q = queries(text).unwrap();
        assert_eq!((q[0].name.as_str(), q[0].line, q[0].sql.as_str()), ("get", 5, "SELECT $1,\n $2"));
        assert_eq!(q[0].row.as_deref(), Some("Item"));
        assert!(q[0].params[1].optional && !q[0].params[0].optional);
        assert_eq!((q[1].name.as_str(), q[1].params.len(), q[1].sql.as_str()), ("wipe", 0, "DELETE FROM t"));
    }

    #[test]
    fn parses_a_pipe_header_without_naming_a_row_type() {
        let q = header_of("add(title, body?) -> pipe").unwrap();
        assert!(q.pipe && q.row.is_none() && q.params[1].optional);
        assert!(!header_of("add(title, body?) -> Row").unwrap().pipe);
    }

    #[test]
    fn rejects_bad_files() {
        for bad in ["SELECT 1", "-- name: a b\nSELECT 1", "-- name: a(db)\nSELECT 1", "-- name: a -> item\nSELECT 1", "-- name: a\n", "-- name: a\nSELECT 1;\n-- name: a\nSELECT 2"] {
            assert!(queries(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn makes_identifiers() {
        assert_eq!(ident("type").as_deref(), Some("r#type"));
        assert_eq!(ident("?column?"), None);
        assert_eq!(snake("createdAtUTC"), "created_at_utc");
    }

    #[test]
    fn casts_parameters_only_where_they_are_code() {
        let casts = [Some("mood".to_owned()), None, Some("float8".to_owned())];
        let sql = "SELECT $1, $2, $3, $13, '$1', E'\\'$1', \"$1\", a$1, $tag$ $1 $tag$, $$ $3 $$ -- $1\n/* $3 /* $1 */ */ WHERE x = $1";
        let got = cast_params(sql, &casts).0;
        assert_eq!(got, "SELECT $1::text::mood, $2, $3::text::float8, $13, '$1', E'\\'$1', \"$1\", a$1, $tag$ $1 $tag$, $$ $3 $$ -- $1\n/* $3 /* $1 */ */ WHERE x = $1::text::mood");
        // A carriage return ends a comment, a continued E'…' keeps its escapes, and nothing need end.
        assert_eq!(cast_params("-- a\r$1", &casts).0, "-- a\r$1::text::mood");
        assert_eq!(cast_params("E'a' -- b\n '\\'$1' $1", &casts).0, "E'a' -- b\n '\\'$1' $1::text::mood");
        for open in ["'$1", "E'\\", "\"$1", "/* $1", "$a$ $1", "-- $1", "$"] {
            assert_eq!(cast_params(open, &casts).0, open);
        }
    }

    #[test]
    fn traces_positions_back_to_the_file() {
        let casts = [Some("mood".to_owned())];
        let written = "SELECT 'é', $1,\n       $1 = nope";
        let (sql, added) = cast_params(written, &casts);
        let position = |needle: &str| u32::try_from(sql[..sql.find(needle).unwrap()].chars().count()).unwrap() + 1;
        assert_eq!(place(&sql, 0, position("nope"), &added, 5), Some((6, 13)));
        assert_eq!(place(&sql, 0, position("SELECT"), &added, 5), Some((5, 1)));
        // Inside a cast means at its parameter; past the prefix of PREPARE.
        assert_eq!(place(&sql, 8, position("mood") + 8, &added, 1), Some((1, 15)));
        assert_eq!(place(&sql, 8, 3, &added, 1), None);
    }

    #[test]
    fn follows_outer_joins_in_a_plan() {
        let plan = |join: &str, out: &str| {
            let text = format!(r#"{{"Join Type":"{join}","Plans":[{{"Parent Relationship":"Outer","Relation Name":"b","Alias":"b"}},{{"Parent Relationship":"Inner","Plans":[{{"Relation Name":"a","Alias":"a"}}]}}]}}"#);
            let mut p = Plan { output: vec![out.into()], ..Plan::default() };
            p.walk(&json::parse(&text).unwrap(), false);
            p.nullable(0)
        };
        assert!(!plan("Inner", "b.id") && !plan("Right", "a.id") && plan("Right", "b.id"));
        assert!(plan("Left", "a.id") && !plan("Left", "b.id") && plan("Full", "a.id") && plan("Full", "b.id"));
    }

    #[test]
    fn the_scratch_databases_of_a_run_have_names_of_their_own() {
        let database = pg::scratch_base(&"long".repeat(15));
        let [first, second] = scratch_names(&database, 4_194_303);
        assert_ne!(first, second);
        for name in [first, second] {
            // PostgreSQL cuts a longer name, and `drop_leftovers` knows them by this shape.
            assert!(name.len() <= 63 && name.strip_prefix(&format!("{database}_sql_")).is_some_and(|n| n.parse::<u32>().is_ok()), "{name}");
        }
    }
}
