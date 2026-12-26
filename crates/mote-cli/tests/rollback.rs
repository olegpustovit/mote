//! `mote sql --check` on a small app in a git repository: a mark that is right, and the wrong ones.
//! A run makes and drops databases, which waits for the server's checkpoints: these cases are in the
//! slow tier, `T_SLOW=1 mote t -p mote-cli`. The rules themselves are tested in the quick one.
use std::{fs, path::PathBuf, process::Command};

const INIT: &str = "CREATE TABLE folders (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text NOT NULL);
CREATE TABLE notes (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, folder bigint REFERENCES folders ON DELETE CASCADE, body text NOT NULL);
";
const QUERIES: &str = "-- name: add(body) -> Id
INSERT INTO notes (body) VALUES ($1) RETURNING id;

-- name: all() -> Note
SELECT * FROM notes ORDER BY id;
";
const PINNED: &str = "-- mote:rollback-safe\nALTER TABLE notes ADD COLUMN pinned boolean NOT NULL DEFAULT false;\n";

struct App(PathBuf);

impl App {
    /// A released app: one migration and its queries, committed.
    fn new(label: &str, queries: &str) -> Self {
        let app = Self(std::env::temp_dir().join(format!("mote-rollback-{label}-{}", std::process::id())));
        let _ = fs::remove_dir_all(&app.0);
        app.write("mote.toml", "name = \"app\"\n");
        app.write("migrations/0001_init.sql", INIT);
        app.write("src/sql/notes.sql", queries);
        app.git(&["init", "-q"]);
        app.commit();
        app
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let mut git = Command::new("git");
        // Nothing of the machine's: no signing, hooks or identity.
        git.current_dir(&self.0).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        git.args(["-c", "user.name=test", "-c", "user.email=test@localhost"]).args(args);
        let out = git.output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "."]);
    }

    /// Whether `mote sql` succeeded, and everything it said.
    fn sql(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_mote"))
            .arg("sql")
            .args(args)
            .current_dir(&self.0)
            .env("APP_DATABASE_URL", mote_pg::test::database_url())
            .output()
            .unwrap();
        let said = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8_lossy(&said).into_owned())
    }

    /// Generates `src/db.rs` and then checks, so that only the marks can fail the check.
    fn check(&self, args: &[&str]) -> (bool, String) {
        let (wrote, said) = self.sql(&[]);
        assert!(wrote, "{said}");
        let mut all = vec!["--check"];
        all.extend(args);
        self.sql(&all)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn a_right_mark_passes() {
    let app = App::new("right", QUERIES);
    app.write("migrations/0002_pinned.sql", PINNED);
    let (ok, said) = app.check(&[]);
    assert!(ok && !said.contains("will refuse") && !said.contains("not checked"), "{said}");
}

// Each case keeps to two runs of `mote sql`, to stay well inside its time on a busy machine. A run
// with `--check` alone also fails for a stale `src/db.rs`, so what it says is what is asserted.

const OWNER: &str = "-- mote:rollback-safe\nALTER TABLE notes ADD COLUMN owner text NOT NULL;\n";

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn a_migration_that_does_more_than_add_fails_with_its_mark() {
    let app = App::new("owner", QUERIES);
    app.write("migrations/0002_owner.sql", OWNER);
    let (ok, said) = app.sql(&["--check"]);
    assert!(!ok && said.contains("migrations/0002_owner.sql: the new column notes.owner is NOT NULL") && said.contains("remove the mark"), "{said}");
}

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn without_check_a_wrong_mark_is_only_a_warning() {
    let app = App::new("warned", QUERIES);
    app.write("migrations/0002_owner.sql", OWNER);
    // Work on the app goes on: `src/db.rs` is written.
    let (wrote, said) = app.sql(&[]);
    assert!(wrote && said.contains("NOT NULL without a default") && app.0.join("src/db.rs").is_file(), "{said}");
}

/// `n.*` grows with the table and moves the column after it: the catalog alone cannot say.
const JOINED: &str = "-- name: listed() -> Listed
SELECT n.*, f.name FROM notes n LEFT JOIN folders f ON f.id = n.folder;
";
const MOVED: &str = "fails: src/sql/notes.sql: listed: column pinned is where name was";

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn a_query_of_the_previous_release_that_would_fail_is_found() {
    let app = App::new("joined", JOINED);
    app.write("migrations/0002_pinned.sql", PINNED);
    // The query is mended in the same change: the release before still has the old one.
    app.write("src/sql/notes.sql", QUERIES);
    let (ok, said) = app.sql(&["--check"]);
    assert!(!ok && said.contains(&format!("a build of HEAD {MOVED}")), "{said}");
}

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn after_the_commit_the_previous_release_is_the_one_before_the_migration() {
    let app = App::new("committed", JOINED);
    app.write("migrations/0002_pinned.sql", PINNED);
    app.write("src/sql/notes.sql", QUERIES);
    app.commit();
    let (ok, said) = app.sql(&["--check"]);
    assert!(!ok && said.contains(&format!("^ {MOVED}")), "{said}");
}

const UNMARKED: &str = "ALTER TABLE notes ADD COLUMN owner text;\n";
const WILL: &str = "will refuse the database once migrations/0002_owner.sql has run";

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn an_unmarked_migration_passes_and_is_said() {
    let app = App::new("unmarked", QUERIES);
    app.write("migrations/0002_owner.sql", UNMARKED);
    let (ok, said) = app.check(&[]);
    assert!(ok && said.contains(WILL), "{said}");
}

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn once_committed_only_a_release_is_told_of_an_unmarked_migration() {
    let app = App::new("released", QUERIES);
    let released = app.git(&["rev-parse", "HEAD"]);
    app.write("migrations/0002_owner.sql", UNMARKED);
    app.commit();
    let (_, said) = app.sql(&["--check"]);
    assert!(!said.contains("will refuse"), "{said}");
    let (_, said) = app.sql(&["--check", "--previous", &released]);
    assert!(said.contains(WILL), "{said}");
}

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn a_shipped_migration_that_was_edited_is_found() {
    let app = App::new("edited", QUERIES);
    app.write("migrations/0001_init.sql", &format!("-- tidied\n{INIT}"));
    app.write("migrations/0002_pinned.sql", PINNED);
    let (ok, said) = app.sql(&["--check"]);
    assert!(!ok && said.contains("migrations/0001_init.sql was changed or removed since HEAD"), "{said}");
    let (ok, said) = app.sql(&["--check", "--previous", "no-such-commit"]);
    assert!(!ok && said.contains("git knows no commit no-such-commit"), "{said}");
}

#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn without_git_the_marks_are_still_checked_and_the_rest_is_said() {
    let app = App::new("plain", QUERIES);
    fs::remove_dir_all(app.0.join(".git")).unwrap();
    app.write("migrations/0002_pinned.sql", PINNED);
    let (ok, said) = app.check(&[]);
    assert!(ok && said.contains("the previous queries") && said.contains("not checked"), "{said}");
}
