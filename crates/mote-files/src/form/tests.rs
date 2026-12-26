use super::*;
use crate::testing::{ask, serve};
use mote::http::{Body, Ctx, Reply};

type Got = Vec<(String, Option<String>, Option<String>, Vec<u8>)>;
/// Feeds the pieces the way `Form` does.
fn parse(boundary: &str, wire: &[u8], cuts: &[usize], limits: Limits) -> Option<Got> {
    let (mut p, mut all, mut from) = (Parser::new(boundary, limits), Got::new(), 0);
    let mut cuts = cuts.iter().copied().chain([wire.len()]);
    loop {
        match p.pull().ok()? {
            Step::Data(a, b) => { assert!(a < b); let d = p.buf[a..b].to_vec(); all.last_mut().unwrap().3.extend(d) }
            Step::DataEnd => {}
            Step::Part(part) => all.push((part.name, part.file_name, part.ctype, vec![])),
            Step::End => return Some(all),
            Step::More => {
                p.compact();
                assert!(p.buf.len() <= limits.head + 4 + 2, "held back {}", p.buf.len());
                let to = cuts.next()?;
                p.buf.extend_from_slice(&wire[from..to]);
                from = to;
            }
        }
    }
}
fn whole(wire: &str) -> Option<Got> { parse("b", wire.as_bytes(), &[], Limits::default()) }

const BROWSER: &str = "------x\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nHi\r\n------x\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a %22b%22;é.txt\"\r\nContent-Type: text/plain\r\n\r\n\r\n------\r\n----x\r\n\r\n\r\n------x\r\nContent-Disposition: form-data; name=\"none\"; filename=\"\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n------x--\r\n";
fn browser() -> Got {
    vec![("title".into(), None, None, b"Hi".to_vec()), ("f".into(), Some("a \"b\";é.txt".into()), Some("text/plain".into()), b"\r\n------\r\n----x\r\n\r\n".to_vec()), ("none".into(), Some(String::new()), Some("application/octet-stream".into()), vec![])]
}

/// Every pair whose first split has the parity of `first`: half of them, so that a case stays well
/// inside its two seconds on a busy machine.
fn split_in_pairs(first: usize) {
    let wire = BROWSER.as_bytes();
    for a in (first..=wire.len()).step_by(2) { for b in a..=wire.len() { assert!(parse("----x", wire, &[a, b], Limits::default()) == Some(browser()), "{a} {b}"); } }
}

#[test]
fn split_at_every_pair_of_bytes_from_an_even_one() {
    split_in_pairs(0);
}

#[test]
fn split_at_every_pair_of_bytes_from_an_odd_one() {
    split_in_pairs(1);
}

#[test]
fn split_everywhere_at_once_and_cut_short() {
    let wire = BROWSER.as_bytes();
    let each: Vec<usize> = (0..wire.len()).collect();
    assert_eq!(parse("----x", wire, &each, Limits::default()), Some(browser()));
    for end in 0..wire.len() - 2 { assert_eq!(parse("----x", &wire[..end], &[], Limits::default()), None, "cut at {end}"); }
}

#[test]
fn boundaries() {
    for (ctype, want) in [
        ("multipart/form-data; boundary=abc", Some("abc")), ("Multipart/Form-Data; charset=utf-8; Boundary=\"a b:c\"", Some("a b:c")), ("multipart/form-data;boundary=----WebKitFormBoundaryX1", Some("----WebKitFormBoundaryX1")),
        ("multipart/form-data", None), ("multipart/form-data; boundary=", None), ("multipart/form-data; boundary=\"a", None), ("multipart/form-data; boundary=a; boundary=b", None), ("multipart/mixed; boundary=a", None),
        ("multipart/form-data; boundary=a\"b", None), ("multipart/form-data; boundary=\"a \"", None), ("application/json", None),
    ] { assert_eq!(boundary(ctype), want, "{ctype}"); }
    assert_eq!(boundary(&format!("multipart/form-data; boundary={}", "x".repeat(71))), None);
}

