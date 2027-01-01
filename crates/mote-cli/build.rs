//! The engine's sources go into the command, so that `mote docs api` reads what it was built with.
use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

/// The crates an app may depend on.
const CRATES: [&str; 8] = ["mote", "mote-pg", "mote-sqlite", "mote-tls", "mote-s3", "mote-mcp", "mote-auth", "mote-files"];

fn main() {
    let manifest = env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it");
    let out = env::var_os("OUT_DIR").expect("cargo sets it");
    let mut list = String::from("const SOURCES: &[(&str, &str, &str)] = &[\n");
    for name in CRATES {
        let source = Path::new(&manifest).join("..").join(name).join("src");
        println!("cargo::rerun-if-changed={}", source.display());
        let mut files = Vec::new();
        collect(&source, &mut files);
        files.sort();
        for file in files {
            let path = file.strip_prefix(&source).ok().and_then(Path::to_str).expect("a UTF-8 path under src/");
            let _ = writeln!(list, "({name:?}, {path:?}, include_str!({file:?})),");
        }
    }
    list.push_str("];\n");
    fs::write(Path::new(&out).join("sources.rs"), list).expect("write sources.rs");
}

/// Every source file but those that are tests by their names, which only test builds compile.
fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("a crate has src/").flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|e| e == "rs") && !path.file_stem().is_some_and(|n| n == "tests" || n == "hostile" || n == "fuzz") {
            files.push(path);
        }
    }
}
