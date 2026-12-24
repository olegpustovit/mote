//! `mote sql`: asks a real PostgreSQL what every query in `src/sql/*.sql` takes and returns, and
//! writes `src/db.rs`. The server it asks has the app's migrations applied to a throwaway database.
//!
//! ```sql
//! -- name: get(id) -> Item
//! SELECT id, title FROM items WHERE id = $1;
//! ```
//!
//! Parameters are named in order; `name?` may be NULL. `-> Item` names the row type, which queries
//! may share. A column is `Option` when it can be NULL; `AS "n!"` or `AS "n?"` overrules that.
use crate::{Result, json, pg, project};
use std::{collections::BTreeSet, fmt::Write as _, path::Path};

mod render;

pub fn run(args: &[String]) -> Result {
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => return Err("usage: mote sql [--check]".into()),
    };
    let project = project::Project::find()?;
    let path = project.root.join("src/db.rs");
    let url = pg::Url::parse(&project.database_url()?)?;
    let code = project::rustfmt(&project.root, generate(&project.root, &url)?)?;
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

pub struct Param {
    pub name: String,
    pub optional: bool,
}

pub struct Query {
    pub name: String,
    pub params: Vec<Param>,
    pub row: Option<String>,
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
    Bytes,
    Uuid,
    Json,
    Jsonb,
    Timestamp,
    Date,
}

#[derive(PartialEq)]
pub struct Field {
    /// The column name without `!` or `?`: the JSON key.
    pub key: String,
    pub ident: String,
    pub kind: Kind,
    pub nullable: bool,
}

pub struct Typed {
    pub query: Query,
    /// Each parameter's kind; types with no Rust mapping are passed as text for the server to parse.
    pub params: Vec<Kind>,
    pub fields: Vec<Field>,
}

fn generate(root: &Path, url: &pg::Url) -> Result<String> {
    let migrations = migrations(root)?;
    let modules = sql_files(root)?;
    let mut scratch = Scratch::create(url)?;
    for m in &migrations {
        let sql = project::read(&root.join("migrations").join(&m.file))?;
        let done = scratch.conn().run(&format!("BEGIN;\n{sql}\n;COMMIT"));
        done.map_err(|e| format!("migrations/{}: {}", m.file, e.message))?;
    }
    let mut typed = Vec::new();
    for (module, queries) in modules {
        let file = format!("src/sql/{module}.sql");
        let mut out = Vec::new();
        for query in queries {
            out.push(describe(scratch.conn(), &file, query)?);
        }
        typed.push((module, out));
    }
    render::file(&migrations, &typed)
}

fn describe(conn: &mut pg::Conn, file: &str, query: Query) -> Result<Typed> {
    let found = pg::describe(conn, &query.sql).map_err(|e| {
        let before = e.position.map_or(0, |p| query.sql.chars().take(p.saturating_sub(1)).filter(|&c| c == '\n').count());
        format!("{file}:{}: {}: {}", query.line + before, query.name, e.message)
    })?;
    let at = format!("{file}:{}: {}", query.line, query.name);
    if found.params.len() != query.params.len() {
        return Err(format!(
            "{at}: the statement has {} parameters but the header names {}: write them as `-- name: {}(a, b)`",
            found.params.len(),
            query.params.len(),
            query.name
        ));
    }
    let mut params = Vec::new();
    for oid in found.params {
        let kind = kind_of(conn, oid)?.0;
        params.push(match kind {
            Some(k @ (Kind::Bool | Kind::I16 | Kind::I32 | Kind::I64 | Kind::F32 | Kind::F64)) => k,
            _ => Kind::Text,
        });
    }
    if query.row.is_some() && found.columns.is_empty() {
        return Err(format!("{at}: names a row type but returns no columns"));
    }

    // The plan is only needed to tell which side of an outer join a column is on.
    let mut plan = None;
    let mut fields = Vec::new();
    for (i, column) in found.columns.iter().enumerate() {
        let (key, forced) = match column.name.as_bytes().last() {
            Some(b'!') => (&column.name[..column.name.len() - 1], Some(false)),
            Some(b'?') if column.name != "?column?" => (&column.name[..column.name.len() - 1], Some(true)),
            _ => (column.name.as_str(), None),
        };
        let ident = ident(&snake(key)).ok_or_else(|| format!("{at}: column {} needs a name: add `AS some_name`", i + 1))?;
        if fields.iter().any(|f: &Field| f.key == key || f.ident == ident) {
            return Err(format!("{at}: two columns are called {key}"));
        }
        let (kind, type_name) = kind_of(conn, column.oid)?;
        let kind = kind.ok_or_else(|| {
            format!("{at}: column {key} has type {type_name}, which has no Rust mapping: cast it, as in `{key}::text`")
        })?;
        let nullable = match forced {
            Some(n) => n,
            None if column.table == 0 || !not_null(conn, column.table, column.number)? => true,
            None => plan.get_or_insert_with(|| Plan::of(conn, &query.sql)).nullable(i),
        };
        fields.push(Field { key: key.to_owned(), ident, kind, nullable });
    }
    Ok(Typed { query, params, fields })
}

