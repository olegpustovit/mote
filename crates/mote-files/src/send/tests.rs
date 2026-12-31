use super::*;
use crate::testing::{Temp, ask, serve};
use std::{io::{Read, Write as _}, net::TcpStream, os::unix::fs::symlink, sync::OnceLock};

#[test]
fn ranges() {
    use Part::*;
    for (header, size, want) in [
        ("bytes=0-0", 10, Of(0, 1)), ("bytes=0-", 10, Of(0, 10)), ("bytes=3-5", 10, Of(3, 3)), ("Bytes=3-99", 10, Of(3, 7)), ("bytes=-3", 10, Of(7, 3)), ("bytes=-99", 10, Of(0, 10)),
        ("bytes=9-", 10, Of(9, 1)), ("bytes=10-", 10, Beyond), ("bytes=-0", 10, Beyond), ("bytes=0-", 0, Beyond), ("bytes=-5", 0, Beyond), ("bytes=0-99999999999999999999999", 10, Of(0, 10)), ("bytes=99999999999999999999999-", 10, Beyond),
        ("bytes=5-3", 10, Whole), ("bytes=0-1,3-4", 10, Whole), ("bytes=a-b", 10, Whole), ("bytes=+1-2", 10, Whole), ("bytes=", 10, Whole), ("bytes=-", 10, Whole), ("bytes=1", 10, Whole), ("lines=0-1", 10, Whole), ("bytes 0-1", 10, Whole), ("bytes=1 -2", 10, Whole),
    ] { assert_eq!(range(header, size), want, "{header} of {size}"); }
    // Never outside the file.
    let mut x = 7u64;
    for _ in 0..20_000 {
        let mut next = |n: u64| { x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1); (x >> 33) % n };
        let (size, a, b) = (next(50), next(60), next(60));
        if let Of(from, n) = range(&format!("bytes={a}-{b}"), size) { assert!(n > 0 && from + n <= size && from == a && n <= b - a + 1); }
    }
}

#[test]
fn dates_and_names() {
    for (t, want) in [(0, "Thu, 01 Jan 1970 00:00:00 GMT"), (784_111_777, "Sun, 06 Nov 1994 08:49:37 GMT"), (951_827_696, "Tue, 29 Feb 2000 12:34:56 GMT"), (1_798_156_799, "Thu, 24 Dec 2026 23:59:59 GMT"), (-1, "Wed, 31 Dec 1969 23:59:59 GMT")] { assert_eq!(date(t).as_str(), want); }
    for (name, want) in [
        ("a b.pdf", "a b.pdf"), ("../../etc/passwd", "passwd"), ("C:\\x\\y.txt", "y.txt"), ("a\r\nSet-Cookie: x", "aSet-Cookie_ x"), ("", "file"), ("..", "file"), (".bashrc", "bashrc"), ("a/", "file"),
        ("cod\u{202e}fdp.exe", "codfdp.exe"), ("x\";filename=y", "x_;filename=y"), ("é.txt", "é.txt"),
    ] { assert_eq!(clean_name(name), want, "{name:?}"); }
    let long = clean_name(&format!("{}.tar", "é".repeat(200)));
    assert!(long.len() <= 150 && long.ends_with("é.tar"));
    assert!(clean_name(&"x".repeat(999)).len() <= 150);
    assert_eq!(attachment("a.txt"), "attachment; filename=\"a.txt\"");
    assert_eq!(attachment("naïve 1.txt"), "attachment; filename=\"na_ve 1.txt\"; filename*=UTF-8''na%C3%AFve%201.txt");
}

#[test]
fn paths() {
    let mut buf = [0; PATH];
    for bad in ["", "/a", "a/", "a//b", ".", "..", "a/../b", "%2e%2e/a", "a/%2E./b", ".env", "a/.git/x", "a%2fb", "%2fetc", "a%00", "a%", "a%2", "a%zz", "%"] { assert_eq!(decode(bad, &mut buf), None, "{bad}"); }
    for (path, want) in [("a", "a"), ("a/b.c", "a/b.c"), ("a%20b/%C3%A9", "a b/é"), ("a..b", "a..b"), ("a\\..\\b", "a\\..\\b")] { let n = decode(path, &mut buf).unwrap(); assert_eq!(CStr::from_bytes_with_nul(&buf[..n]).unwrap().to_str().unwrap(), want); }
}

static DIR: OnceLock<Dir> = OnceLock::new();
async fn app(r: &Req<'_>, c: &mut Ctx) -> Reply {
    if r.query == "forever" { c.header("Cache-Control", "public, max-age=9") }
    let show = match r.query { "inline" => Show::Inline("image/png"), "untyped" => Show::Inline(""), _ => Show::Download("ü.bin") };
    DIR.get().unwrap().reply(r, c, r.path.strip_prefix("/files/").unwrap_or(""), show).await
}

