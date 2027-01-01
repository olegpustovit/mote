//! Whether builds without the newest migrations can run on the schema they leave, which is what a
//! `-- mote:rollback-safe` mark claims and `migrate` then trusts. Two checks, both against PostgreSQL:
//!
//! - Each marked file must only add: the catalog is read before and after it.
//! - The queries of the previous release, taken from git, must take and return what they did.
use super::{Migration, Query, Typed, describe, opaque, queries};
use crate::{Result, pg};
use mote_pg::{Pg, replaces, rollback_safe, sha256};
use std::{collections::{BTreeMap, BTreeSet}, path::Path, process::Command};

/// The line of something that was meant as the mark and that `migrate` does not read as one.
pub fn misplaced(sql: &str) -> Option<usize> {
    if rollback_safe(sql) {
        return None;
    }
    sql.lines().position(|line| {
        let line = line.to_ascii_lowercase();
        let said = line.trim_start_matches('\u{feff}').trim_start();
        let comment = said.strip_prefix("--").map(|c| c.trim_start_matches(['-', ' ', '\t']));
        // The other directive, which `migrate` reads for itself.
        let comment = comment.filter(|c| !c.starts_with("mote:replaces"));
        line.contains("mote:rollback") || comment.is_some_and(|c| ["mote:", "rollback-safe", "rollback_safe"].iter().any(|m| c.starts_with(m)))
    })
    .map(|at| at + 1)
}

/// The SQL without its comments. Each run of blanks and comments between the rest becomes one line
/// break if there was one among the blanks, else one space; quoted text stays as it is.
fn bare(sql: &str) -> String {
    let b = sql.as_bytes();
    let (mut out, mut gap, mut i) = (String::new(), None, 0);
    while i < b.len() {
        let (end, comment) = opaque(sql, i).unwrap_or_else(|| (i + sql[i..].chars().next().map_or(1, char::len_utf8), false));
        match b[i] {
            b'\n' | b'\r' => gap = Some('\n'),
            c if comment || matches!(c, b' ' | b'\t' | 0x0c) => gap = gap.or(Some(' ')),
            _ => {
                if let (Some(gap), false) = (gap.take(), out.is_empty()) {
                    out.push(gap);
                }
                out.push_str(&sql[i..end]);
            }
        }
        i = end;
    }
    out
}

/// Whether the text of a migration that has run may go from `old` to `new`: only comments differ, the
/// rollback mark is as it was, and `migrate` accepts `new` wherever it accepted `old`.
fn reworded(old: &str, new: &str) -> Result {
    if bare(old) != bare(new) {
        return Err("its SQL differs, so a new database would not match one that ran it: put the change in a new migration".into());
    }
    if rollback_safe(old) != rollback_safe(new) {
        return Err("it adds or removes `-- mote:rollback-safe`, which a database that ran it does not learn".into());
    }
    let listed = replaces(new).map_err(pg::say)?;
    // Databases keep the checksum of the text they ran, which may be older than `old`.
    let mut ran = replaces(old).map_err(pg::say)?;
    ran.push(sha256(old.as_bytes()));
    if let Some(missing) = ran.iter().find(|hash| !listed.contains(hash)) {
        let hex: String = missing.iter().map(|b| format!("{b:02x}")).collect();
        return Err(format!("only comments differ, but a database that ran it may refuse the new text: put `-- mote:replaces {hex}` in the comments the file starts with"));
    }
    Ok(())
}

/// One thing in the schema.
#[derive(Clone, Default, Debug)]
pub struct Item {
    kind: String,
    /// The table, view or domain it is part of; empty for what stands alone.
    table: String,
    name: String,
    definition: String,
    /// The columns of an index or constraint; empty for an expression.
    columns: Vec<String>,
    /// A column: `required`, `null` or `filled` for what an INSERT that leaves it out gets. An index:
    /// `unique` if it is. A constraint: its kind and what a delete of the row it refers to does.
    note: String,
    /// The table a foreign key refers to.
    target: String,
}

