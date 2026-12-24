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

    run(mote, &["new", "sample-app", "--no-ui", "--path", checkout.to_str().unwrap()], &tmp);
    run(mote, &["sql", "--check"], &app);
    run("cargo", &["fmt", "--check"], &app);
    run("cargo", &["clippy", "-q", "--all-targets", "--", "-D", "warnings"], &app);
    run(mote, &["t"], &app);

    std::fs::remove_dir_all(&tmp).unwrap();
}