#[test]
fn files_over_http() {
    let temp = Temp::new();
    let outside = Temp::new();
    let big: Vec<u8> = (0..700_001u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
    std::fs::create_dir(temp.join("sub")).unwrap();
    std::fs::write(temp.join("big"), &big).unwrap();
    std::fs::write(temp.join("sub/small"), b"0123456789").unwrap();
    std::fs::write(temp.join("empty"), b"").unwrap();
    std::fs::write(outside.join("secret"), b"secret").unwrap();
    symlink(outside.join("secret"), temp.join("out")).unwrap();
    symlink(&outside.0, temp.join("outdir")).unwrap();
    symlink("../../../../../../etc/passwd", temp.join("sub/up")).unwrap();
    symlink("sub/small", temp.join("in")).unwrap();
    std::process::Command::new("mkfifo").arg(temp.join("pipe")).status().unwrap();
    assert!(DIR.set(Dir::open(&*temp).unwrap()).is_ok());
    let at = serve(&app);
    let get = |line: &str, more: &str| { let (h, b) = ask(at, format!("{line} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{more}\r\n").as_bytes()); (h[9..12].parse::<u16>().unwrap(), h, b) };

    for path in ["out", "outdir/secret", "sub/up", "sub", "pipe", "none", "sub/small/x", "../sub/small", "%2e%2e/x", ""] {
        assert_eq!(get(&format!("GET /files/{path}"), "").0, 404, "{path}");
    }
    assert_eq!(get("GET /files/in", "").2, b"0123456789", "a link that stays inside");
    assert_eq!(get("POST /files/big", "").0, 405);

    for (path, all) in [("big", &big[..]), ("sub/small", b"0123456789"), ("empty", b"")] {
        let (status, head, body) = get(&format!("GET /files/{path}"), "");
        assert_eq!((status, &body[..]), (200, all));
        for line in ["x-content-type-options: nosniff", "accept-ranges: bytes", "cache-control: private, no-cache", "content-type: application/octet-stream", "content-disposition: attachment; filename=\"_.bin\"; filename*=UTF-8''%C3%BC.bin", &format!("content-length: {}", all.len())] {
            assert!(head.contains(&format!("\r\n{line}\r\n")), "{line} in {head}");
        }
        assert!(!head.contains("no-store") && !head.contains("chunked"));
        let field = |name: &str| head.split(&format!("\r\n{name}: ")).nth(1).unwrap().split("\r\n").next().unwrap().to_owned();
        let (tag, date) = (field("etag"), field("last-modified"));
        let (status, h, body) = get(&format!("HEAD /files/{path}"), "Range: bytes=1-2\r\n");
        assert!(status == 200 && body.is_empty() && h.contains(&format!("content-length: {}\r\n", all.len())));
        for (more, want) in [
            (format!("If-None-Match: {tag}\r\n"), 304), (format!("If-None-Match: \"x\", W/{tag}\r\n"), 304), ("If-None-Match: *\r\n".into(), 304), (format!("If-Modified-Since: {date}\r\n"), 304),
            (format!("If-None-Match: \"x\"\r\nIf-Modified-Since: {date}\r\n"), 200), ("If-Modified-Since: Thu, 01 Jan 1970 00:00:00 GMT\r\n".into(), 200),
        ] { let (status, h, body) = get(&format!("GET /files/{path}"), &more); assert_eq!(status, want, "{more}"); assert!(want == 200 || body.is_empty() && h.contains(&tag) && !h.contains("content-length")); }
        if all.is_empty() { continue }
        let n = all.len();
        let (status, h, body) = get(&format!("GET /files/{path}"), "Range: bytes=2-5\r\n");
        assert_eq!((status, &body[..]), (206, &all[2..6]));
        assert!(h.contains(&format!("\r\ncontent-range: bytes 2-5/{n}\r\n")) && h.contains("\r\ncontent-length: 4\r\n"));
        assert_eq!(get(&format!("GET /files/{path}"), &format!("Range: bytes=3-\r\nIf-Range: {tag}\r\n")).2, &all[3..]);
        for other in ["\"x\"", &date, &format!("W/{tag}")] { assert_eq!(get(&format!("GET /files/{path}"), &format!("Range: bytes=3-\r\nIf-Range: {other}\r\n")).0, 200, "{other}"); }
        let (status, h, _) = get(&format!("GET /files/{path}"), "Range: bytes=9999999-\r\n");
        assert!(status == 416 && h.contains(&format!("content-range: bytes */{n}\r\n")));
    }
    let (_, h, _) = get("GET /files/big?forever", "");
    assert!(h.contains("Cache-Control: public, max-age=9") && !h.contains("no-cache"));
    let (_, h, _) = get("GET /files/big?inline", "");
    assert!(h.contains("content-type: image/png") && !h.contains("disposition"));
    for (path, want) in [("sub/small", &b"0123456789"[..]), ("big", big.as_slice())] {
        let (status, head, body) = get(&format!("GET /files/{path}?untyped"), "");
        assert_eq!((status, body.as_slice()), (200, want));
        assert!(!head.contains("\r\ncontent-type:"), "{head}");
    }

    // One connection, a large file in the middle, and requests sent ahead.
    let one = |path: &str, close| format!("GET /files/{path} HTTP/1.1\r\nHost: x\r\n{close}\r\n");
    let (_, all) = ask(at, [one("big", ""), one("sub/small", ""), one("big", "Connection: close\r\n")].concat().as_bytes());
    assert!(all.starts_with(&big) && all.ends_with(&big));
    assert!(String::from_utf8_lossy(&all[big.len()..big.len() + 900]).contains("\r\n\r\n0123456789HTTP/1.1 200"));

    // The old file is served to its end though a new one took its place, and one cut short ends the connection.
    let mut s = TcpStream::connect(at).unwrap();
    let huge = File::create(temp.join("huge")).unwrap();
    huge.set_len(30 << 20).unwrap();
    s.write_all(one("huge", "").as_bytes()).unwrap();
    let mut b = vec![0; 1000];
    s.read_exact(&mut b).unwrap();
    huge.set_len(1 << 20).unwrap();
    let mut rest = Vec::new();
    s.read_to_end(&mut rest).unwrap();
    assert!(rest.len() < 30 << 20);
}

/// However many small reads wait for the disk, few of them hold a buffer and work for the threads.
#[test]
fn small_reads_behind_a_slow_disk_take_turns() {
    static HERE: OnceLock<Dir> = OnceLock::new();
    async fn app(r: &Req<'_>, c: &mut Ctx) -> Reply { HERE.get().unwrap().reply(r, c, &r.path[1..], Show::Inline("text/plain")).await }
    let temp = Temp::new();
    for n in 0..50 { std::fs::write(temp.join(n.to_string()), [n; 9000]).unwrap() }
    assert!(HERE.set(Dir::open(&*temp).unwrap()).is_ok());
    let at = serve(&app);
    let busy = READ.occupy();
    let clients: Vec<_> = (0..50u8).map(|n| std::thread::spawn(move || {
        let mut s = TcpStream::connect(at).unwrap();
        s.write_all(format!("GET /{n} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
        let mut b = Vec::new();
        s.read_to_end(&mut b).unwrap();
        assert!(b.starts_with(b"HTTP/1.1 200") && b.ends_with(&[n; 9000]));
    })).collect();
    let until = |counts| while READ.counts() != counts { std::thread::sleep(Duration::from_millis(1)) };
    until((32, 18, 32));
    drop(busy);
    for c in clients { c.join().unwrap() }
    until((0, 0, 0));
}

#[test]
fn known_sharded_files_verify_size_before_sending_or_replying_not_modified() {
    static DIR: OnceLock<Dir> = OnceLock::new();
    async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
        let path = match r.path { "/mismatch" => "ab/wrong", "/missing" => "ab/missing", "/link" => "ab/link", _ => "ab/file" };
        DIR.get().unwrap().reply_known(r, c, path, Show::Inline("text/plain"), Known { size: 4, etag: "\"stable\"" }).await
    }
    let t = Temp::new();
    let other = Temp::new();
    std::fs::create_dir(t.join("ab")).unwrap();
    std::fs::write(t.join("ab/file"), b"data").unwrap();
    std::fs::write(t.join("ab/wrong"), b"oops!").unwrap();
    std::fs::write(other.join("secret"), b"oops").unwrap();
    symlink(other.join("secret"), t.join("ab/link")).unwrap();
    DIR.set(Dir::open(&*t).unwrap()).map_err(drop).unwrap();
    let at = serve(&route);
    let get = |method, path, h| ask(at, format!("{method} {path} HTTP/1.1\r\nHost: local\r\nConnection: close\r\n{h}\r\n").as_bytes());
    let (h, b) = get("GET", "/file", "Range: bytes=1-2\r\nIf-Range: \"stable\"\r\n");
    assert!(h.starts_with("HTTP/1.1 206") && h.contains("etag: \"stable\"") && !h.contains("last-modified"));
    assert_eq!(b, b"at");
    let (h, b) = get("HEAD", "/file", "");
    assert!(h.contains("content-length: 4") && b.is_empty());
    for (path, status) in [("/file", "304"), ("/missing", "404"), ("/link", "404"), ("/mismatch", "500")] {
        assert_eq!(&get("GET", path, "If-None-Match: W/\"stable\"\r\n").0[9..12], status);
    }
    let long = "a".repeat(200);
    assert_eq!(Name::new(&long).unwrap().c_str().to_bytes(), long.as_bytes());
    assert!(Name::new(&format!("{long}/../file")).is_none());
}
