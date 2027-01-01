use super::*;
use crate::{http::{self, Body, Ctx, Reply, Req}, memory};
use std::{io::{BufRead, BufReader, Read, Write}, net::{SocketAddr, TcpStream}, sync::atomic::AtomicBool, thread};

static SERIAL: Mutex<()> = Mutex::new(());
static ENDS: AtomicUsize = AtomicUsize::new(0);
static GROWS: AtomicUsize = AtomicUsize::new(0);
static STALLED: AtomicBool = AtomicBool::new(false);
static STALLED_LANE: AtomicUsize = AtomicUsize::new(0);
static RELEASE: AtomicBool = AtomicBool::new(false);
static FIRE: AtomicBool = AtomicBool::new(false);
static ARM: Mutex<Option<Waker>> = Mutex::new(None);
static BUSY: Mutex<Option<Waker>> = Mutex::new(None);
static FAIL_WORKER: AtomicBool = AtomicBool::new(false);
static FIRE_FAILURE: AtomicBool = AtomicBool::new(false);
static FAILURE_WAKE: Mutex<Option<Waker>> = Mutex::new(None);
thread_local!(static LOAD_WINDOW: Cell<Option<u64>> = const { Cell::new(None) });
pub(super) fn load_window(default: u64) -> u64 { LOAD_WINDOW.get().unwrap_or(default) }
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
        // Blocks, so that time without a CPU cannot stand for any of it.
        "/grow" => thread::sleep(STALL * 2),
        "/work" => {
            let until = Instant::now() + Duration::from_micros(req.query.parse().unwrap());
            while Instant::now() < until { std::hint::spin_loop() }
        }
        "/load-group" => { *load::GROUP.lock().unwrap() = local(|h| h.group.clone()); }
        "/live-page" => {
            ctx.header("x-loop", &lane.to_string());
            body = Body::Stream(Box::pin(std::future::pending()));
        }
        "/hold-worker" if lane != 0 => load::hold_worker(lane, req.query.parse().unwrap()).await,
        "/stall" => {
            STALLED_LANE.store(lane, Relaxed);
            STALLED.store(true, std::sync::atomic::Ordering::Release);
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
        "/busy" => poll_fn(|cx| {
            if RELEASE.load(Relaxed) { Poll::Ready(()) }
            else { *BUSY.lock().unwrap() = Some(cx.waker().clone()); Poll::Pending }
        }).await,
        "/arm-shutdown" if lane > 0 => rt::spawn(async {
            poll_fn(|cx| {
                if FIRE.load(Relaxed) { Poll::Ready(()) }
                else { *ARM.lock().unwrap() = Some(cx.waker().clone()); Poll::Pending }
            }).await;
            signal_this_thread();
        }),
        "/shutdown" => signal_this_thread(),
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
fn test_listener(preferred: u16) -> TcpListener {
    // Other test binaries and worktrees share these ports. Leave the benchmark ports free.
    for port in std::iter::once(preferred).chain((9703..=9719).filter(|&p| p != preferred)) {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => { listener.set_nonblocking(true).unwrap(); return listener }
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {},
            Err(e) => panic!("binding test listener on port {port}: {e}"),
        }
    }
    panic!("no test port free between 9703 and 9719")
}