static CATALOG: &str = "
WITH app AS (
    SELECT oid, nspname FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema'
), rel AS (
    SELECT c.oid, n.nspname || '.' || c.relname AS name, c.relkind, c.relrowsecurity, c.relforcerowsecurity
    FROM pg_class c JOIN app n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND c.relname <> '_lean_migrations'
), type AS (
    SELECT t.*, n.nspname || '.' || t.typname AS written FROM pg_type t JOIN app n ON n.oid = t.typnamespace
)
SELECT 'table' AS kind, name AS part_of, '' AS name,
       relkind::text || relrowsecurity::text || relforcerowsecurity::text AS definition, '{}'::text[] AS columns, '' AS note, '' AS target
FROM rel
UNION ALL SELECT 'view', name, 'query', pg_get_viewdef(oid), '{}', '', '' FROM rel WHERE relkind IN ('v', 'm')
UNION ALL SELECT 'column', r.name, a.attname::text,
       format_type(a.atttypid, a.atttypmod) || CASE WHEN a.attnotnull THEN ' not null' ELSE '' END
       || coalesce(' default ' || pg_get_expr(d.adbin, d.adrelid), '') || ' ' || a.attidentity::text || a.attgenerated::text
       || coalesce(' collate ' || co.collname, ''), '{}',
       CASE WHEN a.attidentity <> '' OR a.attgenerated <> '' OR d.adbin IS NOT NULL OR t.typdefault IS NOT NULL THEN 'filled'
            WHEN a.attnotnull OR t.typnotnull THEN 'required' ELSE 'null' END, ''
FROM rel r JOIN pg_attribute a ON a.attrelid = r.oid AND a.attnum > 0 AND NOT a.attisdropped
JOIN pg_type t ON t.oid = a.atttypid
LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
LEFT JOIN pg_collation co ON co.oid = a.attcollation AND a.attcollation <> t.typcollation
UNION ALL SELECT 'index', r.name, i.relname::text, pg_get_indexdef(x.indexrelid),
       ARRAY(SELECT coalesce(a.attname::text, '') FROM unnest(x.indkey::int2[]) WITH ORDINALITY k(n, at)
             LEFT JOIN pg_attribute a ON a.attrelid = r.oid AND a.attnum = k.n WHERE k.at <= x.indnkeyatts ORDER BY k.at),
       CASE WHEN NOT x.indisunique THEN '' WHEN to_jsonb(x) ->> 'indnullsnotdistinct' = 'true' THEN 'unique nulls' ELSE 'unique' END, ''
FROM rel r JOIN pg_index x ON x.indrelid = r.oid JOIN pg_class i ON i.oid = x.indexrelid
UNION ALL SELECT 'constraint', r.name, k.conname::text, pg_get_constraintdef(k.oid),
       ARRAY(SELECT a.attname::text FROM pg_attribute a WHERE a.attrelid = r.oid AND a.attnum = ANY(k.conkey)),
       k.contype::text || k.confdeltype::text, coalesce(f.name, '')
FROM rel r JOIN pg_constraint k ON k.conrelid = r.oid LEFT JOIN rel f ON f.oid = k.confrelid WHERE k.contype <> 'n'
UNION ALL SELECT 'trigger', r.name, t.tgname::text, pg_get_triggerdef(t.oid) || t.tgenabled::text, '{}', '', ''
FROM rel r JOIN pg_trigger t ON t.tgrelid = r.oid AND NOT t.tgisinternal
UNION ALL SELECT 'policy', r.name, p.polname::text,
       p.polcmd::text || p.polpermissive::text || p.polroles::text || coalesce(pg_get_expr(p.polqual, p.polrelid), '')
       || ' check ' || coalesce(pg_get_expr(p.polwithcheck, p.polrelid), ''), '{}', '', ''