/// The Rust mapping of a type, if there is one, and its name for messages.
fn kind_of(conn: &mut pg::Conn, mut oid: u32) -> Result<(Option<Kind>, String)> {
    loop {
        let kind = match oid {
            16 => Kind::Bool,
            17 => Kind::Bytes,
            21 => Kind::I16,
            23 => Kind::I32,
            20 => Kind::I64,
            700 => Kind::F32,
            701 => Kind::F64,
            19 | 25 | 705 | 1042 | 1043 => Kind::Text,
            114 => Kind::Json,
            3802 => Kind::Jsonb,
            1082 => Kind::Date,
            1184 => Kind::Timestamp,
            2950 => Kind::Uuid,
            _ => {
                let sql = format!("SELECT typtype, typbasetype, typname FROM pg_type WHERE oid = {oid}");
                let mut row = conn.run(&sql)?.pop().ok_or("unknown column type")?.into_iter().map(Option::unwrap_or_default);
                let (class, base, name) = (row.next(), row.next(), row.next().unwrap_or_default());
                match class.as_deref() {
                    Some("d") => {
                        oid = base.and_then(|b| b.parse().ok()).ok_or("unknown domain type")?;
                        continue;
                    }
                    Some("e") => Kind::Text,
                    _ if name == "citext" => Kind::Text,
                    _ => return Ok((None, name)),
                }
            }
        };
        return Ok((Some(kind), String::new()));
    }
}

fn not_null(conn: &mut pg::Conn, table: u32, number: i16) -> Result<bool> {
    let sql = format!("SELECT attnotnull FROM pg_attribute WHERE attrelid = {table} AND attnum = {number}");
    Ok(conn.run(&sql)?.first().and_then(|r| r.first()).and_then(Option::as_deref) == Some("t"))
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
    fn of(conn: &mut pg::Conn, sql: &str) -> Self {
        let rows = conn.run(&format!("EXPLAIN (GENERIC_PLAN, VERBOSE, FORMAT JSON) {sql}"));
        let text = rows.ok().and_then(|mut r| r.pop()).and_then(|mut r| r.pop()).flatten();
        let Some(tree) = text.and_then(|t| json::parse(&t)) else { return Self { unreadable: true, ..Self::default() } };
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

/// A database that exists for the length of one run.
struct Scratch {
    admin: pg::Conn,
    name: String,
    conn: Option<pg::Conn>,
}

impl Scratch {
    fn create(url: &pg::Url) -> Result<Self> {
        let mut admin = pg::Conn::connect(&url.with_database("postgres"))?;
        let name = format!("{}_sql_{}", url.database, std::process::id());
        admin.run(&format!("CREATE DATABASE \"{name}\""))?;
        let mut scratch = Self { admin, name, conn: None };
        scratch.conn = Some(pg::Conn::connect(&url.with_database(&scratch.name))?);
        Ok(scratch)
    }
    fn conn(&mut self) -> &mut pg::Conn {
        self.conn.as_mut().expect("connected in create")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.conn = None;
        if let Err(e) = self.admin.run(&format!("DROP DATABASE \"{}\" WITH (FORCE)", self.name)) {
            eprintln!("mote sql: could not drop {}: {}", self.name, e.message);
        }
    }
}

/// `migrations/NNNN_name.sql`, in version order.
fn migrations(root: &Path) -> Result<Vec<Migration>> {
    let mut out = Vec::new();
    for file in sql_names(&root.join("migrations"))? {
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
    Some(Query { name: ident(name)?, params, row, sql: String::new(), line: 0 })
}

/// A Rust identifier for `name`, raw if it is a keyword; None if it cannot be one.
fn ident(name: &str) -> Option<String> {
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
}
