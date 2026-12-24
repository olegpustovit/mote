//! `mote ui`: builds `ui/` with bun, compresses each asset with brotli and gzip into `web/`, and
//! writes the table of them to `src/ui.rs`. Both are committed, so building the app never needs bun.
use crate::{Result, project};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Run by bun, which is there anyway and has brotli and gzip built in.
const COMPRESS: &str = "const fs=require('fs'),z=require('zlib');\
for(const [from,br,gz] of JSON.parse(process.env.MOTE_FILES)){const d=fs.readFileSync(from);\
fs.writeFileSync(br,z.brotliCompressSync(d,{params:{[z.constants.BROTLI_PARAM_QUALITY]:11,[z.constants.BROTLI_PARAM_SIZE_HINT]:d.length}}));\
fs.writeFileSync(gz,z.gzipSync(d,{level:9}))}";

pub fn run() -> Result {
    let project = project::Project::find()?;
    build(&project.root)
}

pub fn build(root: &Path) -> Result {
    let source = root.join("ui");
    if !source.join("package.json").is_file() {
        return Err("there is no ui/package.json".into());
    }
    if !project::found("bun") {
        return Err("bun is not installed (https://bun.sh); only `mote ui` needs it".into());
    }
    project::exec(Command::new("bun").arg("install").current_dir(&source))?;
    project::exec(Command::new("bun").args(["run", "build"]).current_dir(&source))?;

    let dist = source.join("dist");
    let built = files(&dist)?;
    if !built.iter().any(|f| f == "index.html") {
        return Err("the build left no ui/dist/index.html".into());
    }
    // web/ holds only what this command writes, and hashed names would otherwise pile up. The new set is
    // made beside it, so a failure leaves the old one, which src/ui.rs still names.
    let web = root.join("web");
    let next = root.join("target/mote-web");
    remove(&next)?;

    let mut table = Vec::new();
    let mut compress = Vec::new();
    for name in built.iter().filter(|n| !n.ends_with(".map")) {
        // The page stays as it is: it is tiny, and every client can read it.
        let packed = name != "index.html" && is_text(name);
        let (from, to) = (dist.join(name), next.join(name));
        if packed {
            let dir = to.parent().unwrap_or(&next);
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            compress.push(format!("[{},{},{}]", quote(&from), quote(&suffixed(&to, ".br")), quote(&suffixed(&to, ".gz"))));
        } else {
            project::write(&to, fs::read(&from).map_err(|e| format!("{}: {e}", from.display()))?)?;
        }
        if name != "index.html" {
            table.push(Asset { name: name.clone(), packed });
        }
    }
    let list = format!("[{}]", compress.join(","));
    project::exec(Command::new("bun").args(["-e", COMPRESS]).env("MOTE_FILES", list))?;
    remove(&web)?;
    fs::rename(&next, &web).map_err(|e| format!("{}: {e}", web.display()))?;
    write_table(root, &table)?;

    let size = size(root)?;
    println!(
        "ui: {} files; first page {} KB with brotli, {} KB with gzip; {} KB embedded in all",
        table.len() + 1,
        size.first_brotli.div_ceil(1024),
        size.first_gzip.div_ceil(1024),
        size.total.div_ceil(1024)
    );
    Ok(())
}

/// What the built UI costs, in bytes.
pub struct Size {
    /// The page and the files it names, as a browser that takes brotli gets them.
    pub first_brotli: u64,
    /// The same for a client that does not.
    pub first_gzip: u64,
    /// Everything in web/, which is what the binary carries.
    pub total: u64,
}

