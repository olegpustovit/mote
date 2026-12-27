//! Runtime contract checks over loopback, plus one check for internal shutdown accounting.
use super::{OPEN, SERIAL, connect, get, read, send, signal_this_thread, test_listener};
use crate::{http::{self, Body, Ctx, Reply, Req}, rt};
use std::{cell::Cell, io::BufRead, net::{SocketAddr, TcpStream},
    sync::{atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst}, mpsc::{self, Receiver}},
    thread::{self, JoinHandle}, time::{Duration, Instant}};

type Client = std::io::BufReader<TcpStream>;
const SHORT: Duration = Duration::from_millis(100);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);
static SIGNALLED: AtomicUsize = AtomicUsize::new(0);
thread_local!(static PRIMARY: Cell<bool> = const { Cell::new(false) });

fn await_condition(time: Duration, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + time;
    while !condition() {
        assert!(Instant::now() < deadline, "condition did not arrive within {time:?}");
        thread::yield_now();
    }
}
fn signal_on_worker_end() {
    if PRIMARY.get() { return }
    signal_this_thread();
    SIGNALLED.store(rt::running(), SeqCst);
}

async fn route(req: &Req<'_>, ctx: &mut Ctx) -> Reply {
    match req.path {
        "/warm" => {
            let end = Instant::now() + Duration::from_millis(7);
            while Instant::now() < end { std::hint::spin_loop() }
        }
        "/timer-stall" => {
            rt::sleep(Duration::from_millis(20)).await;
            ACTIVE.store(true, SeqCst);
            let end = Instant::now() + Duration::from_millis(200);
            while !RELEASE.load(SeqCst) && Instant::now() < end { std::hint::spin_loop() }
        }
        "/pending" => {
            ACTIVE.store(true, SeqCst);
            let end = Instant::now() + Duration::from_millis(700);
            while !RELEASE.load(SeqCst) && Instant::now() < end { rt::sleep(Duration::from_millis(5)).await; }
        }
        "/hang" if !PRIMARY.get() || rt::loop_limit() == 1 => {
            ACTIVE.store(true, SeqCst);
            std::future::pending::<()>().await;
        }
        "/panic" if !PRIMARY.get() => panic!("test worker handler panic"),
        "/signal-at-end" if !PRIMARY.get() => rt::on_end(signal_on_worker_end),
        "/stop" => signal_this_thread(),
        _ => {}
    }
    ctx.out.extend_from_slice(format!("{} {}", usize::from(!PRIMARY.get()), rt::running()).as_bytes());
    Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
}
struct Server { addr: SocketAddr, job: JoinHandle<()>, done: Receiver<()> }
impl Server {
    fn start(limit: usize, port: u16, grow: Option<fn()>) -> Self {
        let l = test_listener(port);
        let addr = l.local_addr().unwrap();
        let (tx, done) = mpsc::channel();
        let job = thread::spawn(move || {
            PRIMARY.set(true);
            rt::loops(limit);
            if let Some(hook) = grow { rt::on_grow(hook) }
            rt::run(async move { http::serve_on(l, http::Limits::default(), &route).await.unwrap() }).unwrap();
            tx.send(()).unwrap();
        });
        Self { addr, job, done }
    }
    fn finish(self) {
        self.done.recv_timeout(Duration::from_millis(500)).expect("runtime did not drain");
        self.job.join().unwrap();
        assert_eq!(OPEN.load(SeqCst), 0);
    }
    fn stop(self) { get(&mut connect(self.addr), "/stop"); self.finish(); }
}
fn warm(server: &Server, limit: usize, count: usize) -> Vec<Client> {
    let mut first = connect(server.addr);
    assert_eq!(get(&mut first, "/"), (0, 1));
    let mut clients: Vec<_> = (1..count).map(|_| connect(server.addr)).chain(std::iter::once(first)).collect();
    for c in &mut clients { get(c, "/"); }
    let deadline = Instant::now() + Duration::from_millis(550);
    loop {
        for c in &mut clients {
            if get(c, "/warm").1 == limit { return clients }
        }
        assert!(Instant::now() < deadline, "did not start {limit} loops");
    }
}
fn find_owner(clients: &mut [Client], worker: bool) -> usize { on_loop(clients, "/", worker) }
fn on_loop(clients: &mut [Client], route: &str, worker: bool) -> usize {
    let deadline = Instant::now() + SHORT;
    loop {
        if let Some(i) = clients.iter_mut().position(|c| get(c, route).0 == usize::from(worker)) { return i }
        assert!(Instant::now() < deadline, "missing loop for client");
    }
}
fn reset() { ACTIVE.store(false, SeqCst); RELEASE.store(false, SeqCst); }

