//! The pages in docs/ quote docs/examples/, which the other test targets compile and run.
use std::{collections::BTreeSet, fs, path::Path, process::Command};

#[test]
fn pages_quote_the_compiled_examples() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let mut quoted = BTreeSet::new();
    for page in fs::read_dir(&docs).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "md")) {
        let text = fs::read_to_string(&page).unwrap();
        for part in text.split("<!-- file: ").skip(1) {
            let (name, rest) = part.split_once(" -->\n```").expect("a fenced block after the marker");
            let block = rest.split_once('\n').unwrap().1;
            let block = &block[..block.find("\n```").expect("the block ends") + 1];
            let file = fs::read_to_string(docs.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(block == file, "{} no longer matches docs/{name}: copy the file into the page", page.display());
            quoted.insert(name.to_owned());
        }
    }
    for file in ["mote.rs", "pg.rs", "jobs.rs", "tls.rs", "cli.rs", "mcp.rs", "mcp_catalog.rs", "auth.rs", "oauth.rs", "relay.rs", "webhook.rs", "tasks.rs", "uploads.rs", "files.rs", "upload.tsx", "app/migrations/0001_init.sql", "app/src/sql/notes.sql"] {
        assert!(quoted.contains(&format!("examples/{file}")), "no page shows {file}");
    }
}

/// docs/examples/app/src/db.rs is what `mote sql` makes of the SQL the page shows. Slow tier: it
/// drops a database, and that waits for a checkpoint of the whole server, which on a busy machine
/// takes longer than a case may.
#[test]
#[ignore = "slow tier: T_SLOW=1"]
fn the_sql_example_is_current() {
    let run = Command::new(env!("CARGO_BIN_EXE_mote"))
        .args(["sql", "--check"])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/app"))
        .env("APP_DATABASE_URL", mote_pg::test::database_url())
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
}