fn local_handler<const UPLOAD: bool>(jobs: bool) {
    use std::rc::Rc;

    let listener = test_listener(9718);
    let addr = listener.local_addr().unwrap();
    let drained = Arc::new(AtomicBool::new(false));
    let worker_drained = drained.clone();
    let server = thread::spawn(move || {
        if jobs { rt::loops(4) }
        let retire = Arc::new(AtomicBool::new(false));
        let first = retire.clone();
        let root = thread::current().id();
        let state = Rc::new(RefCell::new(0));
        let h = Box::leak(Box::new(async move |req: &Req<'_>, ctx: &mut Ctx| {
            assert_eq!(thread::current().id(), root);
            assert!(local(|_| ()).is_none() && !SOLO.with(Solo::active));
            if req.path == "/retire" {
                retire.store(true, Relaxed);
                rt::timeout(Duration::from_secs(2), async {
                    while rt::running() > 2 { rt::sleep(Duration::from_millis(1)).await }
                }).await.unwrap();
            }
            // Both the handler and the suspended request borrow local state.
            let state = Rc::clone(&state);
            *state.borrow_mut() += 1;
            rt::sleep(Duration::from_millis(1)).await;
            ctx.out.extend_from_slice(format!("{} {}", *state.borrow(), rt::running()).as_bytes());
            if req.path == "/shutdown" { signal_this_thread() }
            Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
        }));
        rt::run(async move {
            if jobs {
                rt::start_loop(move || async move {
                    while !first.load(Relaxed) { rt::sleep(Duration::from_millis(1)).await }
                }).unwrap();
                rt::start_loop(move || async move {
                    let _live = rt::live();
                    while !rt::draining() { rt::sleep(Duration::from_millis(1)).await }
                    worker_drained.store(true, Relaxed);
                }).unwrap();
            }
            #[cfg(feature = "upload")]
            if UPLOAD {
                crate::upload::serve_on(listener, Default::default(), |_| crate::upload::Take::Whole(1024), h).await.unwrap();
                return;
            }
            http::serve_on(listener, Default::default(), h).await.unwrap();
        }).unwrap();
    });
    let mut client = connect(addr);
    assert_eq!(get(&mut client, "/"), (1, if jobs { 3 } else { 1 }));
    if jobs { assert_eq!(get(&mut client, "/retire"), (2, 2)) }
    assert_eq!(get(&mut client, "/shutdown"), if jobs { (3, 2) } else { (2, 1) });
    let mut rest = Vec::new();
    client.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
    server.join().unwrap();
    assert_eq!(drained.load(Relaxed), jobs);
}

#[test]
fn a_local_http_handler_can_run_with_or_without_job_loops() {
    let _serial = SERIAL.lock().unwrap();
    for jobs in [false, true] { local_handler::<false>(jobs); }
}

#[cfg(feature = "upload")]
#[test]
fn a_local_upload_handler_can_run_with_or_without_job_loops() {
    let _serial = SERIAL.lock().unwrap();
    for jobs in [false, true] { local_handler::<true>(jobs); }
}

#[test]
fn serve_loops_with_a_limit_of_one_uses_the_local_listener() {
    let _serial = SERIAL.lock().unwrap();
    let (addr, server) = server(1, 9718, None);
    let mut client = connect(addr);
    assert_eq!(get(&mut client, "/"), (0, 1));
    assert_eq!(get(&mut client, "/shutdown"), (0, 1));
    server.join().unwrap();
}

fn server(limit: usize, port: u16, max: Option<usize>) -> (SocketAddr, JoinHandle<()>) {
    server_with_window(limit, port, max, QUIET)
}
fn server_with_window(limit: usize, port: u16, max: Option<usize>, window: Duration) -> (SocketAddr, JoinHandle<()>) {
    let listener = test_listener(port);
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        LOAD_WINDOW.set(Some(micros(window)));
        rt::loops(limit);
        rt::on_grow(on_grow);
        rt::on_grow(on_grow);
        memory::limit(18 << 20);
        rt::run(async move {
            let limits = http::Limits::default();
            if let Some(max) = max {
                serve_at_most(listener, http::dispatch(move |fd, b, last| http::request(fd, b, last, limits, &route)), max).await.unwrap();
            } else { http::serve_loops(listener, limits, &route).await.unwrap() }
        }).unwrap();
    });
    (addr, server)
}
fn wait_for_listeners(clients: &mut [BufReader<TcpStream>], limit: usize, deadline: Instant) -> Arc<Group> {
    let mut group: Option<Arc<Group>> = None;
    loop {
        for c in &mut *clients {
            if get(c, "/grow").1 > 1 && group.is_none() {
                get(c, "/load-group");
                let g = load::GROUP.lock().unwrap().take().unwrap();
                // Measure placement before testing retirement. Start a fresh quiet window afterwards.
                g.state().sample_at = g.tick_at(deadline);
                group = Some(g);
            }
            // running() includes a new loop before it can accept or receive sockets.
            if let Some(g) = &group && {
                let s = g.state();
                s.peers.iter().flatten().filter(|p| p.waker.is_some() && !p.lane.draining()).count() == limit
            } { return g.clone() }
            assert!(Instant::now() < deadline, "{limit} loops did not register their listeners");
        }
    }
}