#[test]
fn timer_resumed_handler_stall_is_visible_to_a_free_loop() {
    let _serial = SERIAL.lock().unwrap();
    let server = Server::start(2, 9703, None);
    let mut clients = warm(&server, 2, 6);
    let owner = find_owner(&mut clients, false);
    let mut busy = clients.swap_remove(owner);
    let owner = find_owner(&mut clients, false);
    let mut waiting = clients.swap_remove(owner);
    let worker = find_owner(&mut clients, true);

    reset();
    send(&mut busy, "/timer-stall");
    await_condition(SHORT, || ACTIVE.load(SeqCst));
    assert_eq!(get(&mut clients[worker], "/"), (1, 2), "no free loop");
    waiting.get_ref().set_read_timeout(Some(Duration::from_millis(60))).unwrap();
    send(&mut waiting, "/");
    let ready = waiting.fill_buf().map(|b| !b.is_empty());
    RELEASE.store(true, SeqCst);
    assert_eq!(read(&mut busy).0, 200);
    waiting.get_ref().set_read_timeout(Some(SHORT)).unwrap();
    let (status, got) = read(&mut waiting);
    drop((busy, waiting, clients));
    server.stop();
    assert!(matches!(ready, Ok(true)), "free loop did not answer the idle connection while the other loop was busy: {ready:?}");
    assert_eq!((status, got.as_str()), (200, "1 2"));
}

#[test]
fn thread_directed_term_in_retiring_worker_drains_primary_work() {
    let _serial = SERIAL.lock().unwrap();
    let server = Server::start(2, 9714, None);
    SIGNALLED.store(0, SeqCst);
    let mut clients = warm(&server, 2, 6);
    on_loop(&mut clients, "/signal-at-end", true);
    let owner = find_owner(&mut clients, false);
    let mut busy = clients.swap_remove(owner);
    reset();
    send(&mut busy, "/pending");
    await_condition(SHORT, || ACTIVE.load(SeqCst));
    drop(clients);
    await_condition(Duration::from_millis(500), || SIGNALLED.load(SeqCst) != 0);
    assert_eq!(SIGNALLED.load(SeqCst), 2);
    RELEASE.store(true, SeqCst);
    assert_eq!(read(&mut busy).0, 200);
    drop(busy);
    let drained = server.done.recv_timeout(SHORT).is_ok();
    if drained {
        server.job.join().unwrap();
        assert_eq!(OPEN.load(SeqCst), 0);
    } else { server.stop() }
    assert!(drained, "SIGTERM raised by the retiring worker never reached the primary loop");
}

#[test]
fn thread_directed_term_in_growth_callback_drains_started_work() {
    let _serial = SERIAL.lock().unwrap();
    let server = Server::start(4, 9715, Some(signal_this_thread));
    let mut busy = connect(server.addr);
    let mut warm = connect(server.addr);
    get(&mut warm, "/");
    reset();
    send(&mut busy, "/pending");
    await_condition(SHORT, || ACTIVE.load(SeqCst));
    assert_eq!(get(&mut warm, "/warm").0, 0);
    RELEASE.store(true, SeqCst);
    assert_eq!(read(&mut busy).0, 200);
    drop((busy, warm));
    server.finish();
}

#[test]
fn a_panicking_worker_handler_closes_only_its_request() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [2, 4] {
        let server = Server::start(limit, 9708, None);
        let mut clients = warm(&server, limit, 10);
        // A socket may move between requests. The panic route only panics on a worker.
        let mut closed = false;
        for _ in 0..4 {
            let worker = find_owner(&mut clients, true);
            let mut socket = clients.swap_remove(worker);
            send(&mut socket, "/panic");
            match socket.fill_buf() {
                Ok([]) => closed = true,
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => closed = true,
                Ok(_) => { assert_eq!(read(&mut socket).0, 200); clients.push(socket); }
                Err(e) => panic!("failed to read the panic test response: {e}"),
            }
            if closed { break }
        }
        assert!(closed, "no worker handled the panic request");
        assert_eq!(get(&mut clients[0], "/").1, limit);
        assert_eq!(get(&mut connect(server.addr), "/").1, limit);
        drop(clients);
        server.stop();
    }
}

