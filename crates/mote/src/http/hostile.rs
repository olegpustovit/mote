//! Whole connections over a socket pair, read back by a strict HTTP/1.1 client.
use super::*;
use crate::sys;
use crate::fuzz::{Rng, async_cases, block_on, cases, settle, until};
use std::{cell::RefCell, os::unix::net::UnixStream};

thread_local!(static KEPT: RefCell<Vec<Out>> = const { RefCell::new(Vec::new()) });

thread_local!(static HELD: Cell<i32> = const { Cell::new(0) }; static LEFT: Cell<i32> = const { Cell::new(0) });
/// Counts how many are alive.
struct Held;
impl Held { fn new() -> Self { HELD.set(HELD.get() + 1); Held } }
impl Drop for Held { fn drop(&mut self) { HELD.set(HELD.get() - 1) } }

fn ok(body: Body) -> Reply { Reply { status: 200, ctype: "text/plain", extra: "", body } }
async fn app(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match r.path {
        "/204" | "/304" | "/99" | "/1000" => { c.out.extend_from_slice(b"HTTP/1.1 200 x\r\n\r\n"); Reply { status: r.path[1..].parse().unwrap(), ..ok(Body::Out) } }
        "/untyped" | "/untyped-204" | "/untyped-304" => {
            let status = r.path.strip_prefix("/untyped-").map_or(200, |n| n.parse().unwrap());
            Reply { status, ctype: "", ..ok(Body::Static(b"plain")) }
        }
        "/untyped-stream" => {
            let o = c.stream();
            if r.query == "ctx" { c.header("Cache-Control", "no-store, no-transform") }
            let extra = if r.query == "extra" { "cAcHe-Control: private\r\n" } else { "" };
            Reply { ctype: "", extra, ..ok(Body::Stream(Box::pin(async move { o.send(b"plain").await }))) }
        }
        "/204-stream" => { let o = c.stream(); Reply { status: 204, ..ok(Body::Stream(Box::pin(async move { o.send(b"x").await }))) } }
        "/wait" => {
            let _held = Held::new();
            match c.while_connected(async { let _held = Held::new(); rt::sleep(Duration::from_millis(20)).await; 7 }).await {
                Some(n) => { json::num(&mut c.out, n, 1); ok(Body::Out) }
                None => { LEFT.with(|n| n.set(HELD.get())); Reply { status: 499, ..ok(Body::Static(b"")) } }
            }
        }
        "/stream" => { let o = c.stream(); ok(Body::Stream(Box::pin(async move { o.send(b"one").await?; o.send(b"two").await }))) }
        "/keep" => { let o = c.stream(); KEPT.with_borrow_mut(|k| k.push(o)); ok(Body::Static(b"kept")) }
        "/keep-stream" => { let (o, kept) = (c.stream(), c.stream()); KEPT.with_borrow_mut(|k| k.push(kept)); ok(Body::Stream(Box::pin(async move { o.send(b"one").await }))) }
        _ => {
            for part in [r.method.as_bytes(), r.path.as_bytes(), r.query.as_bytes(), r.header("x-id").unwrap_or("-").as_bytes(), r.body] { c.out.extend_from_slice(part); c.out.push(b'|'); }
            ok(Body::Out)
        }
    }
}

fn pair() -> (Io, Io) {
    let (a, b) = UnixStream::pair().unwrap();
    for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
    (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap())
}
/// A client socket whose other end is a served connection.
fn connect(limits: Limits) -> Io { connect_as(limits, false) }
fn connect_as(limits: Limits, last: bool) -> Io {
    let (server, client) = pair();
    let work = Rc::new(move |fd, b, last| request(fd, b, last, limits, &app));
    rt::spawn(conn::<_, false>(server, work, last, rt::live()));
    client
}
async fn read_all(client: &Io) -> Vec<u8> {
    let mut b = Vec::new();
    while matches!(client.read(&mut b, 20).await, Ok(1..)) {}
    b
}
async fn talk(pieces: &[&[u8]]) -> Vec<u8> {
    let client = connect(Limits::default());
    for p in pieces {
        if client.write(p, &[]).await.is_err() { break }
        if pieces.len() > 1 { settle().await }
    }
    // SAFETY: the client still owns this descriptor.
    unsafe { sys::shutdown(client.fd(), sys::SHUT_WR) };
    read_all(&client).await
}

