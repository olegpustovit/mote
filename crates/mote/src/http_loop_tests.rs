use super::*;
use crate::{http::{self, Body, Ctx, Reply, Req}, memory};
use std::{io::{BufRead, BufReader, Read, Write}, net::{SocketAddr, TcpStream}, sync::atomic::AtomicBool};

static SERIAL: Mutex<()> = Mutex::new(());
static ENDS: AtomicUsize = AtomicUsize::new(0);
static GROWS: AtomicUsize = AtomicUsize::new(0);
static STALLED: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);
unsafe extern "C" { fn raise(signal: i32) -> i32; }
fn signal_this_thread() {
    // SAFETY: SIGTERM is blocked by rt::run, which consumes this thread's signal through signalfd.
    unsafe { raise(15); }
}
fn on_end() { ENDS.fetch_add(1, Relaxed); }
fn on_grow() { assert_eq!(rt::running(), 1); GROWS.fetch_add(1, Relaxed); }

async fn route(req: &Req<'_>, ctx: &mut Ctx) -> Reply {
    rt::on_end(on_end);
    rt::on_end(on_end);
    let lane = local(|h| h.index).unwrap_or(0);
    let count = rt::running();
    let mut status = 200;
    let mut body = Body::Out;
    match req.path {
        "/grow" => {
            let until = Instant::now() + STALL * 2;
            while Instant::now() < until { std::hint::spin_loop() }
        }
        "/stall" => {
            STALLED.store(true, Relaxed);
            let until = Instant::now() + Duration::from_millis(500);
            while !RELEASE.load(Relaxed) && Instant::now() < until { std::hint::spin_loop() }
        }
        "/budget" => {
            let mut held = memory::Held::default();
            if held.set(10 << 20) {
                body = Body::Stream(Box::pin(async move { let _held = held; std::future::pending().await }));
            } else { status = 503 }
        }
        "/transfer" => {
            if let Some(upload) = rt::Transfer::Upload.take(1) {
                let download = rt::Transfer::Download.take(1).unwrap();
                body = Body::Stream(Box::pin(async move { let _transfers = (upload, download); std::future::pending().await }));
            } else {
                assert!(rt::Transfer::Download.take(1).is_none());
                status = 503;
            }
        }
        "/shutdown" => signal_this_thread(),
        "/loop-error" => { rt::fail_poll(); }
        _ => {}
    }
    ctx.out.extend_from_slice(format!("{lane} {count}").as_bytes());
    Reply { status, ctype: "text/plain", extra: "", body }
}

