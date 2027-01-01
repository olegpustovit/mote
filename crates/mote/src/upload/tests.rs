//! The chunk decoder against a plain model, and whole connections with streamed bodies over socket pairs.
use std::cell::Cell;
use super::*;
use crate::{fuzz::{Rng, async_cases, block_on, cases, settle}, http::Body as Out};
use std::os::unix::net::UnixStream;

/// Feeds `wire` in the given pieces. The data, what follows the body, and whether it ended.
fn decode(wire: &[u8], cuts: &[usize], limit: u64) -> Result<(Vec<u8>, Vec<u8>, bool), ErrorKind> {
    let (mut c, mut data) = (Chunks::new(), Vec::new());
    let mut from = 0;
    for &to in cuts.iter().chain([&wire.len()]) {
        let mut b = wire[from..to].to_vec();
        let (w, r) = c.decode(&mut b, limit).map_err(|e| e.kind())?;
        data.extend_from_slice(&b[..w]);
        if c.at == At::End { return Ok((data, wire[from + r..].to_vec(), true)) }
        assert_eq!(r, b.len());
        from = to;
    }
    Ok((data, vec![], false))
}

#[test]
fn chunks_split_at_every_byte_and_every_pair_of_bytes() {
    let wire = b"4\r\nWiki\r\n0006;a=\"b;c\"\r\npedia \r\nD; x\r\nin \r\n\r\nchunks\r\n0;last\r\nExpires: x\r\nT:\r\n\r\nGET /next";
    let want = Ok((b"Wikipedia in \r\n\r\nchunks".to_vec(), b"GET /next".to_vec(), true));
    for a in 0..=wire.len() { for b in a..=wire.len() { assert_eq!(decode(wire, &[a, b], 100), want, "{a} {b}"); } }
    let each: Vec<usize> = (0..wire.len()).collect();
    assert_eq!(decode(wire, &each, 23), want);
    assert_eq!(decode(wire, &each, 22), Err(ErrorKind::FileTooLarge));
    // Every proper prefix is unfinished, never complete and never wrong.
    for end in 0..wire.len() - b"GET /next".len() { assert!(matches!(decode(&wire[..end], &[], 100), Ok((_, _, false))), "{end}"); }
}

#[test]
fn chunks_a_proxy_could_read_differently_are_refused() {
    for wire in [
        "\r\n", "\n", " 1\r\na", "1 \r\na", "1\t;x\r\na", "+1\r\na", "-1\r\n", "0x1\r\na", ";x\r\n", "g\r\n", "1\na\r\n", "1\r\r\na", "1\ra", "1;x\na", "1;x\ry\r\na", "1;\0\r\na", "1;\x7f\r\n",
        "1\r\naa", "1\r\na\n", "1\r\na\ra", "1\r\na0\r\n\r\n", "00000000000000001\r\na", "10000000000000000\r\n", "1_0\r\n",
        "0\r\nx\r\n\r\n", "0\r\n x: y\r\n\r\n", "0\r\nx : y\r\n\r\n", "0\r\nx: y\n\r\n\r\n", "0\r\na: b\r\n c\r\n\r\n", "0\r\nContent-Length: 5\r\n\r\n", "0\r\ntransfer-encoding: chunked\r\n\r\n", "0\r\nHost: x\r\n\r\n",
    ] { assert_eq!(decode(wire.as_bytes(), &[], 100), Err(ErrorKind::InvalidData), "{wire:?}"); }
    assert_eq!(decode(b"ffffffffffffffff\r\n", &[], u64::MAX - 1), Err(ErrorKind::FileTooLarge));
}