#[test]
fn malformed_forms_are_refused() {
    let part = |head: &str| format!("--b\r\n{head}\r\n\r\nx\r\n--b--");
    assert!(whole(&part("Content-Disposition: form-data; name=a")).is_some());
    assert!(whole(&format!("preamble\r\n{}\r\nepilogue", part("Content-Disposition: form-data; name=a"))).is_some());
    for head in [
        "", "Content-Type: a/b", "Content-Disposition: form-data", "Content-Disposition: attachment; name=a", "Content-Disposition: form-data; name=\"a", "Content-Disposition: form-data; name=\"a\" x", "Content-Disposition: form-data; name=a; name=b",
        "Content-Disposition: form-data; name=a; filename=b; filename=c", "Content-Disposition: form-data; name=a\r\nContent-Disposition: form-data; name=b", "Content-Disposition: form-data; name=a\r\nContent-Transfer-Encoding: base64",
        "Content-Disposition : form-data; name=a", "Content-Disposition: form-data;\r\n name=a", "Content-Disposition: form-data; name=\"a\0\"", "Content-Disposition: form-data; name",
    ] { assert_eq!(whole(&part(head)), None, "{head:?}"); }
    for wire in ["--b--x--c\r\n", "--bx\r\n", "--b\n", "--b \r\n", "x", "", "--b\r\nContent-Disposition: form-data; name=a\r\n\r\nx--b--"] { assert!(whole(wire).is_none_or(|g| g.is_empty()), "{wire:?}"); }
}

#[test]
fn quotes_and_backslashes_in_names() {
    for (raw, want) in [("a.txt", "a.txt"), (r"C:\dir\a.txt", r"C:\dir\a.txt"), (r#"a\"b"#, "a\"b"), (r"a\\b", r"a\b"), ("a%22b%0A", "a\"b%0A"), (r"ends\", r"ends\"), ("a;name=x", "a;name=x"), ("../../x", "../../x")] {
        let got = whole(&format!("--b\r\nContent-Disposition: form-data; name=\"n\"; filename=\"{raw}\"; filename*=UTF-8''other\r\n\r\n\r\n--b--")).unwrap();
        assert_eq!(got[0].1.as_deref(), Some(want), "{raw}");
        let got = whole(&format!("--b\r\nContent-Disposition: form-data; name=\"n\"; filename=\"{raw}\"\r\n\r\n\r\n--b--")).unwrap();
        assert_eq!(got[0].1.as_deref(), Some(want), "{raw} last");
    }
}

#[test]
fn limits_hold() {
    let part = "--b\r\nContent-Disposition: form-data; name=a\r\n\r\nx\r\n";
    let limits = Limits { parts: 3, head: 60 };
    assert_eq!(parse("b", format!("{}--b--", part.repeat(3)).as_bytes(), &[], limits).unwrap().len(), 3);
    assert_eq!(parse("b", format!("{}--b--", part.repeat(4)).as_bytes(), &[], limits), None);
    let long = format!("--b\r\nContent-Disposition: form-data; name={}\r\n\r\nx\r\n--b--", "a".repeat(60));
    assert_eq!(parse("b", long.as_bytes(), &[], limits), None);
    let mut p = Parser::new("b", limits);
    p.buf.extend_from_slice(b"--b\r\nX: ");
    p.buf.resize(200, b'a');
    assert!(p.pull().is_err(), "without waiting for the end of the line");
    assert_eq!(whole(&format!("{}\r\n{part}--b--", "x".repeat(1200))), None, "a long preamble");
}

/// Random contents made of what boundaries are made of, against what was put in.
#[test]
fn random_forms_come_back_whatever_the_split() {
    let mut x = 1u64;
    let mut below = move |n: usize| { x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407); ((x >> 33) % n.max(1) as u64) as usize };
    for _ in 0..1500 {
        let boundary = ["b", "--", "-\r-", "xyxyx", "----WebKit"][below(5)].replace('\r', "+");
        let mark = format!("\r\n--{boundary}");
        let (mut wire, mut want) = (Vec::new(), Got::new());
        for i in 0..below(4) {
            let mut data = Vec::new();
            for _ in 0..below(30) {
                match below(5) { 0 => data.extend_from_slice(b"\r\n"), 1 => data.extend_from_slice(&mark.as_bytes()[..below(mark.len())]), 2 => data.push(b'\r'), 3 => data.extend_from_slice(b"--"), _ => data.push(below(256) as u8) }
            }
            if [mark.as_bytes(), b""].concat().len() <= data.len() && data.windows(mark.len()).any(|w| w == mark.as_bytes()) { continue }
            // The content and the line end after it may form a boundary together only if one starts inside.
            let joined = [&b"\r\n"[..], &data, mark.as_bytes()].concat();
            if joined.windows(mark.len()).position(|w| w == mark.as_bytes()) != Some(2 + data.len()) { continue }
            wire.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"n{i}\"\r\n\r\n").as_bytes());
            wire.extend_from_slice(&data);
            wire.extend_from_slice(b"\r\n");
            want.push((format!("n{i}"), None, None, data));
        }
        wire.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let mut cuts: Vec<usize> = (0..below(9)).map(|_| below(wire.len() + 1)).collect();
        cuts.sort_unstable();
        assert_eq!(parse(&boundary, &wire, &cuts, Limits::default()), Some(want), "{:?}", String::from_utf8_lossy(&wire));
        // Damage must give the same verdict for every split, and never a panic.
        for _ in 0..3 { let at = below(wire.len()); wire[at] = b"\r\n-b\"; "[below(7)]; }
        assert_eq!(parse(&boundary, &wire, &cuts, Limits::default()), parse(&boundary, &wire, &[], Limits::default()));
    }
}

