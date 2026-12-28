//! The whole path a user takes, in a temporary directory. Slow tier: `T_SLOW=1 mote t -p mote-cli`.
//! It needs PostgreSQL (`APP_DATABASE_URL`) and builds a whole app, so it is not part of the quick run.
use std::{path::Path, process::Command};

#[test]
#[ignore = "builds a whole app against a real PostgreSQL"]
fn a_new_app_is_current_formatted_and_passes_its_tests() {
    let database = std::env::var("APP_DATABASE_URL").expect("set APP_DATABASE_URL");
    let mote = env!("CARGO_BIN_EXE_mote");
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tmp = std::env::temp_dir().join(format!("mote-new-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let app = tmp.join("sample-app");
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
    new.args(["new", "sample-app", "--path", checkout.to_str().unwrap()]).current_dir(&tmp);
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
    run(mote, &["sql", "--check"], &app);
    run("cargo", &["fmt", "--check"], &app);
    run("cargo", &["clippy", "-q", "--all-targets", "--", "-W", "clippy::large_futures", "-D", "warnings"], &app);
    run(mote, &["t"], &app);

    std::fs::remove_dir_all(&tmp).unwrap();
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
    assert!(page.contains("/api/reports") && page.contains("EventSource"));
    assert!(!plain.join("ui").exists());
    for script in ["build.sh", "start.sh"] {
        assert_eq!(fs::metadata(plain.join(script)).unwrap().permissions().mode() & 0o777, 0o755);
    }
    let empty = make("empty", "none");
    assert!(fs::read_to_string(empty.join("web/index.html")).unwrap().contains("The app is ready."));
    assert!(!empty.join("src/items.rs").exists() && !empty.join("migrations").exists());
    fs::remove_dir_all(&tmp).unwrap();
}