#[test]
fn extensions_and_trailers_are_bounded() {
    let big = "x".repeat(EXTRA as usize + 2);
    assert_eq!(decode(format!("1;{big}\r\n").as_bytes(), &[], 9), Err(ErrorKind::InvalidData));
    assert_eq!(decode("1;xxxx\r\na\r\n".repeat(1500).as_bytes(), &[], 9999), Err(ErrorKind::InvalidData), "together too");
    // A signature on each chunk of ordinary size is what some storage clients send.
    let signed = format!("400;chunk-signature={}\r\n{}\r\n", "f".repeat(64), "d".repeat(1024)).repeat(1000);
    assert!(decode(signed.as_bytes(), &[], 2 << 20).is_ok());
    assert_eq!(decode(format!("0\r\nx: {big}\r\n\r\n").as_bytes(), &[], 9), Err(ErrorKind::InvalidData));
    assert_eq!(decode(format!("0\r\n{}\r\n", "x: y\r\n".repeat(17)).as_bytes(), &[], 9), Err(ErrorKind::InvalidData));
    assert!(decode(format!("0\r\n{}\r\n", "x: y\r\n".repeat(16)).as_bytes(), &[], 9).unwrap().2);
}

const BYTES: &[u8] = b"\r\n\r\n0123456789abcdefABCDEF;; \t:x\0\x7f\xff";
fn chunked(r: &mut Rng, body: &[u8]) -> Vec<u8> {
    let (mut o, mut at) = (Vec::new(), 0);
    while at < body.len() {
        let most = r.pick(&[1, 5, 3000]).min(body.len() - at);
        let n = 1 + r.below(most);
        let size = if r.one_in(2) { format!("{n:x}") } else { format!("{n:03X}") };
        o.extend_from_slice(format!("{size}{}\r\n", r.pick(&["", "", ";a", ";a=\"b\"; c"])).as_bytes());
        o.extend_from_slice(&body[at..at + n]);
        o.extend_from_slice(b"\r\n");
        at += n;
    }
    o.extend_from_slice(r.pick(&["0\r\n\r\n", "000\r\n\r\n", "0;x\r\n\r\n", "0\r\nA: b\r\n\r\n"]).as_bytes());
    o
}
fn body(r: &mut Rng) -> Vec<u8> { let n = r.pick(&[1, 40, 9000]); (0..r.below(n)).map(|_| r.pick(BYTES)).collect() }
fn cuts(r: &mut Rng, len: usize) -> Vec<usize> { let mut c: Vec<usize> = (0..r.below(12)).map(|_| r.below(len + 1)).collect(); c.sort_unstable(); c }

#[test]
fn random_chunks_come_back_and_mutations_never_depend_on_the_split() {
    cases(600, |r| {
        let data = body(r);
        let mut wire = chunked(r, &data);
        let next = body(r);
        wire.extend_from_slice(&next);
        let c = cuts(r, wire.len());
        assert_eq!(decode(&wire, &c, data.len() as u64), Ok((data, next, true)));
        r.mutate(&mut wire, BYTES);
        let c = cuts(r, wire.len());
        assert_eq!(decode(&wire, &c, 1 << 20), decode(&wire, &[], 1 << 20));
    });
}