#[test]
#[cfg_attr(miri, ignore)]
fn the_engine_keeps_request_secrets_out_of_stderr() {
    const CHILD: &str = "MOTE_TEST_LOG_PATHS";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "http::hostile::the_engine_keeps_request_secrets_out_of_stderr", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        let stderr = str::from_utf8(&out.stderr).unwrap();
        assert!(out.status.success(), "{stderr}");
        assert!(!stderr.contains("PATH_SECRET") && !stderr.contains("QUERY_SECRET"), "{stderr}");
        let lines: Vec<serde_json::Value> = stderr.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert!(lines.iter().any(|l| l["msg"] == "request" && l["path"] == "/ok" && l["status"] == 200), "{stderr}");
        assert!(lines.iter().any(|l| l["msg"] == "request" && l.get("path").is_none() && l["status"] == 404), "{stderr}");
        assert!(lines.iter().any(|l| l["msg"] == "request refused" && l["path"] == "/upload" && l["status"] == 413), "{stderr}");
        assert!(lines.iter().any(|l| l["msg"] == "panic" && l["file"].is_string() && l["line"].is_u64() && l["column"].is_u64()), "{stderr}");
        assert!(lines.iter().any(|l| l["msg"] == "reply cut short" && l["error"] == "Other"), "{stderr}");
        let quiet: Vec<_> = lines.iter().filter(|l| l["msg"] == "request" && l["path"] == "/quiet").map(|l| l["status"].as_u64().unwrap()).collect();
        assert_eq!(quiet, [400, 500], "{stderr}");
        return;
    }
    log::paths(|path| match path.split('/').nth(1) { Some("ok") => "/ok", Some("upload") => "/upload", Some("quiet") => "/quiet", _ => "" });
    async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
        let target = || format!("{}?{}", r.path, r.query);
        match r.path.split('/').nth(1) {
            Some("ok") => ok(Body::Static(b"")),
            Some("panic") => panic!("{}", target()),
            Some("cut") => {
                let _ = c.stream_sized(1);
                let secret = target();
                ok(Body::Stream(Box::pin(async move { Err(io::Error::other(secret)) })))
            }
            Some("quiet") => {
                c.quiet();
                let status = r.path.split('/').nth(2).unwrap().parse().unwrap();
                Reply { status, ..ok(Body::Static(b"")) }
            }
            _ => Reply { status: 404, ..ok(Body::Static(b"")) },
        }
    }
    block_on(|| async {
        for (path, headers, code) in [
            ("ok", "Host: x\r\n", 200), ("refused", "", 400),
            ("large", "Host: x\r\nContent-Length: 5\r\n", 413),
            ("absent", "Host: x\r\n", 404), ("panic", "Host: x\r\n", 0),
            ("cut", "Host: x\r\n", 200), ("upload", "Host: x\r\nContent-Length: 1\r\n", 413),
            ("quiet/200", "Host: x\r\n", 200), ("quiet/302", "Host: x\r\n", 302),
            ("quiet/400", "Host: x\r\n", 400), ("quiet/99", "Host: x\r\n", 500),
        ] {
            let client = if path == "upload" {
                let at = crate::test::address();
                let listener = std::net::TcpListener::bind(at).unwrap();
                rt::spawn(async move {
                    crate::upload::serve_on(listener, crate::upload::Limits::default(), |_| crate::upload::Take::Whole(0), &route).await.unwrap();
                });
                Io::connect(at).await.unwrap()
            } else {
                let (server, client) = pair();
                attach(server, |fd, b, last| request(fd, b, last, Limits { body_bytes: 4, ..Limits::default() }, &route));
                client
            };
            client.write(format!("GET /{path}/PATH_SECRET?QUERY_SECRET HTTP/1.1\r\n{headers}Connection: close\r\n\r\n").as_bytes(), &[]).await.unwrap();
            let mut answer = Vec::new();
            client.read(&mut answer, 1).await.unwrap();
            if code == 0 { assert!(answer.is_empty()) }
            else { assert!(answer.starts_with(format!("HTTP/1.1 {code}").as_bytes())) }
            if path == "cut" { assert_eq!(client.read(&mut answer, 1).await.unwrap(), 0) }
        }
    });
}