FROM rel r JOIN pg_policy p ON p.polrelid = r.oid
UNION ALL SELECT 'function', '', p.oid::regprocedure::text, pg_get_functiondef(p.oid), '{}', '', ''
FROM pg_proc p JOIN app n ON n.oid = p.pronamespace
WHERE p.prokind <> 'a' AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')
UNION ALL SELECT 'enum value', '', t.written || ' ' || e.enumlabel, '', '{}', '', '' FROM pg_enum e JOIN type t ON t.oid = e.enumtypid
UNION ALL SELECT 'domain', written, '', format_type(typbasetype, typtypmod) || typnotnull::text || coalesce(typdefault, ''), '{}', '', ''
FROM type WHERE typtype = 'd'
UNION ALL SELECT 'domain constraint', t.written, k.conname::text, pg_get_constraintdef(k.oid), '{}', '', ''
FROM pg_constraint k JOIN type t ON t.oid = k.contypid WHERE k.contype <> 'n'
";

pub async fn catalog(db: &mut Pg) -> Result<Vec<Item>> {
    db.batch("BEGIN").await.map_err(pg::say)?;
    let items = read_catalog(db).await;
    db.batch("ROLLBACK").await.map_err(pg::say)?;
    items
}

/// [`catalog`] inside a transaction the caller ends.
async fn read_catalog(db: &mut Pg) -> Result<Vec<Item>> {
    // With no schema on the path, definitions name theirs, whatever a migration left the path at.
    db.batch("SET LOCAL search_path = pg_catalog").await.map_err(pg::say)?;
    let mut items = Vec::new();
    let mut read = Ok(());
    let done = db.query(CATALOG, &[], |mut row| {
        let item = (|| -> std::io::Result<Item> {
            let mut text = || row.text().map(|t| t.unwrap_or_default().to_owned());
            let (kind, table, name, definition) = (text()?, text()?, text()?, text()?);
            let mut columns = Vec::new();
            if let Some(array) = row.text_array()? {
                for column in array {
                    columns.push(column?.unwrap_or_default().to_owned());
                }
            }
            let mut text = || row.text().map(|t| t.unwrap_or_default().to_owned());
            Ok(Item { kind, table, name, definition, columns, note: text()?, target: text()? })
        })();
        match item {
            Ok(item) => items.push(item),
            Err(e) => read = Err(e.to_string()),
        }
    })
    .await;
    done.map_err(pg::say)?;
    read.map(|()| items)
}

