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
    for file in ["mote.rs", "pg.rs", "sqlite.rs", "jobs.rs", "tls.rs", "cli.rs", "mcp.rs", "mcp_catalog.rs", "auth.rs", "oauth.rs", "relay.rs", "webhook.rs", "tasks.rs", "uploads.rs", "files.rs", "upload.tsx", "live_updates.rs", "runtime.rs", "streams.rs", "json_strings.rs", "transaction.rs", "check_address.rs", "app/migrations/0001_init.sql", "app/src/sql/notes.sql"] {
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

fn docs(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mote")).arg("docs").args(args).output().unwrap()
}

fn docs_text(args: &[&str]) -> String {
    let run = docs(args);
    assert!(run.status.success(), "{args:?}: {}", String::from_utf8_lossy(&run.stderr));
    String::from_utf8(run.stdout).unwrap()
}

#[test]
fn short_pages_section_sizes_and_full_text() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let index = docs_text(&[]);
    let mut common = 0;
    for name in ["mote", "mote-pg", "mote-sqlite", "cli", "patterns", "mote-tls", "mote-s3", "mote-mcp", "mote-auth", "mote-files", "page"] {
        let source = fs::read_to_string(root.join(format!("{name}.md"))).unwrap();
        let mut parts = source.split("\n<!-- section: ");
        let short = parts.next().unwrap();
        let mut all = short.to_owned();
        let brief = docs_text(&[name]);
        assert!(brief.starts_with(short), "{name}");
        assert!(brief.len() <= 8_000, "{name}: {} bytes", brief.len());
        if ["mote", "mote-pg", "cli"].contains(&name) { common += brief.len(); }
        assert!(index.contains(&format!("mote docs {name:<11}{:>5} bytes", short.len())), "{name}");

        let mut names = BTreeSet::new();
        for part in parts {
            let (label, body) = part.split_once(" -->\n").unwrap();
            let (key, about) = label.split_once(" | ").unwrap();
            assert!(key != "all" && !key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));
            assert!(names.insert(key) && !about.trim().is_empty());
            assert!(brief.contains(&format!("mote docs {name} {key}` ({} bytes) — {about}", body.len())), "{name} {key}");
            assert_eq!(docs_text(&[name, key]), body);
            all.push('\n');
            all.push_str(body);
        }
        assert!(!names.is_empty(), "{name}");
        assert_eq!(docs_text(&[name, "all"]), all);
    }
    assert!(common <= 20_000, "common pages total {common} bytes");
}

#[test]
fn bad_sections_list_the_choices_and_api_still_works() {
    let unknown = docs(&["mote.md", "typo"]);
    assert!(!unknown.status.success() && unknown.stdout.is_empty());
    let err = String::from_utf8(unknown.stderr).unwrap();
    assert!(err.contains("no section typo in mote"));
    for key in ["signatures", "server", "cores", "rules", "json", "runtime", "streams", "example", "all"] {
        assert!(err.contains(key), "{err}");
    }
    assert_eq!(docs_text(&["mote.md", "json"]), docs_text(&["mote", "json"]));
    assert!(!docs(&["typo"]).status.success());
    assert!(!docs(&["mote", "json", "extra"]).status.success());
    assert!(docs_text(&["api", "mote_pg"]).contains("pub struct Pg"));
}

#[test]
fn a_closed_docs_pipe_is_quiet() {
    for args in [&[][..], &["cli"], &["cli", "sql"], &["cli", "all"], &["api"], &["api", "mote"], &["--help"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let run = Command::new(env!("CARGO_BIN_EXE_mote")).arg("docs").args(args).stdout(writer).output().unwrap();
        assert!(run.status.success() && run.stderr.is_empty(), "{args:?}: {}", String::from_utf8_lossy(&run.stderr));
    }
}