struct Answer { status: u16, body: Vec<u8>, close: bool, head: String }
/// Splits a reply stream as a strict proxy does. Panics on anything it would have to guess.
fn answers(mut b: &[u8], methods: &[&str]) -> Vec<Answer> {
    let mut all: Vec<Answer> = Vec::new();
    while !b.is_empty() {
        let end = b.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_else(|| panic!("no complete head in {:?}", String::from_utf8_lossy(b)));
        let head = std::str::from_utf8(&b[..end]).unwrap().to_owned();
        assert_eq!(head.matches('\n').count(), head.matches("\r\n").count(), "bare LF in {head:?}");
        b = &b[end + 4..];
        let status: u16 = head.strip_prefix("HTTP/1.1 ").unwrap()[..3].parse().unwrap();
        assert_eq!(head.as_bytes()[12], b' ', "{head:?}");
        let get = |n: &str| { let mut v = head.split("\r\n").skip(1).filter_map(|l| l.split_once(": ")).filter(|(k, _)| k.eq_ignore_ascii_case(n)); let one = v.next().map(|x| x.1); assert!(v.next().is_none(), "repeated {n} in {head:?}"); one };
        if status == 100 { all.push(Answer { status, body: vec![], close: false, head }); continue }
        let method = methods.get(all.iter().filter(|a| a.status != 100).count()).copied().unwrap_or("GET");
        let (length, chunked) = (get("content-length").map(|n| n.parse::<usize>().unwrap()), get("transfer-encoding").is_some());
        assert!(!(length.is_some() && chunked));
        let mut body = Vec::new();
        if matches!(status, 204 | 304) { assert!(length.is_none() && !chunked, "{head:?}"); }
        else if method == "HEAD" {}
        else if chunked {
            loop {
                let e = b.windows(2).position(|w| w == b"\r\n").expect("chunk size line");
                let n = usize::from_str_radix(std::str::from_utf8(&b[..e]).unwrap(), 16).unwrap();
                body.extend_from_slice(&b[e + 2..e + 2 + n]);
                assert_eq!(&b[e + 2 + n..e + 4 + n], b"\r\n");
                b = &b[e + 4 + n..];
                if n == 0 { break }
            }
        } else if let Some(n) = length { assert!(b.len() >= n, "body cut short"); body = b[..n].to_vec(); b = &b[n..]; }
        else { assert_eq!(get("connection"), Some("close")); body = std::mem::take(&mut b).to_vec(); }
        let close = get("connection") == Some("close");
        assert!(!close || b.is_empty(), "bytes after a closing reply: {:?}", String::from_utf8_lossy(b));
        all.push(Answer { status, body, close, head });
    }
    all
}

