use std::process::Command;

#[test]
fn save_queue() {
    let source = Command::new(env!("CARGO_BIN_EXE_mote"))
        .args(["ui", "save"])
        .output()
        .unwrap();
    assert!(source.status.success());
    assert_eq!(source.stdout, include_bytes!("../page/save.mjs"));
    assert!(
        Command::new("node")
            .arg("tests/save.mjs")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn page_filter_output_and_cleanup() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("mote-page-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("mote.toml"), "").unwrap();
    let tests = root.join("ui/test");
    fs::create_dir_all(&tests).unwrap();
    // No browser, network or sleep. Record which cleanup hooks ran after a failing assertion.
    let fake = root.join("ui/node_modules/playwright-core");
    fs::create_dir_all(&fake).unwrap();
    fs::write(
        fake.join("index.js"),
        r#"
        const close = what => () => require('fs').appendFileSync('closed', what)
        exports.chromium = {launch: async () => ({close:close('b'), newContext:async () => ({
          close:close('c'), newPage:async () => ({})
        })})}
    "#,
    )
    .unwrap();
    fs::write(
        tests.join("good.mjs"),
        r#"
        import assert from 'node:assert/strict'
        assert(process.argv[1].endsWith('good.mjs'))
        assert(!process.env.APP_DATABASE_URL && !process.env.DATABASE_URL)
        assert(+process.env.PORT > 0 && process.env.APP_LISTEN.endsWith(':'+process.env.PORT))
        console.log('hidden output')
    "#,
    )
    .unwrap();
    fs::write(
        tests.join("bad.mjs"),
        "export default () => { throw Error('visible failure') }",
    )
    .unwrap();
    fs::write(tests.join("_helper.mjs"), "throw Error('helper ran')").unwrap();
    let run = |filter: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_mote"))
            .args(["ui", "test", filter])
            .current_dir(&root)
            .env_remove("MOTE_TEST_URL")
            .env_remove("CARGO_TARGET_DIR")
            .env("APP_DATABASE_URL", "unused")
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (ok, log) = run("good");
    assert!(
        ok && log.contains("good.mjs")
            && !log.contains("bad.mjs")
            && !log.contains("hidden output"),
        "{log}"
    );
    assert!(!run("missing").0);
    let (ok, log) = run("");
    assert!(
        !ok && log.contains("visible failure")
            && !log.contains("helper ran")
            && !log.contains("hidden output"),
        "{log}"
    );
    assert_eq!(fs::read_to_string(root.join("ui/closed")).unwrap(), "cb");
    fs::remove_dir_all(root).unwrap();
}
