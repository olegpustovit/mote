//! The server for bench/files.py and bench/big.py: uploads, forms, downloads and a relay, with small limits on request.
//! files <address> <directory> [upstream port]. FILES_PACE_MS shortens the time a slow upload gets.
use mote::{client, hash::Sha256, http::{Body, Ctx, Reply, Req}, rt, upload::{self, Limits, Take}};
use mote_files::{Dir, Show, form::{self, Form}};
use std::{io, os::unix::fs::FileExt, path::PathBuf, sync::OnceLock, time::Duration};

static DIR: OnceLock<Dir> = OnceLock::new();
static PATH: OnceLock<PathBuf> = OnceLock::new();
static UPSTREAM: OnceLock<u16> = OnceLock::new();

fn text(status: u16) -> Reply { Reply { status, ctype: "text/plain", extra: "", body: Body::Out } }
fn hex(b: &[u8]) -> String { b.iter().map(|b| format!("{b:02x}")).collect() }
fn number(name: &str, default: u64) -> u64 { std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default) }

fn take(r: &Req<'_>) -> Take { if r.path == "/whole" { Take::Whole(1 << 20) } else { Take::Stream(6 << 30) } }

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    if r.path == "/healthz" { return Reply { body: Body::Static(b"ok"), ..text(200) } }
    #[cfg(feature = "count")]
    if r.path == "/debug/bytes" { mote::json::num(&mut c.out, mote::count::bytes() as i64, 1); return Reply { body: Body::Out, ..text(200) } }
    if r.path == "/early" { return text(403) }
    match serve(r, c).await {
        Ok(reply) => reply,
        Err(e) => { c.out.clear(); c.out.extend_from_slice(e.to_string().as_bytes()); text(upload::status(&e)) }
    }
}

async fn serve(r: &Req<'_>, c: &mut Ctx) -> io::Result<Reply> {
    let dir = DIR.get().unwrap();
    let (what, name) = r.path[1..].split_once('/').unwrap_or((&r.path[1..], ""));
    match (r.method, what) {
        ("GET" | "HEAD", "files") => return Ok(dir.reply(r, c, name, Show::Download(name)).await),
        ("DELETE", "files") => dir.remove(name).await?,
        ("PUT", "files") => {
            let mut file = dir.create(c.upload.len()).await?.hashed();
            file.copy(&mut c.upload).await?;
            let saved = file.replace(name).await?;
            c.out.extend_from_slice(format!("{} {}", saved.bytes, hex(&saved.sha256.unwrap())).as_bytes());
        }
        ("POST", "form") => {
            let Some(mut form) = Form::new(r, &mut c.upload, form::Limits::default()) else { return Ok(text(415)) };
            let mut n = 0;
            while let Some(part) = form.next().await? {
                n += 1;
                if part.file_name.is_none() { let v = form.text(1000).await?; c.out.extend_from_slice(format!("{}={v}\n", part.name).as_bytes()); continue }
                let mut file = dir.create(None).await?.hashed();
                while let Some(b) = form.read().await? { file.write(b).await? }
                let saved = file.replace(&format!("{name}{n}")).await?;
                c.out.extend_from_slice(format!("{}: {:?} {} {}\n", part.name, part.file_name.unwrap(), saved.bytes, hex(&saved.sha256.unwrap())).as_bytes());
            }
        }
        // Read and thrown away on the engine's own thread; with a name, hashed there too.
        ("PUT", "sink") => {
            let (mut n, mut hash) = (0, Sha256::default());
            while let Some(b) = c.upload.next().await? { n += b.len(); if !name.is_empty() { hash.update(b) } }
            c.out.extend_from_slice(format!("{n} {}", hex(&hash.finish())).as_bytes());
        }
        ("PUT", "slow") => while c.upload.next().await?.is_some() { rt::sleep(Duration::from_millis(20)).await },
        ("PUT", "whole") => c.out.extend_from_slice(r.body),
        // The same work without the threads, to show what it does to everyone else.
        ("PUT", "direct") => {
            let file = std::fs::File::create(PATH.get().unwrap().join(name))?;
            let mut at = 0;
            while let Some(b) = c.upload.next().await? { file.write_all_at(b, at)?; at += b.len() as u64; }
            file.sync_all()?;
        }
        ("GET", "direct") => {
            let file = std::fs::File::open(PATH.get().unwrap().join(name))?;
            let length = file.metadata()?.len();
            let out = c.stream_sized(length);
            return Ok(Reply { body: Body::Stream(Box::pin(async move {
                let (mut b, mut at) = (vec![0; 64 << 10], 0);
                while at < length { let n = file.read_at(&mut b, at)?; out.send(&b[..n]).await?; at += n as u64; }
                Ok(())
            })), ..text(200) });
        }
        ("PUT" | "GET", "relay") => {
            let head = format!("{} /{name} HTTP/1.1\r\nhost: upstream\r\nconnection: close\r\n", r.method);
            let service = client::dial("127.0.0.1", *UPSTREAM.get().unwrap()).await?;
            return Ok(match upload::relay(service, head.as_bytes(), &mut c.upload).await {
                Ok(back) => Reply { status: back.status, body: Body::Stream(upload::hand_back(c, back)), ..text(200) },
                Err(_) => text(c.upload.error().map_or(502, |e| upload::status(&e))),
            });
        }
        _ => return Ok(text(404)),
    }
    Ok(text(200))
}

fn main() -> io::Result<()> {
    let arg: Vec<String> = std::env::args().skip(1).collect();
    let _ = DIR.set(Dir::open(&arg[1])?.keep_free(number("FILES_KEEP_FREE", 1 << 20)));
    let _ = PATH.set(arg[1].clone().into());
    let _ = UPSTREAM.set(arg.get(2).map_or(0, |p| p.parse().unwrap()));
    let limits = Limits { at_once: number("FILES_AT_ONCE", 256) as usize, pace: (16 << 10, Duration::from_millis(number("FILES_PACE_MS", 20_000))), ..Limits::default() };
    rt::run(async move { if let Err(e) = upload::serve(&arg[0], limits, take, &route).await { eprintln!("{e}"); std::process::exit(1) } })
}