pub fn size(root: &Path) -> Result<Size> {
    let web = root.join("web");
    let page = project::read(&web.join("index.html"))?;
    let length = |name: &str| fs::metadata(web.join(name)).ok().map(|m| m.len());
    let mut first = [page.len() as u64; 2];
    let mut seen = Vec::new();
    // What the page loads: every `src="/…"` and `href="/…"` that is a file of the build.
    for named in page.split(['"', '\'']).filter_map(|s| s.strip_prefix('/')) {
        if seen.contains(&named) {
            continue;
        }
        seen.push(named);
        for (sum, suffix) in first.iter_mut().zip([".br", ".gz"]) {
            *sum += length(&format!("{named}{suffix}")).or_else(|| length(named)).unwrap_or(0);
        }
    }
    let total = files(&web)?.iter().map(|f| length(f).unwrap_or(0)).sum();
    Ok(Size { first_brotli: first[0], first_gzip: first[1], total })
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn remove(dir: &Path) -> Result {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", dir.display())),
        _ => Ok(()),
    }
}

struct Asset {
    name: String,
    /// Kept as `name.br` and `name.gz`.
    packed: bool,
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
            if entry.path().is_dir() {
                pending.push(path);
            } else {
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
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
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

fn write_table(root: &Path, assets: &[Asset]) -> Result {
    let mut rows = String::new();
    for a in assets {
        // Vite puts a content hash in every name under assets/, so those never change.
        let cache = if a.name.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
        let sent = |encoding: &str, suffix: &str| {
            let coded = if a.packed { format!("content-encoding: {encoding}\r\nvary: accept-encoding\r\n") } else { String::new() };
            let headers = format!("{coded}cache-control: {cache}\r\nx-content-type-options: nosniff\r\n");
            let file = format!("../web/{}{}", a.name, if a.packed { suffix } else { "" });
            format!("({headers:?}, include_bytes!({file:?}))")
        };
        let path = format!("/{}", a.name);
        let _ = writeln!(rows, "    ({path:?}, {:?}, {}, {}),", content_type(&a.name), sent("br", ".br"), sent("gzip", ".gz"));
    }
    let code = format!("{HEAD}static FILES: &[(&str, &str, Sent, Sent)] = &[\n{rows}];\n{TAIL}");
    let code = project::rustfmt(root, code)?;
    project::write(&root.join("src/ui.rs"), code)
}

/// What a new app serves until `mote ui` has run: it builds without bun.
pub fn placeholder(root: &Path) -> Result {
    project::write(&root.join("web/index.html"), "<!doctype html><meta charset=utf-8><title>mote</title><p>Run <code>mote ui</code> to build the interface.\n")?;
    write_table(root, &[])
}

const HEAD: &str = r#"// Generated by `mote ui` from ui/. Do not edit.
use mote::http::{Body, Reply, Req};

const INDEX: &[u8] = include_bytes!("../web/index.html");

/// Response headers and bytes.
type Sent = (&'static str, &'static [u8]);

/// Path, content type, what a client that takes brotli gets, and what any other gets.
"#;

const TAIL: &str = r#"
/// A file of the built UI, or its index page for any other path outside /assets/.
pub fn serve(r: &Req) -> Reply {
    match FILES.iter().find(|f| f.0 == r.path) {
        Some(&(_, ctype, brotli, other)) => {
            let (headers, body) = if takes_brotli(r) { brotli } else { other };
            reply(200, ctype, headers, body)
        }
        None if r.path.starts_with("/assets/") => reply(404, "text/plain", "", b"not found"),
        None => reply(200, "text/html; charset=utf-8", "cache-control: no-cache\r\nx-content-type-options: nosniff\r\n", INDEX),
    }
}

fn reply(status: u16, ctype: &'static str, extra: &'static str, body: &'static [u8]) -> Reply {
    Reply { status, ctype, extra, body: Body::Static(body) }
}

/// Only when brotli is asked for by name: browsers do not offer it over plain HTTP, and every
/// client that matters reads gzip.
fn takes_brotli(r: &Req) -> bool {
    r.header("accept-encoding").is_some_and(|list| {
        list.split(',').any(|item| {
            let mut parts = item.split(';').map(str::trim);
            parts.next() == Some("br") && !parts.any(|p| p.strip_prefix("q=").is_some_and(|q| q.parse() == Ok(0.0_f32)))
        })
    })
}
"#;