#[test]
fn shutdown_discarding_an_inbox_balances_its_connection_count() {
    use super::super::{Group, Lane, NO_MONITOR, Peer, Reservation, Socket, State};
    use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicU64};

    let _serial = SERIAL.lock().unwrap();
    let l = test_listener(9717);
    let fd = l.try_clone().unwrap().into();
    let group = Group {
        listener: l, limit: 2, max: 2, count: AtomicUsize::new(2),
        state: Mutex::new(State {
            peers: (0..2).map(|_| Some(Peer::new(Arc::<Lane>::default(), 1))).collect(),
            stop: None, last_grow: 1,
        }),
        start: Box::new(|_, _| unreachable!()), roster: Box::new([OnceLock::new(), OnceLock::new()]),
        origin: Instant::now(), stop_tick: AtomicU64::new(0), scan_at: AtomicU64::new(0),
        monitor: AtomicUsize::new(NO_MONITOR), monitor_until: AtomicU64::new(0), watch_needed: AtomicBool::new(true),
    };
    assert_eq!(OPEN.fetch_add(1, SeqCst), 0);
    group.state().send(1, Socket { fd, reservation: Reservation, last: false, until: None });
    assert_eq!(group.state().peer(1).lane.count(), 1);
    group.stop();
    assert_eq!(OPEN.load(SeqCst), 0, "shutdown released the global reservation");
    let mut state = group.state();
    let worker = state.peer(1);
    assert!(worker.inbox.is_empty());
    assert_eq!(worker.lane.count(), 0, "shutdown left a discarded socket in the worker's count");
}

#[test]
fn cancelling_a_solo_listener_allows_another_to_start() {
    let _serial = SERIAL.lock().unwrap();
    let (send, receive) = mpsc::channel();
    let job = thread::spawn(move || {
        rt::loops(2);
        rt::run(async move {
            for _ in 0..2 {
                let result = rt::timeout(Duration::from_millis(5),
                    http::serve_on(test_listener(9708), http::Limits::default(), &route)).await;
                send.send(result).unwrap();
            }
            signal_this_thread();
        }).unwrap();
    });
    for _ in 0..2 {
        let result = receive.recv_timeout(SHORT).unwrap();
        assert!(result.is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut));
    }
    job.join().unwrap();
}

#[test]
fn growth_without_free_descriptors_leaves_the_server_running() {
    const CHILD: &str = "MOTE_TEST_GROWTH_DESCRIPTORS";
    if let Ok(free) = std::env::var(CHILD) {
        let cap = crate::sys::rlimit { cur: 128, max: 128 };
        // SAFETY: this test process can lower its own descriptor limit, and cap is live through the call.
        assert_eq!(unsafe { crate::sys::setrlimit(crate::sys::RLIMIT_NOFILE, &cap) }, 0);
        let server = Server::start(2, 9705, None);
        let mut clients: Vec<_> = (0..4).map(|_| connect(server.addr)).collect();
        for c in &mut clients { get(c, "/"); }
        let mut taken = Vec::new();
        while let Ok(f) = std::fs::File::open("/dev/null") { taken.push(f) }
        for _ in 0..free.parse::<usize>().unwrap() { taken.pop(); }
        for c in &mut clients { assert_eq!(get(c, "/warm"), (0, 1)) }
        drop(taken);
        let until = Instant::now() + Duration::from_millis(450);
        while get(&mut clients[0], "/warm").1 == 1 { assert!(Instant::now() < until); }
        server.stop();
        return;
    }
    for free in [0, 1, 2, 4, 6] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "http::parallel::tests::review::growth_without_free_descriptors_leaves_the_server_running", "--nocapture"])
            .env(CHILD, free.to_string()).output().unwrap();
        assert!(output.status.success(), "{free} free descriptors: {}", String::from_utf8_lossy(&output.stderr));
    }
}

#[test]
#[ignore = "checks the full four-second shutdown deadline"]
fn an_async_handler_waiting_forever_does_not_make_shutdown_fatal() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [1, 2, 4] {
        let server = Server::start(limit, 9705, None);
        let mut sockets = if limit == 1 { vec![connect(server.addr)] } else { warm(&server, limit, 8) };
        reset();
        let index = if limit == 1 { 0 } else { find_owner(&mut sockets, true) };
        let mut hung = sockets.swap_remove(index);
        send(&mut hung, "/hang");
        await_condition(SHORT, || ACTIVE.load(SeqCst));
        get(&mut connect(server.addr), "/stop");
        server.done.recv_timeout(Duration::from_secs(5)).unwrap();
        server.job.join().unwrap();
        drop(hung);
    }
}
