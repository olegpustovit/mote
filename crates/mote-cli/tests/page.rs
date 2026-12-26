use std::process::Command;

#[test]
fn save_queue() {
    let source = Command::new(env!("CARGO_BIN_EXE_mote")).args(["ui", "save"]).output().unwrap();
    assert!(source.status.success());
    assert_eq!(source.stdout, include_bytes!("../page/save.mjs"));
    assert!(Command::new("node").arg("tests/save.mjs").status().unwrap().success());
}