fn connect(addr: SocketAddr) -> BufReader<TcpStream> {
    let socket = TcpStream::connect(addr).unwrap();
    socket.set_read_timeout(Some(Duration::from_millis(600))).unwrap();
    socket.set_write_timeout(Some(Duration::from_millis(600))).unwrap();
    socket.set_nodelay(true).unwrap();
    BufReader::new(socket)
}
fn send(client: &mut BufReader<TcpStream>, path: &str) {
    write!(client.get_mut(), "GET {path} HTTP/1.1\r\nHost: local\r\n\r\n").unwrap();
}
fn read(client: &mut BufReader<TcpStream>) -> (u16, String) {
    let mut line = String::new();
    client.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 "), "{line:?}");
    let status = line[9..12].parse().unwrap();
    let mut len = 0;
    loop {
        line.clear();
        assert_ne!(client.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" { break }
        if let Some(size) = line.strip_prefix("content-length: ") { len = size.trim().parse().unwrap() }
    }
    let mut body = vec![0; len];
    client.read_exact(&mut body).unwrap();
    (status, String::from_utf8(body).unwrap())
}
fn get(client: &mut BufReader<TcpStream>, path: &str) -> (usize, usize) {
    send(client, path);
    let (status, b) = read(client);
    assert_eq!(status, 200);
    let (lane, count) = b.split_once(' ').unwrap();
    (lane.parse().unwrap(), count.parse().unwrap())
}
fn server(limit: usize, port: u16, max: Option<usize>) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        rt::loops(limit);
        rt::on_grow(on_grow);
        rt::on_grow(on_grow);
        memory::limit(18 << 20);
        rt::run(async move {
            let limits = http::Limits::default();
            if let Some(max) = max {
                serve_at_most(listener, move |fd, b, last| http::request(fd, b, last, limits, &route), max).await.unwrap();
            } else { http::serve_on(listener, limits, &route).await.unwrap() }
        }).unwrap();
    });
    (addr, server)
}
fn run(limit: usize) {
    let (addr, server) = server(limit, 9702 + limit as u16, None);
    let mut clients: Vec<_> = (0..12).map(|_| connect(addr)).collect();
    for c in &mut clients { assert_eq!(get(c, "/"), (0, 1)) }
    let until = Instant::now() + Duration::from_millis(500);
    let mut observed = 0;
    while observed < limit && Instant::now() < until {
        for c in &mut clients { observed = observed.max(get(c, "/grow").1); }
    }
    assert_eq!(observed, limit);
    let mut seen = 0u64;
    for c in &mut clients { seen |= 1 << get(c, "/").0; }
    for _ in 0..24 { seen |= 1 << get(&mut connect(addr), "/").0; }
    assert_eq!(seen.count_ones() as usize, limit);

    let mut budget = connect(addr);
    send(&mut budget, "/budget");
    assert_eq!(read(&mut budget).0, 200);
    for _ in 0..8 {
        let mut other = connect(addr);
        send(&mut other, "/budget");
        assert_eq!(read(&mut other).0, 503);
    }
    drop(budget);
    let mut transfer = connect(addr);
    send(&mut transfer, "/transfer");
    assert_eq!(read(&mut transfer).0, 200);
    for _ in 0..8 {
        let mut other = connect(addr);
        send(&mut other, "/transfer");
        assert_eq!(read(&mut other).0, 503);
    }
    drop(transfer);

    for _ in 0..12 {
        let mut lanes = Vec::new();
        for c in &mut clients { lanes.push(get(c, "/").0); }
        let (slow, other) = lanes.iter().enumerate().find_map(|(i, lane)| lanes[..i].iter().position(|old| old == lane).map(|j| (i, j))).unwrap();
        let owner = lanes[slow];
        let mut slow = clients.remove(slow);
        let old = &mut clients[other];
        RELEASE.store(false, Relaxed);
        STALLED.store(false, Relaxed);
        send(&mut slow, "/stall");
        let deadline = Instant::now() + Duration::from_millis(100);
        while !STALLED.load(Relaxed) { assert!(Instant::now() < deadline); thread::yield_now() }
        let mut briefly_open = connect(addr);
        send(&mut briefly_open, "/");
        drop(briefly_open);
        assert_eq!(get(&mut connect(addr), "/").1, limit);
        assert_ne!(get(old, "/").0, owner);
        assert!(Instant::now() < deadline, "a request waited for the handler");
        RELEASE.store(true, Relaxed);
        assert_eq!(read(&mut slow).0, 200);
        clients.insert(0, slow);
    }

    let deadline = Instant::now() + QUIET + Duration::from_millis(200);
    let ended = ENDS.load(Relaxed);
    while ENDS.load(Relaxed) < ended + limit - 1 && Instant::now() < deadline { thread::yield_now() }
    assert!(ENDS.load(Relaxed) >= ended + limit - 1);
    while get(&mut clients[0], "/") != (0, 1) { assert!(Instant::now() < deadline) }
    let _ = get(&mut clients[0], "/grow");
    let until = Instant::now() + Duration::from_millis(150);
    while get(&mut clients[0], "/").1 < 2 { assert!(Instant::now() < until); }
    let deadline = Instant::now() + Duration::from_millis(100);
    let (stop, busy) = loop {
        let lanes: Vec<_> = clients.iter_mut().map(|c| get(c, "/").0).collect();
        if let Some(worker) = lanes.iter().position(|&i| i > 0) && let Some(primary) = lanes.iter().position(|&i| i == 0) { break (worker, primary) }
        assert!(Instant::now() < deadline);
    };
    RELEASE.store(false, Relaxed);
    STALLED.store(false, Relaxed);
    send(&mut clients[busy], "/stall");
    while !STALLED.load(Relaxed) { assert!(Instant::now() < deadline); thread::yield_now() }
    send(&mut clients[stop], "/shutdown");
    assert_eq!(read(&mut clients[stop]).0, 200);
    assert!(Instant::now() < deadline);
    RELEASE.store(true, Relaxed);
    assert_eq!(read(&mut clients[busy]).0, 200);
    server.join().unwrap();
    assert_eq!(OPEN.load(Relaxed), 0);
}

