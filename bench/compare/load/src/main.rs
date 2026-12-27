#[path = "../../../load/src/drive.rs"]
#[allow(clippy::too_many_arguments, reason = "Keep the shared benchmark loop identical to the measured versions")]
mod drive;
use std::{io::{Read, Write}, net::TcpStream, time::{Duration, Instant}};
// load <addr> <path> <conns> <secs> | load <addr> hold <conns> <secs> | load <addr> count <path> <n>
fn one(s: &mut TcpStream, req: &[u8], buf: &mut Vec<u8>) -> u16 {
    s.write_all(req).unwrap(); buf.clear(); let mut t = [0u8; 65536];
    loop {
        let n = s.read(&mut t).unwrap(); assert!(n > 0, "closed"); buf.extend_from_slice(&t[..n]);
        if let Some(h) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&buf[..h]).unwrap().to_ascii_lowercase();
            let cl: usize = head.split("content-length: ").nth(1).unwrap().split("\r\n").next().unwrap().parse().unwrap();
            while buf.len() < h + 4 + cl { let n = s.read(&mut t).unwrap(); assert!(n > 0); buf.extend_from_slice(&t[..n]); }
            return head[9..12].parse().unwrap();
        }
    }
}
fn req(p: &str) -> Vec<u8> { if let Some(p) = p.strip_prefix("POST:") { let b = "{\"title\":\"load\",\"body\":\"hello\"}"; format!("POST {p} HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{b}", b.len()) } else { format!("GET {p} HTTP/1.1\r\nhost: x\r\naccept-encoding: gzip, br\r\n\r\n") }.into_bytes() }
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a[1] == "drive" { return drive::main(&a) }
    if a[1] == "hold" { let r = req("/healthz"); let mut b = vec![]; let v: Vec<_> = (0..a[2].parse().unwrap()).map(|_| { let mut s = TcpStream::connect(&a[0]).unwrap(); one(&mut s, &r, &mut b); s }).collect(); println!("held {}", v.len()); std::thread::sleep(Duration::from_secs(a[3].parse().unwrap())); return }
    if a[1] == "count" { let mut s = TcpStream::connect(&a[0]).unwrap(); let (r, d) = (req(&a[2]), req("/debug/allocs")); let mut b = vec![]; let n: u64 = a[3].parse().unwrap();
        for _ in 0..200 { assert_eq!(one(&mut s, &r, &mut b), 200); }
        let mut get = |s: &mut TcpStream| { assert_eq!(one(s, &d, &mut b), 200); String::from_utf8_lossy(&b).split("\r\n\r\n").nth(1).unwrap().trim().parse::<u64>().unwrap() };
        get(&mut s); get(&mut s); let x0 = get(&mut s); let x1 = get(&mut s); let mut bb = vec![]; for _ in 0..n { assert_eq!(one(&mut s, &r, &mut bb), 200); } let x2 = get(&mut s);
        let total = x2 - x1 - (x1 - x0);
        println!("allocs/request {} = {:.2} ({total} allocations across {n} reads)", a[2], total as f64 / n as f64); return }
    let secs: u64 = a[3].parse().unwrap(); let end = Instant::now() + Duration::from_secs(secs);
    let hs: Vec<_> = (0..a[2].parse().unwrap()).map(|_| { let (ad, r) = (a[0].clone(), req(&a[1])); std::thread::spawn(move || { let mut s = TcpStream::connect(ad).unwrap(); let (mut l, mut b, mut bad) = (vec![], vec![], 0); while Instant::now() < end { let t = Instant::now(); if one(&mut s, &r, &mut b) >= 400 { bad += 1 } l.push(t.elapsed().as_micros() as u32); } (l, bad) }) }).collect();
    let (mut l, mut bad) = (vec![], 0); for h in hs { let (x, b) = h.join().unwrap(); l.extend(x); bad += b } l.sort_unstable();
    println!("{} c={} rps={} p50={}us p99={}us max={}us errors={}", a[1], a[2], l.len() as u64 / secs, l[l.len() / 2], l[l.len() * 99 / 100], l[l.len() - 1], bad);
}
