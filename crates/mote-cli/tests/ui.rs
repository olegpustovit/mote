//! Prebuilt UI generation without a frontend dependency.
use std::{fs, process::Command};

#[test]
fn a_prebuilt_ui_embeds_compressed_index_and_compiles_its_handler() {
    if Command::new("node").arg("--version").output().is_err() { return }
    let tmp = std::env::temp_dir().join(format!("mote-embed-{}", std::process::id()));
    struct Clean(std::path::PathBuf);
    impl Drop for Clean { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    let _clean = Clean(tmp.clone());
    let (app, ui) = (tmp.join("server"), tmp.join("frontend/dist"));
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(ui.join("assets")).unwrap();
    fs::write(app.join("mote.toml"), "name = \"server\"\n").unwrap();
    fs::write(ui.join("index.html"), b"<html>example</html>").unwrap();
    fs::write(ui.join("assets/main.js"), b"export default 1;").unwrap();
    let mote = env!("CARGO_BIN_EXE_mote");
    let run = || Command::new(mote).args(["ui", "--dist", "../frontend/dist"]).current_dir(&app).output().unwrap();
    let out = run();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    for file in ["index.html", "index.html.br", "index.html.gz", "assets/main.js.br", "assets/main.js.gz"] {
        assert!(app.join("web").join(file).is_file());
    }
    assert!(!app.join("web/assets/main.js").exists());
    fs::write(ui.join("assets/main.js.gz"), "collision").unwrap();
    assert!(!run().status.success());
    assert!(app.join("web/index.html").is_file());

    // Compile the actual generated code against the already-built library.
    let exe = std::env::current_exe().unwrap();
    let deps = exe.parent().unwrap();
    let dirs = fs::read_dir(deps).unwrap().filter_map(Result::ok).map(|p| p.path()).collect::<Vec<_>>();
    let nested = deps.ancestors().find(|p| p.ends_with("build")).map(|p| p.join("mote"));
    let mote = dirs.into_iter().chain(nested.into_iter().flat_map(|p| fs::read_dir(p).into_iter().flatten().filter_map(Result::ok)).flat_map(|p| {
        fs::read_dir(p.path().join("out")).into_iter().flatten().filter_map(Result::ok).map(|p| p.path())
    })).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("libmote-") && p.extension().is_some_and(|e| e == "rlib"))
        // An older compiler's library may be left in the directory, and this one cannot read it.
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).unwrap()).unwrap();
    let probe = app.join("probe.rs");
    fs::write(&probe, include_str!("ui_probe.in")).unwrap();
    let bin = app.join("probe");
    let output = Command::new("rustc").args(["--edition=2024", "--extern"])
        .arg(format!("mote={}", mote.display())).arg("-L").arg(deps).arg(&probe).arg("-o").arg(&bin).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let output = Command::new(bin).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}