#[test]
fn refusals_are_well_formed() {
    block_on(|| async {
        for (wire, status) in [
            (&b"GET / HTTP/1.1\nHost: x\n\n"[..], 400),
            (b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", 411),
            (b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 1048577\r\n\r\n", 413),
        ] {
            let got = answers(&talk(&[wire]).await, &[]);
            assert_eq!((got.len(), got[0].status, got[0].close, &got[0].body[..]), (1, status, true, &b""[..]));
        }
    });
}

#[test]
fn targets_and_hosts_a_proxy_reads_differently_are_refused() {
    for wire in [
        "GET http://other/x HTTP/1.1\r\nHost: a\r\n\r\n", "GET x HTTP/1.1\r\nHost: a\r\n\r\n", "GET * HTTP/1.1\r\nHost: a\r\n\r\n",
        "CONNECT a:443 HTTP/1.1\r\nHost: a\r\n\r\n", "GET /a#b?c HTTP/1.1\r\nHost: a\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a\r\nhost: a\r\n\r\n",
        "GET / HTTP/1.1\r\n\r\n", "GET / HTTP/1.1\r\nX-Host: a\r\n\r\n",
    ] { assert!(matches!(parse_head(wire.as_bytes(), BODY), Parsed::Bad(400)), "{wire:?}"); }
    for wire in ["OPTIONS * HTTP/1.1\r\nHost: a\r\n\r\n", "GET //a/../%2e%2F?x=http://b HTTP/1.1\r\nHost: a\r\n\r\n", "GET / HTTP/1.0\r\n\r\n"] {
        assert!(matches!(parse_head(wire.as_bytes(), BODY), Parsed::Done(_)), "{wire:?}");
    }
}

#[test]
fn an_empty_ctype_writes_no_content_type_header() {
    block_on(|| async {
        let request = ["/untyped", "/untyped-204", "/untyped-304", "/after"].map(|path| format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n")).concat();
        let got = answers(&talk(&[request.as_bytes()]).await, &["GET"; 4]);
        assert_eq!(got.iter().map(|a| a.status).collect::<Vec<_>>(), [200, 204, 304, 200]);
        assert_eq!(got.iter().map(|a| a.body.as_slice()).collect::<Vec<_>>(), [b"plain".as_slice(), b"", b"", b"GET|/after||-||"]);
        for a in &got[..3] { assert!(!a.head.contains("\r\ncontent-type:"), "{}", a.head); }
        assert!(got[3].head.contains("\r\ncontent-type: text/plain"));

        let client = connect(Limits::default());
        client.write(b"GET /untyped-stream HTTP/1.1\r\nHost: x\r\n\r\n", &[]).await.unwrap();
        let stream = answers(&read_all(&client).await, &["GET"]);
        assert_eq!((stream.len(), stream[0].status, stream[0].body.as_slice()), (1, 200, &b"plain"[..]));
        assert!(!stream[0].head.contains("\r\ncontent-type:"), "{}", stream[0].head);
    });
}

#[test]
fn stream_cache_control_is_only_a_default() {
    block_on(|| async {
        for (query, expected) in [("ctx", "no-store, no-transform"), ("extra", "private"), ("", "no-store")] {
            let wire = format!("GET /untyped-stream?{query} HTTP/1.1\r\nHost: local\r\n\r\n");
            let client = connect(Limits::default());
            client.write(wire.as_bytes(), &[]).await.unwrap();
            let reply = answers(&read_all(&client).await, &["GET"]);
            let values: Vec<_> = head::all(reply[0].head.as_bytes(), "cache-control").collect();
            assert_eq!(values, [expected.as_bytes()]);
        }
    });
}

#[test]
fn replies_without_a_body_keep_the_pipeline_in_step() {
    block_on(|| async {
        for (path, method, status) in [("/204", "GET", 204), ("/304", "GET", 304), ("/204", "HEAD", 204), ("/x", "HEAD", 200), ("/99", "GET", 500), ("/1000", "GET", 500)] {
            let wire = format!("{method} {path} HTTP/1.1\r\nHost: x\r\n\r\nGET /after HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
            let got = answers(&talk(&[wire.as_bytes()]).await, &[method, "GET"]);
            assert_eq!(got.iter().map(|a| a.status).collect::<Vec<_>>(), [status, 200], "{method} {path}");
            assert_eq!((&got[0].body[..], &got[1].body[..]), (&b""[..], &b"GET|/after||-||"[..]));
        }
        let got = answers(&talk(&[b"GET /204-stream HTTP/1.1\r\nHost: x\r\n\r\n"]).await, &["GET"]);
        assert_eq!((got.len(), got[0].status), (1, 204));
    });
}

#[test]
fn work_for_a_client_that_left_is_dropped() {
    const ASK: &[u8] = b"GET /wait HTTP/1.1\r\nHost: x\r\n\r\n";
    block_on(|| async {
        // It stays, silent or sending its next requests: the work is finished.
        for wire in [ASK.to_vec(), ASK.repeat(3)] {
            let client = connect(Limits::default());
            client.write(&wire, &[]).await.unwrap();
            let mut b = Vec::new();
            while !b.ends_with(b"7") || b.iter().filter(|b| **b == b'7').count() < wire.len() / ASK.len() { assert!(client.read(&mut b, 1).await.unwrap() > 0) }
            assert!(answers(&b, &[]).iter().all(|a| a.status == 200 && a.body == b"7"));
        }
        // It leaves, by closing or by ending only what it sends, also with input still unread, and also at once.
        for (more, half, at_once) in [(&b""[..], false, false), (ASK, false, false), (b"", true, false), (ASK, true, false), (b"", true, true)] {
            LEFT.set(0);
            let client = connect(Limits::default());
            client.write(ASK, more).await.unwrap();
            if !at_once { settle().await; assert_eq!(HELD.get(), 2, "the work has begun"); }
            let kept = if half { unsafe { sys::shutdown(client.fd(), sys::SHUT_WR) }; Some(client) } else { drop(client); None };
            settle().await;
            assert_eq!((LEFT.get(), HELD.get()), (1, 0), "the work was dropped before the handler went on");
            if let Some(client) = kept { assert_eq!(answers(&read_all(&client).await, &[])[0].status, 499); }
        }
    });
}

#[test]
fn the_last_connections_get_one_reply_and_no_stream() {
    block_on(|| async {
        for (path, status) in [("/x", 200), ("/stream", 503)] {
            let client = connect_as(Limits::default(), true);
            client.write(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").repeat(2).as_bytes(), &[]).await.unwrap();
            let got = answers(&read_all(&client).await, &[]);
            assert_eq!((got.len(), got[0].status, got[0].close), (1, status, true), "{path}");
        }
    });
}

#[test]
fn a_slow_sender_cannot_hold_one_of_the_last_connections() {
    block_on(|| async {
        let client = connect_as(Limits { request_time: Duration::from_secs(60), ..Limits::default() }, true);
        client.write(b"GET / HT", &[]).await.unwrap();
        let start = Instant::now();
        let got = answers(&read_all(&client).await, &[]);
        assert_eq!((got.len(), got[0].status), (1, 408));
        assert!(start.elapsed() < Duration::from_secs(1));
    });
}

/// Many slow uploads share one limit. Small requests never notice it.
#[test]
fn large_requests_and_replies_share_one_memory_limit() {
    async fn app(r: &Req<'_>, c: &mut Ctx) -> Reply {
        if r.path == "/big" { c.out.resize(1 << 20, b'x'); return ok(Body::Out) }
        json::num(&mut c.out, r.body.len() as i64, 1);
        ok(Body::Out)
    }
    let connect = || {
        let (server, client) = pair();
        let work = Rc::new(move |fd, b, last| request(fd, b, last, Limits::default(), &app));
        rt::spawn(conn::<_, false>(server, work, false, rt::live()));
        client
    };
    block_on(move || async move {
        memory::limit(100_000);
        let part = [b"POST /p HTTP/1.1\r\nHost: x\r\nContent-Length: 60000\r\n\r\n".to_vec(), vec![b'x'; 40_000]].concat();
        let mut slow: Vec<_> = (0..4).map(|_| connect()).collect();
        for client in &slow { client.write(&part, &[]).await.unwrap(); settle().await; }
        // The first two fit, the others are told to come back.
        for client in slow.drain(2..) {
            let got = answers(&read_all(&client).await, &["POST"]);
            assert_eq!((got[0].status, got[0].close, got[0].head.contains("retry-after: ")), (503, true, true));
        }
        for client in &slow { assert!(client.peek().is_err()); }
        let small = connect();
        small.write(b"POST /p HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 3\r\n\r\nabc", &[]).await.unwrap();
        assert_eq!(answers(&read_all(&small).await, &["POST"])[0].body, b"3");
        // One that leaves makes room, and the other one is served.
        slow.pop();
        settle().await;
        for (client, wire) in [(slow.pop().unwrap(), vec![b'x'; 20_000]), (connect(), [&part[..], &[b'x'; 20_000]].concat())] {
            client.write(&wire, &[]).await.unwrap();
            let mut b = Vec::new();
            while !b.ends_with(b"60000") { assert!(client.read(&mut b, 1).await.unwrap() > 0); }
        }
        // A reply beyond the limit has to be taken at once.
        let (lazy, quick) = (connect(), connect());
        for client in [&lazy, &quick] { client.write(b"GET /big HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", &[]).await.unwrap(); }
        assert_eq!(answers(&read_all(&quick).await, &["GET"])[0].body.len(), 1 << 20);
        rt::sleep(HURRY + Duration::from_millis(10)).await;
        assert!(read_all(&lazy).await.len() < 1 << 20);
    });
}

#[test]
fn a_proxy_that_writes_in_one_go_still_finds_the_refusal() {
    use std::io::{ErrorKind::WouldBlock, Read, Write};
    block_on(|| async {
        let (server, mut client) = UnixStream::pair().unwrap();
        for s in [&server, &client] { s.set_nonblocking(true).unwrap(); }
        attach(Io::new(server.into()).unwrap(), |fd, b, last| request(fd, b, last, Limits::default(), &app));
        client.write_all(b"POST /x HTTP/1.1\r\nHost: x\r\nContent-Length: 900000000\r\n\r\n").unwrap();
        // As nginx sends a stored body: it looks for a reply only when it cannot write, and an error there is the end.
        let mut got = [0; 99];
        loop {
            loop { match client.write(&[b'x'; 9999]) { Ok(_written) => {} Err(e) => { assert_eq!(e.kind(), WouldBlock, "closed under a peer that was writing"); break } } }
            match client.read(&mut got) { Ok(_) => break, Err(e) => assert_eq!(e.kind(), WouldBlock) }
            rt::sleep(Duration::from_millis(1)).await;
        }
        assert!(got.starts_with(b"HTTP/1.1 413 "));
    });
}

#[test]
fn http_1_0_gets_no_chunks() {
    block_on(|| async {
        for (version, chunked) in [("1.0", false), ("1.1", true)] {
            let client = connect(Limits::default());
            client.write(format!("GET /stream HTTP/{version}\r\nHost: x\r\n\r\n").as_bytes(), &[]).await.unwrap();
            let wire = read_all(&client).await;
            let got = answers(&wire, &["GET"]);
            assert_eq!((got.len(), &got[0].body[..], got[0].close), (1, &b"onetwo"[..], true), "{}", got[0].head);
            assert_eq!(got[0].head.contains("chunked"), chunked);
        }
    });
}

#[test]
fn a_client_waiting_for_100_continue_is_told_to_go_on() {
    block_on(|| async {
        let head = "POST /p HTTP/1.1\r\nHost: x\r\nExpect: 100-Continue\r\nConnection: close\r\nContent-Length: 3\r\n\r\n";
        let client = connect(Limits::default());
        client.write(head.as_bytes(), &[]).await.unwrap();
        settle().await;
        let mut b = Vec::new();
        assert!(client.peek().is_ok(), "no interim reply");
        client.read(&mut b, 1).await.unwrap();
        assert_eq!(b, b"HTTP/1.1 100 Continue\r\n\r\n");
        client.write(b"abc", &[]).await.unwrap();
        assert_eq!(answers(&read_all(&client).await, &["POST"])[0].body, b"POST|/p||-|abc|");
        // Not when the body came along, the client is HTTP/1.0, or the body is refused anyway.
        for (wire, status) in [(format!("{head}abc"), 200), (head.replace("1.1", "1.0") + "abc", 200), (head.replace(": 3", ": 1048577"), 413)] {
            let got = answers(&talk(&[wire.as_bytes()]).await, &["POST"]);
            assert_eq!(got.iter().map(|a| a.status).collect::<Vec<_>>(), [status]);
        }
        let (old, client) = (head.replace("1.1", "1.0"), connect(Limits::default()));
        client.write(old.as_bytes(), &[]).await.unwrap();
        settle().await;
        assert!(client.peek().is_err());
    });
}

/// A handle kept past its stream must not reach the client, nor whoever gets the descriptor next.
#[test]
fn a_kept_stream_handle_is_dead() {
    block_on(|| until(|| async {
        let client = connect(Limits::default());
        client.write(b"GET /keep HTTP/1.1\r\nHost: x\r\n\r\n", &[]).await.unwrap();
        settle().await;
        let early = KEPT.with_borrow_mut(|k| k.pop()).unwrap();
        assert!(early.send(b"injected").await.is_err());
        assert!(early.closed());
        client.write(b"GET /keep-stream HTTP/1.1\r\nHost: x\r\n\r\n", &[]).await.unwrap();
        let got = answers(&read_all(&client).await, &["GET", "GET"]);
        assert_eq!((&got[0].body[..], &got[1].body[..], got.len()), (&b"kept"[..], &b"one"[..], 2));
        let late = KEPT.with_borrow_mut(|k| k.pop()).unwrap();
        assert!(late.closed() && late.send(b"x").await.is_err());
        drop(client);
        settle().await;
        // The closed descriptor numbers come back for these.
        let next: Vec<_> = (0..4).map(|_| pair()).collect();
        if !next.iter().any(|(a, b)| [a.fd(), b.fd()].contains(&late.fd)) { return false }
        for kept in [&early, &late] {
            assert!(kept.closed() && kept.send(b"injected").await.is_err());
            kept.watch();
        }
        for (a, b) in &next { assert!(a.peek().is_err() && b.peek().is_err(), "wrote to another connection"); }
        true
    }));
}

/// A send dropped half way leaves half a chunk on the wire, so the stream must end unfinished.
#[test]
fn a_cancelled_send_ends_the_stream() {
    async fn app(_: &Req<'_>, c: &mut Ctx) -> Reply {
        let o = c.stream();
        ok(Body::Stream(Box::pin(async move {
            let big = vec![b'x'; 4 << 20];
            {
                let mut send = std::pin::pin!(o.send(&big));
                poll_fn(|cx| { assert!(send.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
                assert!(o.send(b"beside").await.is_err());
            }
            assert!(o.send(b"after").await.is_err());
            Ok(())
        })))
    }
    block_on(|| async {
        let (server, client) = pair();
        let work = Rc::new(move |fd, b, last| request(fd, b, last, Limits::default(), &app));
        rt::spawn(conn::<_, false>(server, work, false, rt::live()));
        client.write(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n", &[]).await.unwrap();
        let wire = read_all(&client).await;
        assert!(wire.len() > 1000 && wire.ends_with(b"xxx"), "{:?}", String::from_utf8_lossy(&wire[wire.len() - 20..]));
    });
}

#[test]
fn reply_headers_cannot_break_framing() {
    let mut cx = Ctx::test();
    for (k, v) in [("Content-Length", "5"), ("transfer-encoding", "chunked"), ("Connection", "keep-alive"), ("x", "a\x01b"), ("x", "a\x7fb")] { cx.header(k, v); }
    assert_eq!(cx.head, b"");
    cx.header("x", "a\tb\u{e9}");
    assert_eq!(cx.head, "x: a\tb\u{e9}\r\n".as_bytes());
}

const BYTES: &[u8] = b"\r\n\r\n \t:,;/?#%*+-0123456789aAzZ\"\\\0\x0b\x0c\x7f\x80\xff_()[]";
fn one_request(r: &mut Rng, out: &mut Vec<u8>, close: bool) -> (&'static str, Vec<u8>) {
    let method = r.pick(&["GET", "POST", "HEAD", "DELETE"]);
    let body: Vec<u8> = (0..if method == "GET" { 0 } else { let n = r.pick(&[0, 1, 30, 5000]); r.below(n + 1) }).map(|_| r.pick(BYTES)).collect();
    let (path, query, id) = (format!("/{:x}", r.next()), format!("q={:x}?", r.next()), r.next());
    out.extend_from_slice(format!("{method} {path}?{query} HTTP/1.1\r\n").as_bytes());
    let mut fields = vec![format!("Host: {:x}", r.next()), format!("X-Id:\t {id} \t"), format!("Content-Length: {}{}", r.pick(&["", "0", "000"]), body.len())];
    if body.is_empty() && r.one_in(2) { fields.pop(); }
    for _ in 0..r.below(9) { fields.push(format!("X-{:x}:{}{:x}", r.next(), r.pick(&["", " ", "\t"]), r.next())); }
    fields.push(format!("Connection: {}", if close { "x, Close" } else { "Keep-Alive" }));
    while !fields.is_empty() { let i = r.below(fields.len()); out.extend_from_slice(fields.swap_remove(i).as_bytes()); out.extend_from_slice(b"\r\n"); }
    out.extend_from_slice(b"\r\n"); out.extend_from_slice(&body);
    let mut want = format!("{method}|{path}|{query}|{id}|").into_bytes(); want.extend_from_slice(&body); want.push(b'|');
    if method == "HEAD" { want.clear(); }
    (method, want)
}

#[test]
fn any_split_gives_the_same_replies() {
    async_cases(40, |mut r| async move {
        let n = 1 + r.below(4);
        let (mut wire, mut methods, mut want) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..n { let (m, w) = one_request(&mut r, &mut wire, i + 1 == n); methods.push(m); want.push(w); }
        let mut cuts: Vec<usize> = (0..r.below(12)).map(|_| r.below(wire.len())).collect();
        if wire.len() < 600 && r.one_in(4) { cuts = (0..wire.len()).collect(); }
        cuts.extend([0, wire.len()]); cuts.sort_unstable(); cuts.dedup();
        let pieces: Vec<&[u8]> = cuts.windows(2).map(|w| &wire[w[0]..w[1]]).collect();
        let got = answers(&talk(&pieces).await, &methods);
        assert!(got.iter().all(|a| a.status == 200) && got.iter().map(|a| &a.body).eq(&want));
    });
}

#[test]
fn mutated_requests_end_where_httparse_says() {
    cases(500, |r| {
        let mut wire = Vec::new();
        for _ in 0..1 + r.below(2) { one_request(r, &mut wire, false); }
        r.mutate(&mut wire, BYTES);
        if r.one_in(3) { let line = r.pick(&["Content-Length: 5\r\n", "content-length:\t0\r\n", "Transfer-Encoding: chunked\r\n", "Transfer-Encoding : chunked\r\n", " folded\r\n", "Host: b\r\n", "\r\n"]); if let Some(at) = wire.windows(2).position(|w| w == b"\r\n") { wire.splice(at + 2..at + 2, line.bytes()); } }
        let whole = parse_head(&wire, BODY);
        // What a prefix decided, more bytes cannot change.
        for cut in 0..wire.len().min(700) {
            match (parse_head(&wire[..cut], BODY), &whole) {
                (Parsed::Partial, _) | (Parsed::Bad(_), Parsed::Bad(_)) => {}
                (Parsed::Done(a), Parsed::Done(b)) => assert_eq!((a.head, a.len, a.keep), (b.head, b.len, b.keep)),
                _ => panic!("the verdict changed after {cut} bytes"),
            }
        }
        let Parsed::Done(p) = whole else { return };
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut other = httparse::Request::new(&mut headers);
        assert_eq!(other.parse(&wire), Ok(httparse::Status::Complete(p.head)));
        assert!(other.path.unwrap().starts_with('/') || other.path == Some("*"));
        let all = |n: &str| other.headers.iter().filter(|h| h.name.eq_ignore_ascii_case(n)).map(|h| h.value).collect::<Vec<_>>();
        assert!(all("transfer-encoding").is_empty() && all("content-length").len() < 2);
        assert!(all("host").len() == 1 || other.version == Some(0) && all("host").is_empty());
        let length = all("content-length").first().map_or(0, |v| std::str::from_utf8(v).unwrap().trim_matches([' ', '\t']).parse().unwrap());
        assert_eq!(p.len, p.head + length);
    });
}

/// Whatever arrives, the connection answers in well-formed replies and ends.
#[test]
fn garbage_gets_only_well_formed_replies() {
    async_cases(150, |mut r| async move {
        let mut wire = Vec::new();
        for _ in 0..1 + r.below(3) { one_request(&mut r, &mut wire, false); }
        r.mutate(&mut wire, BYTES);
        let at = r.below(wire.len() + 1);
        let got = talk(&[&wire[..at], &wire[at..]]).await;
        // The methods are unknown here, so only look at the shape of the last reply when it is a refusal.
        if let Some(i) = got.windows(13).rposition(|w| w.starts_with(b"HTTP/1.1 4")) { assert!(got[i..].ends_with(b"\r\n\r\n")); }
    });
}