/// Reads every part whole, in the first piece only, or not at all, as the path says.
async fn app(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let mut n = 0;
    let read = async {
        let mut form = Form::new(r, &mut c.upload, Limits::default()).ok_or(ErrorKind::Unsupported)?;
        while let Some(part) = form.next().await? {
            n += 1;
            c.out.extend_from_slice(format!("[{}|{:?}|", part.name, part.file_name).as_bytes());
            let how = r.path.as_bytes()[n];
            if how == b't' { c.out.extend_from_slice(form.text(10).await?.as_bytes()) }
            if how == b'a' { while let Some(b) = form.read().await? { c.out.extend_from_slice(b) } assert!(form.read().await?.is_none(), "stays at the end"); }
            if how == b'1' { form.read().await?; }
        }
        assert!(form.next().await?.is_none());
        io::Result::Ok(())
    };
    let status = read.await.map_or_else(|e| mote::upload::status(&e), |()| 200);
    Reply { status, ctype: "text/plain", extra: "", body: Body::Out }
}

#[test]
fn a_form_over_http_gives_every_part_whatever_was_read_of_the_one_before() {
    let at = serve(&app);
    let send = |path: &str, body: &str| {
        let next = "GET /none HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let wire = format!("POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: multipart/form-data; boundary=\"----x\"\r\nContent-Length: {}\r\n\r\n{body}{next}", body.len());
        let (head, body) = ask(at, wire.as_bytes());
        (head[9..12].to_owned(), String::from_utf8(body).unwrap())
    };
    let f = "[f|Some(\"a \\\"b\\\";é.txt\")|";
    let rest = "HTTP/1.1 500"; // the next request on the same connection, which is no form
    let (status, body) = send("/taa", BROWSER);
    assert!(status == "200" && body.starts_with(&format!("[title|None|Hi{f}\r\n------\r\n----x\r\n\r\n[none|Some(\"\")|{rest}")), "{body}");
    for how in ["/000", "/a1t", "/111", "/00a"] {
        let (status, body) = send(how, BROWSER);
        assert!(status == "200" && body.contains(f) && body.contains("[title|") && body.contains("[none|"), "{how}: {body}");
        assert!(body.contains(rest), "{how}: {body}");
    }
    assert_eq!(send("/ttt", BROWSER).0, "413", "the file is longer than text may be");
    assert_eq!(send("/aaa", &BROWSER[..BROWSER.len() - 6]).0, "400");
    assert_eq!(send("/aaa", &format!("{BROWSER}{}", "x".repeat(2000))).0, "400", "too much after the end");
}
