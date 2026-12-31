use super::*;
use mote_pg::Param;

const BASE: &str = "
CREATE TYPE mood AS ENUM ('calm', 'busy');
CREATE DOMAIN small AS int CHECK (VALUE < 100);
CREATE TABLE folders (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text NOT NULL);
CREATE TABLE notes (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    folder bigint REFERENCES folders ON DELETE CASCADE,
    title text NOT NULL CONSTRAINT notes_title_key UNIQUE,
    body text, n small, state mood NOT NULL DEFAULT 'calm', slug text
);
CREATE INDEX notes_body ON notes (body);
CREATE VIEW titles AS SELECT id, title FROM notes;
CREATE FUNCTION twice(int) RETURNS int LANGUAGE sql AS 'SELECT $1 * 2';
";

/// What only adds, in the ways migrations do.
const ADDS: &[&str] = &[
    "ALTER TABLE notes ADD COLUMN pinned boolean NOT NULL DEFAULT false",
    "ALTER TABLE notes ADD COLUMN at timestamptz NOT NULL DEFAULT now(), ADD COLUMN rank int",
    "ALTER TABLE notes ADD COLUMN seq bigint GENERATED ALWAYS AS IDENTITY",
    "ALTER TABLE notes ADD COLUMN note text CHECK (length(note) < 10)",
    "ALTER TABLE notes ADD COLUMN parent bigint REFERENCES folders ON DELETE SET NULL",
    "ALTER TABLE notes ADD COLUMN code text UNIQUE",
    "CREATE TABLE tags (id bigint PRIMARY KEY, note bigint NOT NULL REFERENCES notes ON DELETE CASCADE, name text NOT NULL UNIQUE)",
    "CREATE TABLE a (id int PRIMARY KEY); CREATE TABLE b (a int NOT NULL REFERENCES a)",
    "CREATE INDEX ON notes (state); DROP INDEX notes_body",
    "ALTER TYPE mood ADD VALUE 'away'",
    "CREATE VIEW everything AS SELECT * FROM notes; CREATE FUNCTION thrice(int) RETURNS int LANGUAGE sql AS 'SELECT $1 * 3'",
    "UPDATE notes SET slug = title; SET search_path = pg_temp",
];

