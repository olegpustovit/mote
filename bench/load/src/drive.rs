//! load <addr> drive <path> <conns> <secs> [threads] [rate]: few threads with an epoll each, so that the generator costs
//! about as much as the server. With a rate the requests have fixed times, and a late one counts from its own time.
use std::{io::{ErrorKind, Read, Write}, net::TcpStream, os::fd::AsRawFd, sync::{Arc, Barrier}, time::{Duration, Instant}};

#[repr(C)]
#[cfg_attr(target_arch = "x86_64", repr(packed))]
#[derive(Clone, Copy)]
struct Event { events: u32, data: u64 }
unsafe extern "C" {
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(ep: i32, op: i32, fd: i32, e: *mut Event) -> i32;
    fn epoll_wait(ep: i32, e: *mut Event, n: i32, ms: i32) -> i32;
    fn getrusage(who: i32, to: *mut [i64; 18]) -> i32;
}
/// Processor time for this process or the calling thread.
fn cpu(who: i32) -> f64 {
    let mut u = [0i64; 18];
    // SAFETY: struct rusage is 144 bytes, and starts with two timevals.
    unsafe { getrusage(who, &mut u); }
    (u[0] + u[2]) as f64 + (u[1] + u[3]) as f64 / 1e6
}

struct Conn { s: TcpStream, got: Vec<u8>, need: usize, bad: bool, since: Instant, busy: bool, due: Instant }

fn one_thread(addr: &str, req: &[u8], n: usize, secs: f64, every: Option<Duration>, first: Duration, step: Duration, go: &Barrier) -> (Vec<u32>, u64, u64, u64, f64) {
    // SAFETY: plain syscalls on descriptors that live as long as this function.
    let ep = unsafe { epoll_create1(0) };
    let now = Instant::now();
    let mut v: Vec<Conn> = (0..n).map(|i| {
        let s = TcpStream::connect(addr).expect("connect");
        s.set_nodelay(true).unwrap(); s.set_nonblocking(true).unwrap();
        let mut e = Event { events: 1, data: i as u64 };
        // SAFETY: as above; the event outlives the call.
        assert_eq!(unsafe { epoll_ctl(ep, 1, s.as_raw_fd(), &mut e) }, 0);
        Conn { s, got: Vec::with_capacity(1 << 17), need: 0, bad: false, since: now, busy: false, due: now }
    }).collect();
    go.wait();
    let cpu0 = cpu(1);
    let begin = Instant::now();
    // The first fifth of a second does not count.
    let warm = begin + Duration::from_millis(200);
    let end = warm + Duration::from_secs_f64(secs);
    for (i, c) in v.iter_mut().enumerate() { c.due = begin + first + step * i as u32 }
    let (mut times, mut bad, mut total, mut bad_total) = (Vec::with_capacity(1 << 20), 0, 0, 0);
    let mut ev = [Event { events: 0, data: 0 }; 256];
    let mut buf = vec![0u8; 1 << 17];
    let send = |c: &mut Conn, at: Instant| {
        c.since = at; c.busy = true; c.got.clear(); c.need = 0;
        assert_eq!(c.s.write(req).expect("write"), req.len());
    };
    if every.is_none() { for c in &mut v { send(c, Instant::now()) } }
    loop {
        let now = Instant::now();
        if now >= end { break }
        if let Some(every) = every {
            for c in &mut v { if !c.busy && c.due <= now { let at = c.due; c.due += every; send(c, at) } }
        }
        // SAFETY: room for 256 events. With a rate it does not sleep, because a millisecond is too coarse.
        let k = unsafe { epoll_wait(ep, ev.as_mut_ptr(), 256, if every.is_some() { 0 } else { 100 }) };
        for e in &ev[..k.max(0) as usize] {
            let c = &mut v[e.data as usize];
            loop {
                match c.s.read(&mut buf) {
                    Ok(0) => panic!("closed"),
                    Ok(n) => { c.got.extend_from_slice(&buf[..n]); if n < buf.len() { break } }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => panic!("{e}"),
                }
            }
            if c.need == 0 && let Some(h) = c.got.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = std::str::from_utf8(&c.got[..h]).unwrap();
                let len = head.lines().find_map(|l| { let (k, v) = l.split_once(':')?; k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().unwrap()) }).expect("content-length");
                c.bad = !matches!(&head[9..10], "2");
                c.need = h + 4 + len;
            }
            if c.busy && c.need > 0 && c.got.len() >= c.need {
                let now = Instant::now();
                c.busy = false;
                total += 1;
                bad_total += u64::from(c.bad);
                if now > warm && now < end { times.push((now - c.since).as_nanos().min(u32::MAX as u128) as u32); bad += u64::from(c.bad) }
                if every.is_none() { send(c, now) }
            }
        }
    }
    (times, bad, total, bad_total, (cpu(1) - cpu0) / (secs + 0.2))
}

pub fn main(a: &[String]) {
    let (addr, req) = (a[0].clone(), super::req(&a[2]));
    let (conns, secs): (usize, f64) = (a[3].parse().unwrap(), a[4].parse().unwrap());
    let threads: usize = a.get(5).map_or(1, |v| v.parse().unwrap());
    let rate: f64 = a.get(6).map_or(0.0, |v| v.parse().unwrap());
    let go = Arc::new(Barrier::new(threads));
    let step = if rate > 0.0 { Duration::from_secs_f64(1.0 / rate) } else { Duration::ZERO };
    let before = cpu(0);
    let all: Vec<_> = (0..threads).map(|t| {
        let (addr, req, go) = (addr.clone(), req.clone(), go.clone());
        let n = conns / threads + usize::from(t < conns % threads);
        std::thread::spawn(move || one_thread(&addr, &req, n, secs, (rate > 0.0).then(|| step * conns as u32), step * t as u32, step * threads as u32, &go))
    }).collect();
    let (mut l, mut bad, mut total, mut bad_total) = (vec![], 0, 0, 0);
    let mut peak = 0.0f64;
    for t in all { let (x, b, n, bt, used) = t.join().unwrap(); l.extend(x); bad += b; total += n; bad_total += bt; peak = peak.max(used); }
    l.sort_unstable();
    let at = |p: f64| l.get(((l.len() as f64 * p) as usize).min(l.len().saturating_sub(1))).map_or(0.0, |&n| f64::from(n) / 1000.0);
    println!("{{\"path\":\"{}\",\"conns\":{conns},\"rate\":{rate},\"rps\":{:.0},\"p50_us\":{:.1},\"p99_us\":{:.1},\"p999_us\":{:.1},\"max_us\":{:.1},\"errors\":{bad},\"responses_total\":{total},\"errors_total\":{bad_total},\"generator_cpus\":{:.2},\"generator_worker_peak\":{peak:.3}}}",
        a[2], l.len() as f64 / secs, at(0.5), at(0.99), at(0.999), at(1.0), (cpu(0) - before) / (secs + 0.2));
}
