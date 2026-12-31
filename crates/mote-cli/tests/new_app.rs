//! The whole path a user takes, in a temporary directory. Slow tier: `T_SLOW=1 mote t -p mote-cli`.
//! It needs PostgreSQL (`APP_DATABASE_URL`) and builds a whole app, so it is not part of the quick run.
use std::{path::Path, process::Command};

#[test]
#[ignore = "builds a whole app against a real PostgreSQL"]
fn a_new_app_passes_its_own_check() {
    let database = std::env::var("APP_DATABASE_URL").expect("set APP_DATABASE_URL");
    let mote = env!("CARGO_BIN_EXE_mote");
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tmp = std::env::temp_dir().join(format!("mote-new-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    // The app itself, so also the dist/ binary whose memory is measured, goes on a RAM disk where there
    // is one that may run programs: there every page of a binary counts as dirty. Cargo's output does not.
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap();
    let ram = mounts.lines().any(|l| l.contains(" /dev/shm tmpfs ") && !l.contains("noexec"));
    let home = if ram { Path::new("/dev/shm").join(tmp.file_name().unwrap()) } else { tmp.clone() };
    std::fs::create_dir_all(&home).unwrap();
    let app = home.join("sample-app");
    let run = |program: &str, args: &[&str], dir: &Path| {
        let mut command = Command::new(program);
        command.args(args).current_dir(dir).env("APP_DATABASE_URL", &database).env("CARGO_TARGET_DIR", tmp.join("target"));
        // The outer runner's settings are not the inner app's.
        command.env_remove("T_SLOW").env_remove("CARGO");
        assert!(command.status().unwrap().success(), "{program} {args:?}");
    };

    // With bun, the UI is built too, and the starter's first page has a limit of its own.
    let bun = Command::new("bun").arg("--version").output().is_ok();
    let mut new = Command::new(mote);
    new.args(["new", "sample-app", "--path", checkout.to_str().unwrap()]).current_dir(&home);
    if !bun {
        new.arg("--no-ui");
    }
    let made = new.output().unwrap();
    let said = String::from_utf8_lossy(&made.stdout);
    assert!(made.status.success(), "{said}{}", String::from_utf8_lossy(&made.stderr));
    if bun {
        let first_page = said.lines().find_map(|l| l.strip_prefix("first page: ")?.split_once(" KB with gzip")?.0.parse::<f64>().ok());
        assert!(first_page.is_some_and(|kb| kb <= 120.0), "the first page must stay within 120 KB:\n{said}");
    }
    // Format, clippy, SQL, tests and every budget of the new mote.toml.
    run(mote, &["check"], &app);

    std::fs::remove_dir_all(&home).unwrap();
    if ram {
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}

#[test]
fn plain_and_empty_starters_only_write_the_selected_files() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = std::env::temp_dir().join(format!("mote-new-plain-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    let make = |name, resource| {
        let output = Command::new(env!("CARGO_BIN_EXE_mote"))
            .args(["new", name, "--no-ui", "--resource", resource])
            .current_dir(&tmp)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        tmp.join(name)
    };
    let plain = make("plain", "reports");
    let page = fs::read_to_string(plain.join("web/index.html")).unwrap();
    assert!(page.contains("/api/reports") && page.contains("'reports':") && page.contains("EventSource"));
    assert!(!plain.join("src/items.rs").exists());
    assert!(plain.join("src/reports.rs").is_file() && plain.join("src/sql/reports.sql").is_file());
    assert!(!plain.join("ui").exists());
    for script in ["build.sh", "start.sh"] {
        assert_eq!(fs::metadata(plain.join(script)).unwrap().permissions().mode() & 0o777, 0o755);
    }
    let missing = Command::new(plain.join("start.sh")).output().unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(missing.stderr, b"run ./build.sh first\n");
    let empty = make("empty", "none");
    assert!(fs::read_to_string(empty.join("web/index.html")).unwrap().contains("The app is ready."));
    assert!(!empty.join("src/items.rs").exists() && !empty.join("migrations").exists());
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
#[ignore = "uses PostgreSQL and builds the React frontend if Bun is installed"]
fn named_resources_match_the_sql_generator() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!("mote-new-names-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    let mote = env!("CARGO_BIN_EXE_mote");
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bun = Command::new("bun").arg("--version").output().is_ok_and(|o| o.status.success());
    for (slug, id, react) in [("orders", "orders", false), ("job-runs", "job_runs", bun)] {
        let mut new = Command::new(mote);
        new.args(["new", slug, "--path", checkout.to_str().unwrap(), "--resource", slug]).current_dir(&tmp);
        if !react { new.arg("--no-ui"); }
        let made = new.output().unwrap();
        assert!(made.status.success(), "{slug}: {}", String::from_utf8_lossy(&made.stderr));
        let app = tmp.join(slug);
        assert!(app.join(format!("src/{id}.rs")).is_file());
        assert!(app.join(format!("src/sql/{id}.sql")).is_file());
        let handler = fs::read_to_string(app.join(format!("src/{id}.rs"))).unwrap();
        assert!(handler.contains(&format!("db::{id} as sql")) && handler.contains(&format!("/api/{slug}")));
        let schema = fs::read_to_string(app.join("migrations/0001_init.sql")).unwrap();
        assert!(schema.contains(&format!("CREATE TABLE {id}")) && schema.contains(&format!("{id}_title_key")));
        if react {
            assert!(app.join(format!("ui/src/routes/{slug}.$id.tsx")).is_file());
            assert!(app.join(format!("ui/src/features/{slug}/queries.ts")).is_file());
            assert!(!app.join("ui/src/features/items").exists());
        }
        let file = app.join("src/db.rs");
        let original = fs::read(&file).unwrap();
        assert!(String::from_utf8_lossy(&original).contains(&format!("pub mod {id}")));
        // Force a write so this compares the actual bytes.
        fs::remove_file(&file).unwrap();
        let generated = Command::new(mote).arg("sql").current_dir(&app).output().unwrap();
        assert!(generated.status.success(), "{slug}: {}", String::from_utf8_lossy(&generated.stderr));
        assert!(fs::read(&file).unwrap() == original, "{slug}: generated db.rs differs");
    }
    fs::remove_dir_all(&tmp).unwrap();
}