fn text(status: u16) -> Reply { Reply { status, ctype: "text/plain", extra: "", body: Out::Out } }
fn take(r: &Req<'_>) -> Take { match r.path { "/whole" => Take::Whole(1 << 20), "/whole-60k" => Take::Whole(60_000), _ => Take::Stream(2 << 20) } }
async fn app(r: &Req<'_>, c: &mut Ctx) -> Reply {
    c.out.extend_from_slice(format!("{}|{}|", r.method, r.path).as_bytes());
    let mut most = usize::MAX;
    match r.path {
        "/early" => return text(403),
        "/some" => most = 1,
        "/drop" => {
            // A read given up half way takes nothing with it.
            for _ in 0..3 {
                let mut read = pin!(c.upload.next());
                let mut first = true;
                poll_fn(|cx| if std::mem::take(&mut first) { assert!(read.as_mut().poll(cx).is_pending()); rt::wake(rt::current()); Poll::Pending } else { Poll::Ready(()) }).await;
            }
        }
        "/stream" => {
            let out = c.stream_sized(6);
            return Reply { body: Out::Stream(Box::pin(async move { out.send(b"abc").await?; out.send(b"def").await })), ..text(200) }
        }
        "/long" => {
            let out = c.stream_sized(3);
            return Reply { body: Out::Stream(Box::pin(async move { out.send(b"ab").await?; assert!(out.send(b"cde").await.is_err()); Ok(()) })), ..text(200) }
        }
        _ => {}
    }
    c.out.extend_from_slice(r.body);
    while most > 0 {
        match c.upload.next().await {
            Ok(Some(p)) => c.out.extend_from_slice(p),
            Ok(None) => return text(200),
            Err(e) => {
                assert_eq!(c.upload.next().await.unwrap_err().kind(), e.kind(), "an error stays");
                assert!(c.upload.error().is_some());
                return text(status(&e))
            }
        }
        most -= 1;
    }
    text(200)
}

fn pair() -> (Io, Io) {
    let (a, b) = UnixStream::pair().unwrap();
    for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
    (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap())
}
fn quick() -> Limits { Limits { request_time: Duration::from_millis(300), at_once: 2, pace: (100, Duration::from_millis(100)) } }
fn connect(limits: Limits) -> Io {
    let (server, client) = pair();
    http::attach(server, move |fd, b, last| request(fd, b, last, limits, take, &app));
    client
}
async fn read_all(client: &Io) -> Vec<u8> {
    let mut b = Vec::new();
    while matches!(client.read(&mut b, 20).await, Ok(1..)) {}
    b
}
/// Status and body of each reply. Each must state its length.
fn answers(mut b: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut all = Vec::new();
    while !b.is_empty() {
        let end = b.windows(4).position(|w| w == b"\r\n\r\n").expect("a whole head") + 4;
        let head = String::from_utf8(b[..end].to_vec()).unwrap();
        let status = head[9..12].parse().unwrap();
        let n = head.split("content-length: ").nth(1).map_or(0, |n| n.split("\r\n").next().unwrap().parse().unwrap());
        all.push((status, b[end..end + n].to_vec()));
        b = &b[end + n..];
    }
    all
}

#[test]
fn any_split_of_a_pipeline_gives_the_same_replies() {
    async_cases(60, |mut r| async move {
        let (mut wire, mut want) = (Vec::new(), Vec::new());
        let n = 1 + r.below(4);
        for i in 0..n {
            let data = body(&mut r);
            let path = r.pick(&["/whole", "/stream-it"]);
            let close = if i + 1 == n { "Connection: close\r\n" } else { "" };
            if r.one_in(2) {
                wire.extend_from_slice(format!("PUT {path} HTTP/1.1\r\nHost: x\r\n{close}Transfer-Encoding: Chunked\r\n\r\n").as_bytes());
                let sent = chunked(&mut r, &data);
                wire.extend_from_slice(&sent);
            } else {
                wire.extend_from_slice(format!("PUT {path} HTTP/1.1\r\nHost: x\r\n{close}Content-Length: {}\r\n\r\n", data.len()).as_bytes());
                wire.extend_from_slice(&data);
            }
            want.push((200, [format!("PUT|{path}|").as_bytes(), &data].concat()));
        }
        let client = connect(Limits::default());
        let mut from = 0;
        for to in cuts(&mut r, wire.len()).into_iter().chain([wire.len()]) { client.write(&wire[from..to], &[]).await.unwrap(); settle().await; from = to; }
        assert_eq!(answers(&read_all(&client).await), want);
    });
}

async fn ask(wire: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let client = connect(quick());
    client.write(wire, &[]).await.unwrap();
    answers(&read_all(&client).await)
}
const NEXT: &[u8] = b"GET /next HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";

#[test]
fn an_unfinished_body_is_never_read_as_a_request() {
    block_on(|| async {
        for path in ["/early", "/some"] {
            for framing in ["Content-Length: 5000", "Transfer-Encoding: chunked"] {
                let wire = [format!("PUT {path} HTTP/1.1\r\nHost: x\r\n{framing}\r\n\r\n5\r\nabcde\r\n").as_bytes(), NEXT, NEXT].concat();
                assert_eq!(ask(&wire).await.len(), 1, "{path} {framing}");
            }
        }
        // Read to its end, the same connection goes on.
        let wire = [&b"PUT /x HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabcde\r\n0\r\n\r\n"[..], NEXT].concat();
        assert_eq!(ask(&wire).await, [(200, b"PUT|/x|abcde".to_vec()), (200, b"GET|/next|".to_vec())]);
    });
}

#[test]
fn broken_and_oversized_bodies() {
    block_on(|| async {
        let send = async |framing: &str, body: &str| ask([format!("PUT /x HTTP/1.1\r\nHost: x\r\n{framing}\r\n\r\n{body}").as_bytes(), NEXT].concat().as_slice()).await.iter().map(|a| a.0).collect::<Vec<_>>();
        for (framing, body, status) in [
            ("Content-Length: 2097153", "", 413), ("Transfer-Encoding: chunked", "200001\r\n", 413), ("Transfer-Encoding: chunked", "2\r\nabc", 400),
            ("Transfer-Encoding: chunked\r\nContent-Length: 5", "0\r\n\r\n", 400), ("Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked", "0\r\n\r\n", 400),
            ("Transfer-Encoding: gzip, chunked", "0\r\n\r\n", 400), ("Transfer-Encoding: identity", "", 400), ("Transfer-Encoding:", "", 400), ("Transfer-Encoding: chunked;q=1", "0\r\n\r\n", 400),
        ] { assert_eq!(send(framing, body).await, [status], "{framing} {body}"); }
        let old = ask(b"PUT /x HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").await;
        assert_eq!(old[0].0, 400);
    });
}

#[test]
fn stalled_cut_off_and_slow_bodies_end() {
    block_on(|| async {
        for path in ["/x", "/whole"] {
            let begun = Instant::now();
            let got = ask(format!("PUT {path} HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nabc").as_bytes()).await;
            assert_eq!(got[0].0, 408);
            assert!(begun.elapsed() < Duration::from_millis(900));
        }
        let client = connect(quick());
        client.write(b"PUT /x HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nabc", &[]).await.unwrap();
        // SAFETY: the client still owns this descriptor.
        unsafe { sys::shutdown(client.fd(), sys::SHUT_WR) };
        assert_eq!(answers(&read_all(&client).await)[0].0, 400);
        // Fast enough, though it takes longer than one window, and longer than `request_time`.
        let client = connect(quick());
        client.write(b"PUT /x HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 1200\r\n\r\n", &[]).await.unwrap();
        for _ in 0..12 { rt::sleep(Duration::from_millis(30)).await; client.write(&[b'a'; 100], &[]).await.unwrap(); }
        assert_eq!(answers(&read_all(&client).await)[0].0, 200);
        assert_eq!(rt::local_transfers(rt::Transfer::Upload), 0);
    });
}

#[test]
fn a_dropped_read_loses_nothing() {
    block_on(|| async {
        let client = connect(quick());
        client.write(b"PUT /drop HTTP/1.1\r\nHost: x\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n", &[]).await.unwrap();
        settle().await;
        settle().await;
        client.write(b"3\r\nabc\r\n0\r\n\r\n", &[]).await.unwrap();
        assert_eq!(answers(&read_all(&client).await), [(200, b"PUT|/drop|abc".to_vec())]);
    });
}

#[test]
fn continue_is_said_only_when_the_handler_reads() {
    block_on(|| async {
        let head = |path: &str| format!("PUT {path} HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nConnection: close\r\nContent-Length: 3\r\n\r\n");
        assert_eq!(ask(head("/early").as_bytes()).await, [(403, b"PUT|/early|".to_vec())]);
        let client = connect(quick());
        client.write(head("/x").as_bytes(), &[]).await.unwrap();
        let mut b = Vec::new();
        client.read(&mut b, 1).await.unwrap();
        assert_eq!(b, b"HTTP/1.1 100 Continue\r\n\r\n");
        client.write(b"abc", &[]).await.unwrap();
        assert_eq!(answers(&read_all(&client).await), [(200, b"PUT|/x|abc".to_vec())]);
        assert_eq!(ask(format!("{}abc", head("/x")).as_bytes()).await.len(), 1, "the body came along");
    });
}

#[test]
fn uploads_at_once_are_limited_and_slots_come_back() {
    block_on(|| async {
        let half = b"PUT /x HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nabc";
        let two = [connect(Limits::default()), connect(Limits::default())];
        for c in &two { c.write(half, &[]).await.unwrap(); }
        settle().await;
        assert_eq!(rt::local_transfers(rt::Transfer::Upload), 2);
        assert_eq!(ask(half).await[0].0, 503);
        assert_eq!(ask(&[b"PUT /whole HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n", NEXT].concat()).await.len(), 2, "others go on");
        drop(two);
        settle().await;
        assert_eq!(rt::local_transfers(rt::Transfer::Upload), 0);
    });
}

#[test]
fn handing_off_upload_bytes_keeps_the_charge_on_the_loop() {
    block_on(|| async {
        let mut body = Collected { bytes: vec![1; 16 << 10], _held: Held::default() };
        memory::limit(body.len());
        assert!(body._held.set(body.len()));
        let original = body.as_ptr() as usize;
        let bytes = body.take_bytes();
        assert_eq!(bytes.as_ptr() as usize, original);
        assert!(body.is_empty());
        assert!(!Held::default().set(bytes.len()));
        let n = rt::blocking(move || bytes.len()).await.unwrap();
        drop(body);
        assert!(Held::default().set(n));
    });
}

#[test]
fn bodies_taken_whole_share_the_memory_limit() {
    block_on(|| async {
        // Too little for even one body, so room for two of the largest is what counts.
        crate::memory::limit(1000);
        let part = [&b"PUT /whole-60k HTTP/1.1\r\nHost: x\r\nContent-Length: 60000\r\n\r\n"[..], &[b'x'; 50_000]].concat();
        let two = [connect(Limits::default()), connect(Limits::default())];
        for c in &two { c.write(&part, &[]).await.unwrap(); }
        settle().await;
        assert_eq!(ask(&part).await[0].0, 503);
        let first = &two[0];
        first.write(&[b'x'; 10_000], &[]).await.unwrap();
        let mut b = Vec::new();
        while b.len() < 60_000 { assert!(first.read(&mut b, 5).await.unwrap() > 0); }
        assert!(b.starts_with(b"HTTP/1.1 200 "));
    });
}

#[test]
fn sized_streams_keep_the_connection_only_when_whole() {
    block_on(|| async {
        let get = |path: &str| [format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(), NEXT].concat();
        assert_eq!(ask(&get("/stream")).await, [(200, b"abcdef".to_vec()), (200, b"GET|/next|".to_vec())]);
        let client = connect(quick());
        client.write(&get("/long"), &[]).await.unwrap();
        let b = read_all(&client).await;
        assert!(b.ends_with(b"content-length: 3\r\n\r\nab"), "{:?}", String::from_utf8_lossy(&b));
        let client = connect(quick());
        client.write(&[&b"HEAD /stream HTTP/1.1\r\nHost: x\r\n\r\n"[..], NEXT].concat(), &[]).await.unwrap();
        let b = String::from_utf8(read_all(&client).await).unwrap();
        assert!(b.contains("content-length: 6\r\n\r\nHTTP/1.1 200"), "{b}");
    });
}

/// The service end of a relay: takes at most `most` bytes, then says `answer`.
async fn service(io: Io, most: usize, answer: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    while b.len() < most && !b.ends_with(b"0\r\n\r\n") && matches!(io.read(&mut b, 5).await, Ok(1..)) {}
    let _ = io.write(answer, &[]).await;
    b
}
thread_local!(static SERVICE: Cell<Option<Io>> = const { Cell::new(None) });
async fn through(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let io = SERVICE.take().unwrap();
    let head = format!("PUT {} HTTP/1.1\r\nhost: s\r\n", r.path);
    match relay(io, head.as_bytes(), &mut c.upload).await {
        Ok(back) => Reply { status: back.status, body: Out::Stream(hand_back(c, back)), ..text(200) },
        Err(_) => text(c.upload.error().map_or(502, |e| status(&e))),
    }
}
/// What the client got, and what the service got.
async fn relayed(request: &[u8], most: usize, answer: &'static [u8]) -> (Vec<u8>, Vec<u8>) {
    let (server, client) = pair();
    http::attach(server, move |fd, b, last| super::request(fd, b, last, quick(), |_| Take::Stream(u64::MAX), &through));
    let (ours, theirs) = pair();
    SERVICE.set(Some(ours));
    let got = std::rc::Rc::new(std::cell::RefCell::new(None));
    let set = got.clone();
    rt::spawn(async move { let b = service(theirs, most, answer).await; *set.borrow_mut() = Some(b); });
    // One task for both directions, because a socket remembers one waiting task.
    let back = {
        let (mut write, mut read) = (Some(Box::pin(client.write(request, &[]))), pin!(read_all(&client)));
        poll_fn(|cx| {
            if write.as_mut().is_some_and(|w| w.as_mut().poll(cx).is_ready()) { write = None }
            read.as_mut().poll(cx)
        }).await
    };
    drop(client);
    settle().await;
    (back, got.take().unwrap_or_default())
}

#[test]
fn relays_an_upload_and_its_answer() {
    const OK: &[u8] = b"HTTP/1.1 201 x\r\nContent-Length: 4\r\n\r\nmade";
    block_on(|| async {
        let (back, got) = relayed(b"PUT /k HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 5\r\n\r\nhello", 50, OK).await;
        assert_eq!(got, b"PUT /k HTTP/1.1\r\nhost: s\r\ncontent-length: 5\r\n\r\nhello");
        assert_eq!(answers(&back), [(201, b"made".to_vec())]);
        let (back, got) = relayed(b"PUT /k HTTP/1.1\r\nHost: x\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n1;x\r\nh\r\n4\r\nello\r\n0\r\n\r\n", 999, OK).await;
        assert_eq!(got, b"PUT /k HTTP/1.1\r\nhost: s\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n");
        assert_eq!(answers(&back)[0].0, 201);
        // The service says no and closes while megabytes are still coming.
        let big = [&b"PUT /k HTTP/1.1\r\nHost: x\r\nContent-Length: 8000000\r\n\r\n"[..], &vec![b'x'; 8_000_000]].concat();
        let (back, _) = relayed(&big, 1000, b"HTTP/1.1 403 x\r\nContent-Length: 2\r\n\r\nno").await;
        assert_eq!(answers(&back), [(403, b"no".to_vec())]);
        // The service dies, or the client does.
        let (back, _) = relayed(&big, 1000, b"").await;
        assert_eq!(answers(&back)[0].0, 502);
        let (back, got) = relayed(b"PUT /k HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\nzz", 999, OK).await;
        assert_eq!(answers(&back)[0].0, 400);
        assert!(got.starts_with(b"PUT /k") && !got.ends_with(b"0\r\n\r\n"), "the service must see that the body is unfinished");
    });
}

/// A client that has sent all but the last byte and waits, and a service that has read all of that. `answer` is what it says,
/// `stay` whether it then keeps the connection. What the client gets.
async fn unfinished(answer: &'static [u8], stay: bool) -> Vec<(u16, Vec<u8>)> {
    let (server, client) = pair();
    http::attach(server, move |fd, b, last| super::request(fd, b, last, quick(), |_| Take::Stream(u64::MAX), &through));
    let (ours, theirs) = pair();
    SERVICE.set(Some(ours));
    rt::spawn(async move {
        let mut b = Vec::new();
        while !b.ends_with(b"hell") { assert!(theirs.read(&mut b, 5).await.unwrap() > 0); }
        theirs.write(answer, &[]).await.unwrap();
        if stay { let _ = theirs.read(&mut b, 5).await; }
    });
    client.write(b"PUT /k HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nhell", &[]).await.unwrap();
    answers(&read_all(&client).await)
}

#[test]
fn a_relay_that_waits_for_the_client_hears_the_service() {
    block_on(|| async {
        assert_eq!(unfinished(b"", false).await[0].0, 502, "it died");
        const NO: &[u8] = b"HTTP/1.1 403 x\r\nContent-Length: 2\r\n\r\nno";
        for stay in [false, true] { assert_eq!(unfinished(NO, stay).await, [(403, b"no".to_vec())], "{stay}"); }
    });
}

#[test]
fn a_relay_that_waits_for_the_service_hears_the_client() {
    block_on(|| async {
        for request in ["PUT /k HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nhello", "GET /k HTTP/1.1\r\nHost: x\r\n\r\n"] {
            let (server, client) = pair();
            http::attach(server, move |fd, b, last| super::request(fd, b, last, quick(), |_| Take::Stream(u64::MAX), &through));
            let (ours, theirs) = pair();
            SERVICE.set(Some(ours));
            client.write(request.as_bytes(), &[]).await.unwrap();
            settle().await;
            let mut b = Vec::new();
            assert!(theirs.read(&mut b, 1).await.unwrap() > 0);
            while theirs.peek().is_ok() { theirs.read(&mut b, 1).await.unwrap(); }
            drop(client);
            // Nobody waits for the answer any more, so the service is let go.
            assert_eq!(theirs.read(&mut b, 1).await.ok(), Some(0), "{request}");
        }
    });
}

#[test]
fn requests_without_a_body_take_no_buffer_for_one() {
    block_on(|| async {
        // Every way to have no body, before and after one that has: the replies stay in step.
        let empty = ["", "Content-Length: 0\r\n", "Expect: 100-continue\r\nContent-Length: 0\r\n"];
        for framing in empty {
            let get = format!("GET /whole HTTP/1.1\r\nHost: x\r\n{framing}\r\n");
            let zero = "PUT /whole HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
            let wire = [get.as_bytes(), b"PUT /whole HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabc", get.as_bytes(), zero.as_bytes(), NEXT].concat();
            let want: Vec<(u16, Vec<u8>)> = ["GET|/whole|", "PUT|/whole|abc", "GET|/whole|", "PUT|/whole|", "GET|/next|"].iter().map(|b| (200, b.as_bytes().to_vec())).collect();
            assert_eq!(ask(&wire).await, want);
            for at in 0..wire.len() {
                let client = connect(Limits::default());
                client.write(&wire[..at], &[]).await.unwrap();
                settle().await;
                client.write(&wire[at..], &[]).await.unwrap();
                assert_eq!(answers(&read_all(&client).await), want, "{framing:?} cut at {at}");
            }
        }
    });
}

#[test]
fn a_complete_body_releases_its_slot_before_the_handler_returns() {
    block_on(|| async {
        async fn hold(r: &Req<'_>, c: &mut Ctx) -> Reply {
            if r.path == "/hold" {
                assert_eq!(c.upload.next().await.unwrap(), Some(&b"x"[..]));
                if r.header("transfer-encoding").is_some() {
                    assert!(c.upload.next().await.unwrap().is_none());
                }
                c.while_connected(std::future::pending::<()>()).await;
            } else {
                assert_eq!(&*c.upload.collect(1).await.unwrap(), b"y");
            }
            text(200)
        }
        for (head, end) in [("Content-Length: 1", "x"), ("Transfer-Encoding: chunked", "1\r\nx\r\n0\r\n\r\n")] {
            let (server, first) = pair();
            let limits = Limits { at_once: 1, ..quick() };
            http::attach(server, move |fd, b, last| request(fd, b, last, limits, take, &hold));
            first.write(format!("PUT /hold HTTP/1.1\r\nHost: x\r\n{head}\r\n\r\n{end}").as_bytes(), &[]).await.unwrap();
            settle().await;
            let (server, next) = pair();
            http::attach(server, move |fd, b, last| request(fd, b, last, limits, take, &hold));
            next.write(b"PUT /next HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 1\r\n\r\ny", &[]).await.unwrap();
            assert_eq!(answers(&read_all(&next).await), [(200, Vec::new())]);
            drop(first);
            settle().await;
        }
    });
}