#[test]
fn spread_move_and_drain_with_two_and_four_loops() {
    let _serial = SERIAL.lock().unwrap();
    GROWS.store(0, Relaxed);
    run(2);
    run(4);
    assert_eq!(GROWS.load(Relaxed), 4);
}

#[test]
fn a_worker_epoll_failure_exits_the_process() {
    const CHILD: &str = "MOTE_TEST_LOOP_ERROR";
    if let Ok(limit) = std::env::var(CHILD) {
        let limit = limit.parse::<usize>().unwrap();
        let (addr, _server) = server(limit, 9707 + limit as u16, None);
        let mut clients: Vec<_> = (0..12).map(|_| connect(addr)).collect();
        for c in &mut clients { get(c, "/"); }
        let deadline = Instant::now() + Duration::from_millis(450);
        let mut observed = 0;
        while observed < limit && Instant::now() < deadline {
            for c in &mut clients { observed = observed.max(get(c, "/grow").1); }
        }
        assert_eq!(observed, limit);
        let worker = clients.iter_mut().position(|c| get(c, "/").0 > 0).unwrap();
        let mut worker = clients.swap_remove(worker);
        send(&mut worker, "/loop-error");
        let _ = worker.read_to_end(&mut Vec::new());
        panic!("a failed worker did not exit the process");
    }
    for limit in [2, 4] {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "http::parallel::tests::a_worker_epoll_failure_exits_the_process", "--nocapture"])
            .env(CHILD, limit.to_string()).output().unwrap();
        let err = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(1), "{err}");
        assert!(err.contains("HTTP loop failed") && err.contains("Bad file descriptor"), "{err}");
    }
}

#[test]
fn a_connection_reserve_is_shared_across_the_group() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [2, 4] {
        let max = 24;
        let (addr, server) = server(limit, 9714 + limit as u16, Some(max));
        let mut clients: Vec<_> = (0..max - max / 8).map(|_| connect(addr)).collect();
        for c in &mut clients { get(c, "/"); }
        let deadline = Instant::now() + Duration::from_millis(450);
        let mut observed = 0;
        while observed < limit && Instant::now() < deadline {
            for c in &mut clients { observed = observed.max(get(c, "/grow").1); }
        }
        assert_eq!(observed, limit);
        assert_eq!(OPEN.load(Relaxed), clients.len());
        let mut reserve: Vec<_> = (0..max / 8).map(|_| connect(addr)).collect();
        let deadline = Instant::now() + Duration::from_millis(150);
        while OPEN.load(Relaxed) < max { assert!(Instant::now() < deadline); thread::yield_now() }
        let mut over = connect(addr);
        let closed = over.read(&mut [0]);
        assert!(matches!(closed, Ok(0)) || closed.is_err_and(|e| e.kind() == io::ErrorKind::ConnectionReset));
        assert_eq!(OPEN.load(Relaxed), max);
        for c in &mut reserve {
            assert_eq!(get(c, "/").1, limit);
            let closed = c.read(&mut [0]);
            assert!(matches!(closed, Ok(0)) || closed.is_err_and(|e| e.kind() == io::ErrorKind::ConnectionReset));
        }
        get(&mut clients[0], "/shutdown");
        server.join().unwrap();
        assert_eq!(OPEN.load(Relaxed), 0);
    }
}

#[test]
fn a_thread_directed_signal_leaves_an_unrelated_runtime_running() {
    let (a, first) = server(1, 9712, None);
    let (b, second) = server(1, 9713, None);
    let mut x = connect(a);
    let mut y = connect(b);
    assert_eq!(get(&mut x, "/"), (0, 1));
    assert_eq!(get(&mut y, "/"), (0, 1));
    assert_eq!(get(&mut x, "/shutdown"), (0, 1));
    first.join().unwrap();
    assert_eq!(get(&mut y, "/"), (0, 1));
    assert_eq!(get(&mut y, "/shutdown"), (0, 1));
    second.join().unwrap();
}