/// What a build made before can notice, and what is said of it.
const BREAKS: &[(&str, &str)] = &[
    ("ALTER TABLE notes ADD COLUMN owner text NOT NULL", "the new column notes.owner is NOT NULL without a default"),
    ("ALTER TABLE notes ALTER COLUMN body SET NOT NULL", "changes the column notes.body"),
    ("ALTER TABLE notes ALTER COLUMN title DROP NOT NULL", "changes the column notes.title"),
    ("ALTER TABLE notes ALTER COLUMN state DROP DEFAULT", "changes the column notes.state"),
    ("ALTER TABLE notes ALTER COLUMN slug TYPE varchar(10)", "changes the column notes.slug"),
    ("ALTER TABLE notes DROP COLUMN slug", "drops or renames the column notes.slug"),
    ("ALTER TABLE notes RENAME COLUMN slug TO path", "drops or renames the column notes.slug"),
    ("ALTER TABLE notes RENAME TO pages", "drops or renames the table notes"),
    ("CREATE UNIQUE INDEX ON notes (slug)", "violate the new unique index notes.notes_slug_idx"),
    ("ALTER TABLE notes ADD COLUMN code text NOT NULL DEFAULT '' UNIQUE", "violate the new unique index notes.notes_code_key"),
    ("ALTER TABLE notes ADD COLUMN code text UNIQUE NULLS NOT DISTINCT", "violate the new unique index"),
    ("ALTER TABLE notes ADD CONSTRAINT short CHECK (length(title) < 100)", "violate the new constraint notes.short"),
    ("ALTER TABLE notes ADD COLUMN size int DEFAULT 0, ADD CONSTRAINT sized CHECK (size < length(title))", "violate the new constraint notes.sized"),
    ("ALTER TABLE notes ADD CONSTRAINT bodies FOREIGN KEY (n) REFERENCES folders ON DELETE CASCADE", "violate the new constraint notes.bodies"),
    ("ALTER TABLE notes ADD COLUMN other bigint REFERENCES folders", "stops the old build deleting a row of folders"),
    ("CREATE TABLE tags (note bigint REFERENCES notes)", "stops the old build deleting a row of notes"),
    ("CREATE TABLE tags (note bigint REFERENCES notes ON DELETE RESTRICT)", "stops the old build deleting a row of notes"),
    ("ALTER TABLE notes DROP CONSTRAINT notes_title_key", "drops or renames the constraint notes.notes_title_key"),
    ("ALTER TABLE notes DROP CONSTRAINT notes_folder_fkey", "drops or renames the constraint notes.notes_folder_fkey"),
    ("CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
      CREATE TRIGGER touched BEFORE UPDATE ON notes FOR EACH ROW EXECUTE FUNCTION touch()", "the new trigger notes.touched"),
    ("ALTER TABLE notes ENABLE ROW LEVEL SECURITY", "changes the table notes"),
    ("CREATE OR REPLACE VIEW titles AS SELECT id, title FROM notes WHERE body IS NOT NULL", "changes the view titles.query"),
    ("CREATE OR REPLACE FUNCTION twice(int) RETURNS int LANGUAGE sql AS 'SELECT $1 * 3'", "changes the function twice(integer)"),
    ("ALTER TYPE mood RENAME VALUE 'busy' TO 'full'", "drops or renames the enum value mood busy"),
    ("ALTER DOMAIN small ADD CONSTRAINT positive CHECK (VALUE > 0)", "the new domain constraint small.positive"),
];

/// What is found when each of `migrations` runs on `BASE`, in a database of its own: the catalog is
/// read for the whole database. The database and `BASE` are made once and kept, and each case is
/// rolled back. What a test writes for good, the server's next checkpoint has to flush, and that
/// can outlast a later test's two seconds.
fn found_by(label: &'static str, migrations: Vec<&'static str>, judge: fn(usize, &[String]) -> bool) {
    mote_pg::test::run(async move |_| {
        let base = mote_pg::test::database_url();
        let name = format!("{}_compat_{label}", pg::database_of(&base).unwrap());
        match Pg::connect(&base).await?.batch(&format!("CREATE DATABASE {name}")).await {
            // Already there, from an earlier run or one going on now.
            Err(e) if !matches!(e.sqlstate(), Some("42P04" | "23505")) => return Err(e),
            _ => {}
        }
        let mut db = Pg::connect(&pg::with_database(&base, &name)).await?;
        // Held until this case's connection closes, against another run of the tests.
        db.batch("SELECT pg_advisory_lock(1)").await?;
        let stamp = format!("{:x}", crate::build::hash(BASE));
        let mut made = false;
        db.query("SELECT coalesce(obj_description('public'::regnamespace, 'pg_namespace') = $1, false)", &[Param::Text(&stamp)], |mut row| {
            made = row.bool().unwrap() == Some(true)
        })
        .await?;
        if !made {
            db.batch(&format!("DROP SCHEMA public CASCADE; CREATE SCHEMA public; {BASE}; COMMENT ON SCHEMA public IS '{stamp}'")).await?;
        }
        let before = catalog(&mut db).await.expect("read the catalog");
        let mut wrong = Vec::new();
        for (i, migration) in migrations.into_iter().enumerate() {
            db.batch("BEGIN").await?;
            db.batch(migration).await.unwrap_or_else(|e| panic!("{migration}: {e}"));
            let found = broken(&before, &read_catalog(&mut db).await.expect("read the catalog"));
            db.batch("ROLLBACK").await?;
            if !judge(i, &found) {
                wrong.push(format!("{migration}: {found:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    });
}

// In parts, each well inside the time a case has on a busy machine.

#[test]
fn what_only_adds_is_let_through() {
    found_by("adds1", ADDS[..6].to_vec(), |_, found| found.is_empty());
}

#[test]
fn what_only_adds_beside_the_tables_is_let_through() {
    found_by("adds2", ADDS[6..].to_vec(), |_, found| found.is_empty());
}

/// The cases of `BREAKS` from `FROM` on, eight at most.
fn told<const FROM: usize>(label: &'static str) {
    let part = BREAKS.iter().skip(FROM).take(8).map(|b| b.0).collect();
    found_by(label, part, |i, found| found.iter().any(|f| f.contains(BREAKS[FROM + i].1)));
}

#[test]
fn a_changed_column_or_table_is_told() {
    told::<0>("breaks1");
}

#[test]
fn a_new_rule_for_old_rows_is_told() {
    told::<8>("breaks2");
}

#[test]
fn a_new_rule_for_old_deletes_and_dropped_constraints_are_told() {
    told::<16>("breaks3");
}

#[test]
fn changed_code_and_types_are_told() {
    told::<24>("breaks4");
    assert!(BREAKS.len() <= 32, "cases that no test runs");
}

#[test]
fn finds_a_mark_that_is_not_read() {
    for fine in ["-- mote:rollback-safe\nSELECT 1", "\n-- about\n  -- mote:rollback-safe  \nSELECT 1", "-- a note about rollback\nSELECT 1", "SELECT 'mote:'"] {
        assert_eq!(misplaced(fine), None, "{fine}");
    }
    for (bad, line) in [
        ("--mote:rollback-safe\n", 1),
        ("-- mote: rollback-safe\n", 1),
        ("-- mote:rollback_safe\n", 1),
        ("-- Mote:Rollback-Safe\n", 1),
        ("-- rollback-safe\n", 1),
        ("-- mote:rollback-safe: only a column\n", 1),
        ("\u{feff}-- mote:rollback-safe\n", 1),
        ("/* mote:rollback-safe */\n", 1),
        ("SELECT 1;\n-- mote:rollback-safe\n", 2),
    ] {
        assert_eq!(misplaced(bad), Some(line), "{bad}");
        assert!(!mote_pg::rollback_safe(bad), "{bad}");
    }
}

struct History(std::path::PathBuf);
impl History {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("mote-compat-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("migrations")).unwrap();
        let repo = Self(root);
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.name", "Test"]);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.migration("0001_initial.sql", "SELECT 1;");
        repo
    }

    fn git(&self, args: &[&str]) -> String { super::git(&self.0, args).unwrap().trim().into() }
    fn migration(&self, name: &str, sql: &str) {
        std::fs::write(self.0.join("migrations").join(name), sql).unwrap();
        self.git(&["add", "-A"]);
        self.git(&["-c", "commit.gpgsign=false", "commit", "-qm", name]);
    }

    fn previous(&self, newest: &str) -> String {
        self.git(&["rev-parse", &before(&self.0, newest).unwrap()])
    }
}
impl Drop for History {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

#[test]
fn previous_release_stays_on_first_parent_after_migration_renumbering() {
    let repo = History::new("merge");
    repo.git(&["switch", "-qc", "feature"]);
    repo.migration("0002_feature.sql", "SELECT 2;");
    // The branch prepares a compatible migration number before it is merged. Change its
    // contents too so the rename is not simply elided by Git's rename detection.
    std::fs::remove_file(repo.0.join("migrations/0002_feature.sql")).unwrap();
    repo.migration("0003_feature.sql", "CREATE TABLE feature (id integer);");
    repo.git(&["switch", "-q", "main"]);
    repo.migration("0002_main.sql", "CREATE TABLE main (id integer);");
    let deployed = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["-c", "commit.gpgsign=false", "merge", "--no-ff", "-qm", "Merge feature", "feature"]);
    assert_eq!(repo.previous("0003_feature.sql"), deployed);
}

#[test]
fn previous_release_in_linear_history_is_the_parent_of_the_addition() {
    let repo = History::new("linear");
    let deployed = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(before(&repo.0, "0002_next.sql").as_deref(), Some("HEAD"));
    repo.migration("0002_next.sql", "SELECT 2;");
    repo.migration("0002_next.sql", "SELECT 3;");
    assert_eq!(repo.previous("0002_next.sql"), deployed);
}
