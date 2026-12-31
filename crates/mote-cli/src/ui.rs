//! `mote ui`: builds `ui/` with bun, compresses each asset with brotli and gzip into `web/`, and
//! or embeds a prebuilt directory, and writes the table of files to `src/ui.rs`. Both are committed, so building the app never needs bun.
use crate::{Result, project};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

// The same runtime compresses and hashes the actual selected representation in one pass.
const PACK: &str = r#"
const fs=require('fs'), z=require('zlib'), crypto=require('crypto');
for(const [from,to,packed,raw] of JSON.parse(process.env.MOTE_FILES)) {
    const data=fs.readFileSync(from);
    function emit(suffix, bytes) {
        fs.writeFileSync(to+suffix, bytes);
        return crypto.createHash('sha256').update(bytes).digest('hex').slice(0,32);
    }
    const plain=raw ? emit('',data) : '';
    if(packed) {
        const br=emit('.br',z.brotliCompressSync(data,{params:{[z.constants.BROTLI_PARAM_QUALITY]:11,[z.constants.BROTLI_PARAM_SIZE_HINT]:data.length}}));
        const gz=emit('.gz',z.gzipSync(data,{level:9}));
        console.log([plain,br,gz].join(':'));
    } else console.log(plain+'::');
} "#;

pub fn run(args: &[String]) -> Result {
    let project = project::Project::find()?;
    match args {
        [] => build(&project.root),
        [flag, dist] if flag == "--dist" => embed(&project.root, &project.root.join(dist), "node"),
        _ => Err("usage: mote ui [--dist <directory>]".into()),
    }
}

pub fn build(root: &Path) -> Result {
    let source = root.join("ui");
    if !source.join("package.json").is_file() {
        return Err("there is no ui/package.json".into());
    }
    if !project::found("bun") {
        return Err("bun is not installed (https://bun.sh); only the default mote ui needs it".into());
    }
    project::exec(Command::new("bun").arg("install").current_dir(&source))?;
    project::exec(Command::new("bun").args(["run", "build"]).current_dir(&source))?;
    embed(root, &source.join("dist"), "bun")
}

fn embed(root: &Path, dist: &Path, js: &str) -> Result {
    let built = files(dist)?;
    if !built.iter().any(|f| f == "index.html") {
        return Err(format!("{} has no index.html", dist.display()));
    }
    // web/ holds only what this command writes, and hashed names would otherwise pile up. The new set is
    // made beside it, so a failure leaves the old one, which src/ui.rs still names.
    let web = root.join("web");
    let next = root.join("target/mote-web");
    remove(&next)?;

    let names: Vec<_> = built.iter().filter(|n| !n.ends_with(".map") && !n.starts_with(".vite/")).collect();
    let mut jobs = Vec::new();
    for &name in &names {
        let packed = is_text(name);
        // Small entry files can be read by clients with no Accept-Encoding. Do not duplicate
        // the hashed bundles in every binary just to serve those clients.
        let raw = !packed || !name.starts_with("assets/");
        let (from, to) = (dist.join(name), next.join(name));
        let dir = to.parent().unwrap_or(&next);
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if packed && [".br", ".gz"].into_iter().any(|suffix| {
            let dest = format!("{name}{suffix}");
            names.binary_search(&&dest).is_ok()
        }) {
            return Err(format!("compressed output for {name} would overwrite another UI file"));
        }
        jobs.push(format!("[{},{},{packed},{raw}]", quote(&from), quote(&to)));
    }
    let out = Command::new(js).args(["-e", PACK]).env("MOTE_FILES", format!("[{}]", jobs.join(",")))
        .output().map_err(|e| format!("could not run {js} to embed the UI: {e}"))?;
    if !out.status.success() { return Err(String::from_utf8_lossy(&out.stderr).into_owned()); }
    let tags = String::from_utf8(out.stdout).map_err(|e| e.to_string())?;
    if tags.lines().count() != names.len() { return Err("embedding returned the wrong number of validators".into()); }
    remove(&web)?;
    fs::rename(&next, &web).map_err(|e| format!("{}: {e}", web.display()))?;
    write_table(root, &names, &tags)?;

    let total: u64 = files(&web)?.iter().map(|f| fs::metadata(web.join(f)).map_or(0, |m| m.len())).sum();
    println!("ui: {} files, {} KB embedded", names.len(), total.div_ceil(1024));
    Ok(())
}

fn remove(dir: &Path) -> Result {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", dir.display())),
        _ => Ok(()),
    }
}

/// Files under `dir`, as relative paths with `/`, sorted.
fn files(dir: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut pending: Vec<PathBuf> = vec![PathBuf::new()];
    while let Some(at) = pending.pop() {
        let full = dir.join(&at);
        for entry in fs::read_dir(&full).map_err(|e| format!("{}: {e}", full.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = at.join(entry.file_name());
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                found.push(path.to_str().ok_or("a file name is not UTF-8")?.to_owned());
            }
        }
    }
    found.sort();
    Ok(found)
}

fn quote(path: &Path) -> String {
    let mut out = String::from("\"");
    for c in path.to_string_lossy().chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |e| e.1)
}

fn is_text(name: &str) -> bool {
    matches!(extension(name), "js" | "mjs" | "css" | "html" | "svg" | "json" | "txt" | "xml" | "wasm" | "ico" | "webmanifest")
}

fn content_type(name: &str) -> &'static str {
    match extension(name) {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "svg" => "image/svg+xml",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "wasm" => "application/wasm",
        "ico" => "image/x-icon",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn write_table(root: &Path, names: &[&String], tags: &str) -> Result {
    let mut rows = String::new();
    for (&name, tags) in names.iter().zip(tags.lines()) {
        let cache = if name.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
        let vary = if is_text(name) { "vary: accept-encoding\r\n" } else { "" };
        let mut variants = String::new();
        for (tag, (encoding, suffix)) in tags.split(':').zip([("", ""), ("br", ".br"), ("gzip", ".gz")]) {
            if !tag.is_empty() {
                let coding = if encoding.is_empty() { String::new() } else { format!("content-encoding: {encoding}\r\n") };
                let etag = format!("\"{tag}{suffix}\"");
                let headers = format!("{coding}{vary}cache-control: {cache}\r\netag: {etag}\r\nx-content-type-options: nosniff\r\n");
                let file = format!("../web/{name}{suffix}");
                let _ = write!(variants, "({encoding:?}, {etag:?}, {headers:?}, include_bytes!({file:?})),");
            }
        }
        let _ = writeln!(rows, "    ({:?}, {:?}, &[{variants}]),", format!("/{name}"), content_type(name));
    }
    let code = format!("{HEAD}static FILES: &[Asset] = &[\n{rows}];\n{TAIL}");
    let code = project::rustfmt(root, code)?;
    project::write(&root.join("src/ui.rs"), code)
}

const HEAD: &str = r#"// Generated by mote ui. Do not edit.
use mote::http::{Body, Reply, Req};

// Coding (empty = identity), validator, headers, bytes.
type Sent = (&'static str, &'static str, &'static str, &'static [u8]);
type Asset = (&'static str, &'static str, &'static [Sent]);
"#;

const TAIL: &str = include_str!("ui_serve.in");