fn run(limit: usize) {
    let (addr, server) = server(limit, 9702 + limit as u16, None);
    let mut first = connect(addr);
    assert_eq!(get(&mut first, "/"), (0, 1));
    let mut clients: Vec<_> = (0..11).map(|_| connect(addr)).chain(std::iter::once(first)).collect();
    for c in &mut clients { get(c, "/"); }
    let deadline = Instant::now() + Duration::from_millis(900);
    let group = wait_for_listeners(&mut clients, limit, deadline);
    let mut seen = 0u64;
    let all = (1 << limit) - 1;
    // Keep the new connections open so placement has to spread concurrent work.
    let mut fresh: Vec<_> = (0..24).map(|_| connect(addr)).collect();
    // A descheduled loop can briefly be ineligible even after registering. Keep asking the
    // same clients until every loop has returned a reply. A missing loop still fails the test.
    while seen != all {
        for c in clients.iter_mut().chain(&mut fresh) { seen |= 1 << get(c, "/").0; }
        assert!(seen == all || Instant::now() < deadline, "only loops {seen:#b} of {all:#b} replied");
    }
    drop(fresh);
    {
        let mut s = group.state();
        s.sample_at = group.tick();
        s.peer(0).wake();
    }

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

    let mut checked = 0;
    for _ in 0..48 {
        let mut lanes = Vec::new();
        for c in &mut clients { lanes.push(get(c, "/").0); }
        let index = lanes.iter().enumerate().find(|&(i, lane)| lanes[..i].contains(lane)).unwrap().0;
        let mut slow = clients.remove(index);
        lanes.remove(index);
        RELEASE.store(false, Relaxed);
        STALLED.store(false, Relaxed);
        send(&mut slow, "/stall");
        let deadline = Instant::now() + Duration::from_millis(100);
        while !STALLED.load(std::sync::atomic::Ordering::Acquire) { assert!(Instant::now() < deadline); thread::yield_now() }
        // Either socket may have moved after its last reply. Check against the loop actually computing.
        let owner = STALLED_LANE.load(Relaxed);
        let Some(old) = lanes.iter().position(|&i| i == owner) else {
            RELEASE.store(true, Relaxed);
            assert_eq!(read(&mut slow).0, 200);
            clients.insert(0, slow);
            continue;
        };
        let mut briefly_open = connect(addr);
        send(&mut briefly_open, "/");
        drop(briefly_open);
        assert_eq!(get(&mut connect(addr), "/").1, limit);
        assert_ne!(get(&mut clients[old], "/").0, owner);
        assert!(Instant::now() < deadline, "a request waited for the handler");
        RELEASE.store(true, Relaxed);
        assert_eq!(read(&mut slow).0, 200);
        clients.insert(0, slow);
        checked += 1;
        if checked == 12 { break; }
    }
    assert_eq!(checked, 12, "stalls exercised with a waiting connection");

    let deadline = Instant::now() + QUIET * 2 + Duration::from_millis(200);
    let ended = ENDS.load(Relaxed);
    while ENDS.load(Relaxed) < ended + limit - 1 && Instant::now() < deadline { thread::yield_now() }
    assert!(ENDS.load(Relaxed) >= ended + limit - 1);
    while get(&mut clients[0], "/") != (0, 1) { assert!(Instant::now() < deadline) }
    let _ = get(&mut clients[0], "/grow");
    let until = Instant::now() + Duration::from_millis(150);
    while get(&mut clients[0], "/").1 < 2 { assert!(Instant::now() < until); }
    let deadline = Instant::now() + Duration::from_millis(150);
    FIRE.store(false, Relaxed);
    RELEASE.store(false, Relaxed);
    // Start the signalling task on a worker. It stays there even if its HTTP socket moves.
    while !clients[2..].iter_mut().any(|c| get(c, "/arm-shutdown").0 > 0) {
        assert!(Instant::now() < deadline);
    }
    send(&mut clients[0], "/busy");
    let armed = loop {
        if BUSY.lock().unwrap().is_some() && let Some(w) = ARM.lock().unwrap().take() { break w }
        assert!(Instant::now() < deadline);
        thread::yield_now();
    };
    FIRE.store(true, Relaxed);
    armed.wake();
    assert_eq!(clients[1].read(&mut [0]).unwrap(), 0);
    RELEASE.store(true, Relaxed);
    BUSY.lock().unwrap().take().unwrap().wake();
    assert_eq!(read(&mut clients[0]).0, 200);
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
fn a_worker_can_retire_before_registering_its_listener_waker() {
    let _serial = SERIAL.lock().unwrap();
    let listener = test_listener(9713);
    let addr = listener.local_addr().unwrap();
    let allow = Arc::new(AtomicBool::new(false));
    let resume = allow.clone();
    let server = thread::spawn(move || {
        rt::loops(2);
        rt::run(async move {
            let limits = http::Limits::default();
            let primary = thread::current().id();
            let dispatch = http::dispatch(move |fd, b, last| http::request(fd, b, last, limits, &route));
            let slow_start = Arc::new(move || {
                if thread::current().id() != primary {
                    while !resume.load(Relaxed) { thread::sleep(Duration::from_millis(1)) }
                }
                dispatch()
            });
            serve_at_most(listener, slow_start, 100).await.unwrap();
        }).unwrap();
    });
    let mut clients: Vec<_> = (0..3).map(|_| connect(addr)).collect();
    for c in &mut clients { get(c, "/"); }
    let deadline = Instant::now() + Duration::from_millis(150);
    while get(&mut clients[0], "/grow").1 == 1 { assert!(Instant::now() < deadline) }
    get(&mut clients[0], "/load-group");
    let group = load::GROUP.lock().unwrap().take().unwrap();
    let worker = group.roster[1].get().unwrap();
    let deadline = Instant::now() + QUIET * 2 + Duration::from_millis(100);
    while !worker.retiring() { assert!(Instant::now() < deadline); thread::sleep(Duration::from_millis(1)) }
    assert!(worker.watch.lock().unwrap().is_none());
    allow.store(true, Relaxed);
    let deadline = Instant::now() + Duration::from_millis(150);
    while group.count.load(Relaxed) != 1 { assert!(Instant::now() < deadline); thread::sleep(Duration::from_millis(1)) }
    get(&mut clients[0], "/shutdown");
    drop(clients);
    server.join().unwrap();
}

#[test]
fn a_worker_epoll_failure_exits_the_process() {
    const CHILD: &str = "MOTE_TEST_LOOP_ERROR";
    if let Ok(limit) = std::env::var(CHILD) {
        let limit = limit.parse::<usize>().unwrap();
        FAIL_WORKER.store(true, SeqCst);
        let (addr, _server) = server(limit, 9707 + limit as u16, None);
        let mut clients: Vec<_> = (0..12).map(|_| connect(addr)).collect();
        for c in &mut clients { get(c, "/"); }
        let deadline = Instant::now() + Duration::from_millis(450);
        let mut observed = 0;
        while observed < limit && Instant::now() < deadline {
            for c in &mut clients { observed = observed.max(get(c, "/grow").1); }
        }
        assert_eq!(observed, limit);
        // A connection can change owners. Wake a task that was created on the worker itself.
        let waker = loop {
            if let Some(waker) = FAILURE_WAKE.lock().unwrap().take() { break waker }
            assert!(Instant::now() < deadline, "worker never armed its epoll fault");
            thread::yield_now();
        };
        FIRE_FAILURE.store(true, SeqCst);
        waker.wake();
        let _ = clients[0].read_to_end(&mut Vec::new());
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

pub(super) fn arm_worker_poll_failure(index: usize) {
    if index != 1 || !FAIL_WORKER.load(SeqCst) { return }
    rt::spawn(async {
        poll_fn(|cx| {
            if FIRE_FAILURE.load(SeqCst) { Poll::Ready(()) }
            else { *FAILURE_WAKE.lock().unwrap() = Some(cx.waker().clone()); Poll::Pending }
        }).await;
        rt::fail_poll();
    });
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

#[path = "http_loop_review.rs"]
pub(super) mod review;
#[path = "http_loop_load_tests.rs"]
mod load;
#[path = "http_loop_race_tests.rs"]
mod races;
#[path = "http_loop_stop_tests.rs"]
mod stops;