/// What `after` does to `before` that a build made for `before` can notice: anything that was there
/// is gone or different, or something new acts on the rows it writes and deletes.
pub fn broken(before: &[Item], after: &[Item]) -> Vec<String> {
    fn key(i: &Item) -> (&str, &str, &str) {
        (&i.kind, &i.table, &i.name)
    }
    let old: BTreeMap<_, _> = before.iter().map(|i| (key(i), i)).collect();
    let new: BTreeMap<_, _> = after.iter().map(|i| (key(i), i)).collect();
    let tables: BTreeSet<&str> = before.iter().filter(|i| i.kind == "table" || i.kind == "domain").map(|i| i.table.as_str()).collect();
    let public = |name: &str| name.strip_prefix("public.").unwrap_or(name).to_owned();
    let called = |i: &Item| match (public(&i.table), public(&i.name)) {
        (table, name) if table.is_empty() => format!("{} {name}", i.kind),
        (table, name) if name.is_empty() => format!("{} {table}", i.kind),
        (table, name) => format!("{} {table}.{name}", i.kind),
    };

    let mut found = Vec::new();
    for (key, was) in &old {
        // An index that does not forbid anything may come, go and change.
        let spare = |i: &Item| i.kind == "index" && i.note.is_empty();
        match new.get(key) {
            Some(is) if is.definition == was.definition || spare(was) && spare(is) => {}
            Some(_) => found.push(format!("changes the {}", called(was))),
            None if spare(was) => {}
            None => found.push(format!("drops or renames the {}", called(was))),
        }
    }
    let added = |i: &&&Item| !old.contains_key(&key(i));
    let columns: BTreeMap<(&str, &str), &str> =
        new.values().filter(added).filter(|i| i.kind == "column").map(|i| ((i.table.as_str(), i.name.as_str()), i.note.as_str())).collect();
    for item in new.values().filter(added) {
        let kind = item.note.chars().next().unwrap_or(' ');
        // NO ACTION and RESTRICT.
        if item.kind == "constraint" && matches!(item.note.as_str(), "fa" | "fr") && tables.contains(item.target.as_str()) {
            found.push(format!(
                "{} stops the old build deleting a row of {} once another refers to it: add ON DELETE CASCADE or SET NULL",
                called(item),
                public(&item.target)
            ));
        }
        if !tables.contains(item.table.as_str()) {
            continue;
        }
        // Whether it is about new columns alone, which the old build leaves to their defaults.
        let own = !item.columns.is_empty() && item.columns.iter().all(|c| columns.contains_key(&(item.table.as_str(), c.as_str())));
        let null = own && item.columns.iter().all(|c| columns.get(&(item.table.as_str(), c.as_str())) == Some(&"null"));
        match item.kind.as_str() {
            "column" if item.note == "required" => {
                found.push(format!("the new {} is NOT NULL without a default, and the old build's INSERTs leave it out", called(item)));
            }
            "index" if item.note == "unique" && null => {}
            "index" if !item.note.is_empty() => found.push(format!("rows the old build writes can violate the new unique {}", called(item))),
            // Primary keys and unique constraints are their indexes.
            "constraint" if matches!(kind, 'p' | 'u') || matches!(kind, 'c' | 'f') && own => {}
            "constraint" => found.push(format!("rows the old build writes can violate the new {}", called(item))),
            "trigger" | "policy" | "domain constraint" => found.push(format!("the new {} acts on what the old build does", called(item))),
            _ => {}
        }
    }
    found
}

/// What the previous release was built from.
pub struct Release {
    pub rev: String,
    migrations: Vec<Migration>,
    sources: Vec<(i64, String)>,
    modules: Vec<(String, Vec<Query>)>,
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").args(args).current_dir(root).output().map_err(|e| format!("cannot start git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    String::from_utf8(out.stdout).map_err(|_| "a file in git is not UTF-8".into())
}

/// The commit a release without the newest migration would be built from: `HEAD` while the file
/// is not committed, else the first parent of the commit that brought it onto this branch.
pub fn before(root: &Path, newest: &str) -> Option<String> {
    let path = format!("migrations/{newest}");
    git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok()?;
    if git(root, &["cat-file", "-e", &format!("HEAD:./{path}")]).is_err() {
        return Some("HEAD".into());
    }
    let added = git(root, &["log", "-1", "--first-parent", "--diff-filter=A", "--format=%h", "--", &path]).ok()?;
    let parent = format!("{}^", added.trim());
    git(root, &["rev-parse", "--verify", "--quiet", &format!("{parent}^{{commit}}")]).ok()?;
    Some(parent)
}

