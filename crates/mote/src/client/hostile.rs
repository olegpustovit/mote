//! Upstream replies cut, split, mutated and contradictory, checked against a small strict model.
use super::*;
use crate::fuzz::{Rng, async_cases, block_on};
use std::{cell::Cell, rc::Rc};

/// Hands out the reply in the given pieces, then the end of the stream.
struct Script { pieces: std::vec::IntoIter<Vec<u8>>, largest: Rc<Cell<usize>> }
impl Wire for Script {
    async fn read(&mut self, b: &mut Vec<u8>, _: u32) -> io::Result<usize> {
        let Some(p) = self.pieces.next() else { return Ok(0) };
        b.extend_from_slice(&p);
        self.largest.set(self.largest.get().max(b.len()));
        Ok(p.len())
    }
    async fn write(&mut self, _: &[u8]) -> io::Result<()> { Ok(()) }
}
/// Status and body, the error if any, and the most the client ever buffered.
async fn fetch(req: &[u8], pieces: Vec<Vec<u8>>) -> (io::Result<(u16, Vec<u8>)>, usize) {
    let largest = Rc::new(Cell::new(0));
    let w = Script { pieces: pieces.into_iter(), largest: largest.clone() };
    let run = async {
        let mut r = send(w, req).await?;
        let mut body = Vec::new();
        let kept = r.header("x-a").map(str::to_owned);
        while let Some(b) = r.next().await? { assert!(!b.is_empty()); body.extend_from_slice(b); }
        assert_eq!(r.header("X-A"), kept.as_deref(), "the head changed while the body was read");
        assert!(r.next().await?.is_none());
        Ok((r.status, body))
    };
    (run.await, largest.get())
}
async fn get(wire: &str) -> io::Result<(u16, Vec<u8>)> { fetch(b"GET / HTTP/1.1\r\n\r\n", vec![wire.into()]).await.0 }

#[test]
fn interim_and_bodiless_replies() {
    block_on(|| async {
        assert_eq!(get("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 x\r\nLink: a\r\n\r\nHTTP/1.1 200 x\r\nContent-Length: 2\r\n\r\nok").await.unwrap(), (200, b"ok".to_vec()));
        for wire in ["HTTP/1.1 204 x\r\n\r\njunk", "HTTP/1.1 304 x\r\nContent-Length: 9\r\n\r\n"] { assert_eq!(get(wire).await.unwrap().1, b"", "{wire}"); }
        assert_eq!(fetch(b"HEAD / HTTP/1.1\r\n\r\n", vec![b"HTTP/1.1 200 x\r\nContent-Length: 9\r\n\r\n".to_vec()]).await.0.unwrap(), (200, vec![]));
        let endless = "HTTP/1.1 100 x\r\n\r\n".repeat(HEAD / 8);
        assert!(get(&endless).await.is_err());
    });
}

#[test]
fn a_reply_may_be_as_long_as_the_limit_and_no_longer() {
    block_on(|| async {
        for head in ["Content-Length: 6\r\n\r\nabcdef", "Transfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n2\r\nef\r\n0\r\n\r\n", "\r\nabcdef"] {
            for (limit, want) in [(6, Ok(6)), (5, Err(io::ErrorKind::FileTooLarge)), (0, Err(io::ErrorKind::FileTooLarge))] {
                let pieces = format!("HTTP/1.1 200 x\r\n{head}").as_bytes().chunks(3).map(<[u8]>::to_vec).collect::<Vec<_>>();
                let mut r = send(Script { pieces: pieces.into_iter(), largest: Rc::default() }, b"GET").await.unwrap().limit(limit);
                let mut got = 0;
                let end = loop { match r.next().await { Ok(Some(b)) => got += b.len(), Ok(None) => break Ok(got), Err(e) => break Err(e.kind()) } };
                assert_eq!(end, want, "{head:?}");
                assert!(got as u64 <= limit && !(head.starts_with("Content-Length") && want.is_err() && got > 0));
            }
        }
    });
}