/// The migrations and queries of the app as of `rev`.
pub fn release(root: &Path, rev: &str) -> Result<Release> {
    git(root, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
        .map_err(|_| format!("git knows no commit {rev} (in a shallow clone, fetch more)"))?;
    let listed = git(root, &["ls-tree", "--name-only", rev, "--", "migrations/", "src/sql/"])?;
    let show = |path: &str| git(root, &["show", &format!("{rev}:./{path}")]);
    let names = |dir: &str| listed.lines().filter_map(|l| l.strip_prefix(dir)).filter(|n| n.ends_with(".sql")).map(str::to_owned).collect();
    let migrations = super::versions(names("migrations/"))?;
    let mut sources = Vec::new();
    for m in &migrations {
        sources.push((m.version, show(&format!("migrations/{}", m.file))?));
    }
    let mut modules = Vec::new();
    for file in Vec::<String>::into_iter(names("src/sql/")) {
        let parsed = queries(&show(&format!("src/sql/{file}"))?).map_err(|e| format!("{rev}:src/sql/{file}:{e}"))?;
        modules.push((file.trim_end_matches(".sql").to_owned(), parsed));
    }
    Ok(Release { rev: rev.to_owned(), migrations, sources, modules })
}

impl Release {
    /// The number of its migrations.
    pub fn len(&self) -> usize {
        self.sources.len()
    }

    /// How many of `sources`, the history now, a build of this release accepts, if more than it has.
    /// An error if it has a file that the history no longer holds, or holds [`reworded`] in a way that
    /// is not safe.
    pub fn accepts(&self, sources: &[(i64, String)]) -> Result<Option<usize>> {
        for (i, (m, old)) in self.migrations.iter().zip(&self.sources).enumerate() {
            let changed = |why: &str| format!("migrations/{} was changed or removed since {}: {why}", m.file, self.rev);
            let new = sources.get(i).filter(|new| new.0 == old.0).ok_or_else(|| changed("a build of it refuses this database"))?;
            if new.1 != old.1 {
                reworded(&old.1, &new.1).map_err(|why| changed(&why))?;
            }
        }
        let has = self.sources.len();
        let marked = sources[has..].iter().take_while(|s| rollback_safe(&s.1)).count();
        Ok((marked > 0).then_some(has + marked))
    }

    /// Describes this release's queries on its own schema, then on the first `upto` of `sources`, in
    /// the empty database behind `db`.
    pub async fn check(self, db: &mut Pg, sources: &[(i64, String)], upto: usize) -> Result<Vec<String>> {
        let rev = self.rev;
        let history: Vec<(i64, &str)> = sources.iter().map(|(v, sql)| (*v, sql.as_str())).collect();
        let has = self.sources.len();
        mote_pg::migrate(db, &history[..has]).await.map_err(|e| format!("the migrations of {rev}: {}", pg::say(e)))?;
        db.batch("SET plan_cache_mode = force_generic_plan").await.map_err(pg::say)?;
        let mut old: Vec<(String, Query, Typed)> = Vec::new();
        for (module, queries) in self.modules {
            let file = format!("src/sql/{module}.sql");
            for query in queries {
                let again = query.clone();
                let typed = describe(db, &file, query).await.map_err(|e| format!("at {rev}: {e}"))?;
                old.push((file.clone(), again, typed));
            }
        }
        mote_pg::migrate(db, &history[..upto]).await.map_err(pg::say)?;
        let mut found = Vec::new();
        for (file, query, was) in old {
            let name = query.name.clone();
            let is = match describe(db, &file, query).await {
                Ok(is) => is,
                Err(e) => {
                    found.push(format!("a build of {rev} fails: {e}"));
                    continue;
                }
            };
            if let Some(why) = differs(&was, &is) {
                found.push(format!("a build of {rev} fails: {file}: {name}: {why}"));
            }
        }
        Ok(found)
    }
}

/// How code generated for `was` goes wrong with a statement that is now `is`.
fn differs(was: &Typed, is: &Typed) -> Option<String> {
    if was.params != is.params || was.query.sql != is.query.sql {
        return Some("a parameter changed its type".into());
    }
    // Columns are read by position, and any after those it knows are passed over.
    for (i, column) in was.fields.iter().enumerate() {
        let Some(now) = is.fields.get(i) else { return Some(format!("column {} is gone", column.key)) };
        if now.key != column.key || now.kind != column.kind {
            return Some(format!("column {} is where {} was, or has another type", now.key, column.key));
        }
        if now.nullable && !column.nullable {
            return Some(format!("column {} can be NULL now", column.key));
        }
    }
    None
}

#[cfg(test)]
mod tests;