/// Each piece comes well within the time for one read.
#[test]
fn a_trickled_reply_ends_with_the_time_for_the_call() {
    struct Trickle(bool);
    impl Wire for Trickle {
        async fn read(&mut self, b: &mut Vec<u8>, _: u32) -> io::Result<usize> {
            if self.0 { rt::sleep(std::time::Duration::from_millis(1)).await; b.push(b'x'); return Ok(1) }
            self.0 = true;
            b.extend_from_slice(b"HTTP/1.1 200 x\r\n\r\n");
            Ok(18)
        }
        async fn write(&mut self, _: &[u8]) -> io::Result<()> { Ok(()) }
    }
    block_on(|| async {
        let call = async { let mut r = send(Trickle(false), b"GET").await?; while r.next().await?.is_some() {} io::Result::Ok(()) };
        assert_eq!(rt::timeout(std::time::Duration::from_millis(50), call).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(rt::timeout(std::time::Duration::from_secs(9), async { 7 }).await.unwrap(), 7);
    });
}

#[test]
fn a_smaller_head_limit_includes_interim_replies_but_not_the_body() {
    block_on(|| async {
        let interim = "HTTP/1.1 103 Early Hints\r\n\r\n";
        let head = "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n";
        let send_at = |wire: String, limit| send_with_head_limit(Script { pieces: vec![wire.into_bytes()].into_iter(), largest: Rc::default() }, b"GET", limit);
        let large = format!("HTTP/1.1 200 OK\r\nX-Large: {}\r\nContent-Length: 0\r\n\r\n", "a".repeat(40 << 10));
        assert_eq!(get(&large).await.unwrap().0, 200);
        assert!(send_at(large, 32 << 10).await.is_err());
        let len = interim.len() + head.len();
        assert!(send_at(format!("{interim}{head}x"), len - 1).await.is_err());
        let mut r = send_at(format!("{interim}{head}x"), len).await.unwrap();
        assert_eq!(r.next().await.unwrap(), Some(b"x".as_slice()));
    });
}

#[test]
fn headers_of_the_final_reply() {
    block_on(|| async {
        let wire = "HTTP/1.1 103 x\r\nLink: early\r\nX-Early: 1\r\n\r\nHTTP/1.1 200 link: status\r\nLinks: no\r\nLINK:\t late \r\nlink: second\r\nX-Bin: \u{fffd}\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nLink: \r\n0\r\nX-Trailer: 1\r\n\r\n";
        for size in [1, 7, wire.len()] {
            let pieces: Vec<Vec<u8>> = wire.as_bytes().chunks(size).map(<[u8]>::to_vec).collect();
            let mut r = send(Script { pieces: pieces.into_iter(), largest: Rc::default() }, b"GET").await.unwrap();
            loop {
                assert_eq!((r.header("link"), r.header("Transfer-Encoding")), (Some("late"), Some("chunked")));
                for absent in ["x-early", "x-trailer", "HTTP/1.1 200 link", ""] { assert_eq!(r.header(absent), None, "{absent}"); }
                if r.next().await.unwrap().is_none() { break }
            }
        }
    });
}

#[test]
fn refuses_broken_chunks() {
    block_on(|| async {
        const H: &str = "HTTP/1.1 200 x\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert_eq!(get(&format!("{H}2;a=b\r\nok\r\n0003 \r\nabc\r\n0\r\nT: x\r\n\r\n")).await.unwrap().1, b"okabc");
        for body in ["2\r\nok3\r\nabc\r\n0\r\n\r\n", "\r\n2\r\nok\r\n0\r\n\r\n", "+2\r\nok\r\n0\r\n\r\n", "2\r\nokXX0\r\n\r\n", "\r\n", "-1\r\n", "g\r\n", "11111111111111111\r\n", "2\r\nok\r\n", "2\nok\r\n0\r\n\r\n"] {
            assert!(get(&format!("{H}{body}")).await.is_err(), "{body:?}");
        }
        assert!(get(&format!("{}0\r\n\r\n", H.replace("1.1", "1.0"))).await.is_err());
    });
}

/// A server that always stops inside a size line must not make the buffer grow.
#[test]
fn a_long_chunked_stream_needs_little_memory() {
    block_on(|| async {
        let mut pieces = vec![b"HTTP/1.1 200 x\r\nTransfer-Encoding: chunked\r\n\r\n1".to_vec()];
        for _ in 0..2000 { pieces.push([b"00\r\n", &[b'x'; 256][..], b"\r\n1"].concat()); }
        pieces.push(b"\r\nx\r\n0\r\n\r\n".to_vec());
        let (got, largest) = fetch(b"GET", pieces).await;
        assert_eq!(got.unwrap().1.len(), 2000 * 256 + 1);
        assert!(largest < 2048, "buffered {largest} bytes");
    });
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Frame { Length, Chunked, Eof }
fn reply(r: &mut Rng) -> (Vec<u8>, Vec<u8>, Frame) {
    let n = r.pick(&[0, 1, 50, 9000]); let n = r.below(n + 1);
    let body: Vec<u8> = (0..n).map(|_| r.pick(b"\r\n0123456789abcdef;x \xff")).collect();
    let frame = r.pick(&[Frame::Length, Frame::Chunked, Frame::Eof]);
    let mut w = Vec::new();
    for _ in 0..r.below(3) / 2 { w.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n"); }
    w.extend_from_slice(b"HTTP/1.1 200 OK\r\nX-A: b\r\n");
    match frame {
        Frame::Length => w.extend_from_slice(format!("Content-Length: {n}\r\n\r\n").as_bytes()),
        Frame::Eof => w.extend_from_slice(b"\r\n"),
        Frame::Chunked => w.extend_from_slice(b"transfer-encoding: Chunked\r\n\r\n"),
    }
    if frame == Frame::Chunked {
        let mut at = 0;
        while at < n {
            let k = 1 + r.below((n - at).min(3000));
            w.extend_from_slice(if r.one_in(2) { format!("{k:x}\r\n") } else { format!("0{k:X};e=\"1\"\r\n") }.as_bytes());
            w.extend_from_slice(&body[at..at + k]); w.extend_from_slice(b"\r\n");
            at += k;
        }
        w.extend_from_slice(b"0\r\n\r\n");
    } else { w.extend_from_slice(&body); }
    (w, body, frame)
}
fn split(r: &mut Rng, wire: &[u8]) -> Vec<Vec<u8>> {
    let mut cuts: Vec<usize> = if wire.len() < 700 && r.one_in(3) { (0..=wire.len()).collect() } else { (0..r.below(20)).map(|_| r.below(wire.len() + 1)).collect() };
    cuts.extend([0, wire.len()]); cuts.sort_unstable(); cuts.dedup();
    cuts.windows(2).map(|w| wire[w[0]..w[1]].to_vec()).collect()
}

#[test]
fn any_split_reads_the_same_and_any_cut_is_noticed() {
    async_cases(400, |mut r| async move {
        let (wire, body, frame) = reply(&mut r);
        let (got, _) = fetch(b"GET", split(&mut r, &wire)).await;
        assert_eq!(got.unwrap(), (200, body.clone()));
        let cut = r.below(wire.len());
        let (got, _) = fetch(b"GET", split(&mut r, &wire[..cut])).await;
        match got {
            Err(_) => {}
            // Without framing the end of the connection is the end of the body.
            Ok((_, b)) if frame == Frame::Eof => assert!(body.starts_with(&b)),
            // Only the empty line after the last chunk may be missing.
            Ok((_, b)) => assert!(b == body && (frame == Frame::Chunked && cut + 2 >= wire.len() || body.is_empty()), "cut at {cut} of {}", wire.len()),
        }
    });
}

#[test]
fn mutated_replies_read_the_same_however_they_arrive() {
    async_cases(1500, |mut r| async move {
        let (mut wire, _, _) = reply(&mut r);
        r.mutate(&mut wire, b"\r\n\r\n0123456789abcdefF:; \t,+-");
        if wire.is_empty() { return }
        let (whole, _) = fetch(b"GET", vec![wire.clone()]).await;
        let (parts, _) = fetch(b"GET", split(&mut r, &wire)).await;
        match (whole, parts) {
            (Ok(a), Ok(b)) => assert_eq!(a, b),
            (Err(a), Err(b)) => assert_eq!(a.kind(), b.kind()),
            (a, b) => panic!("{a:?} at once but {b:?} in pieces"),
        }
    });
}
