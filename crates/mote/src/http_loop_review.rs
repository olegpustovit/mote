//! Runtime contract checks over loopback, plus one check for internal shutdown accounting.
use super::{OPEN, SERIAL, connect, get, read, send, signal_this_thread, test_listener};
use super::super::{Group, SOLO, Socket, local};
use crate::{http::{self, Body, Ctx, Reply, Req}, rt, sys};
use std::{cell::Cell, future::poll_fn, io::BufRead, net::{SocketAddr, TcpStream}, os::fd::AsRawFd,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst}, mpsc::{self, Receiver}},
    task::{Poll, Waker}, thread::{self, JoinHandle}, time::{Duration, Instant}};

type Client = std::io::BufReader<TcpStream>;
const SHORT: Duration = Duration::from_millis(100);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);
static SIGNALLED: AtomicUsize = AtomicUsize::new(0);
static RETIRING_GROUP: Mutex<Option<Arc<Group>>> = Mutex::new(None);
static PRIMARY_REQUEST: Mutex<Option<Waker>> = Mutex::new(None);
static PRIMARY_DRAINING: AtomicBool = AtomicBool::new(false);
static TRACE_MOVES: AtomicBool = AtomicBool::new(false);
static TRACE_GROWTH: AtomicBool = AtomicBool::new(false);
struct TimerSample { group: Arc<Group>, owner: usize, turn: u64 }
static TIMER: Mutex<Option<TimerSample>> = Mutex::new(None);
static MOVES: Mutex<Vec<(usize, u64, u16)>> = Mutex::new(Vec::new());
static GROWTH: Mutex<Vec<String>> = Mutex::new(Vec::new());
static SOLO_TURN: Mutex<Option<(Instant, Instant, usize)>> = Mutex::new(None);
thread_local!(static PRIMARY: Cell<bool> = const { Cell::new(false) });

pub(in super::super) fn tracing_moves() -> bool { TRACE_MOVES.load(SeqCst) }
pub(in super::super) fn stalled_moves(group: &Group, from: usize, turn: u64, sockets: &[Socket]) {
    let ports = sockets.iter().map(|socket| {
        let mut addr = sys::sockaddr_in { family: 0, port: 0, addr: 0, zero: [0; 8] };
        let mut len = size_of_val(&addr) as u32;
        // SAFETY: the inbox keeps the socket open and addr is writable for exactly len bytes.
        let result = unsafe { sys::getpeername(socket.fd.as_raw_fd(), (&raw mut addr).cast(), &mut len) };
        assert_eq!(result, 0, "getpeername after takeover: {}", snapshot(group));
        (from, turn, u16::from_be(addr.port))
    });
    MOVES.lock().unwrap().extend(ports);
}
pub(in super::super) fn growth_blocked(group: Option<&Group>, error: &std::io::Error) {
    if TRACE_GROWTH.load(SeqCst) {
        let solo = SOLO.with(|s| format!("solo count={} awake-since={:?} pending={}", s.count.get(), s.began.get(), s.grow.get()));
        let turn = *SOLO_TURN.lock().unwrap();
        GROWTH.lock().unwrap().push(format!("{error} {solo} growth-turn={turn:?} group={:?}", group.map(snapshot)));
    }
}
pub(in super::super) fn growth_turn(start: Instant, end: Instant, clients: usize) {
    if TRACE_GROWTH.load(SeqCst) { *SOLO_TURN.lock().unwrap() = Some((start, end, clients)); }
}
fn snapshot(group: &Group) -> String {
    let lanes: Vec<_> = group.roster.iter().enumerate().filter_map(|(index, lane)| lane.get().map(|lane| {
        (index, lane.count(), lane.turn(), lane.motion.last_work.load(SeqCst), lane.retiring())
    })).collect();
    format!("tick={} monitor={} until={} watch={} lanes (index, count, turn, last_work, retiring)={lanes:?}", group.tick(), group.monitor.load(SeqCst),
        group.monitor_until.load(SeqCst), group.watch_needed.load(SeqCst))
}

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
            // Blocks, so that time without a CPU cannot stand for any of it.
            thread::sleep(Duration::from_millis(7));
        }
        "/timer-stall" => {
            rt::sleep(Duration::from_millis(20)).await;
            *TIMER.lock().unwrap() = local(|h| TimerSample { group: h.group.clone(), owner: h.index, turn: h.lane.turn() });
            ACTIVE.store(true, SeqCst);
            let end = Instant::now() + Duration::from_millis(200);
            while !RELEASE.load(SeqCst) && Instant::now() < end { std::hint::spin_loop() }
        }
        "/descriptor-gate" => {
            let before = Instant::now();
            ACTIVE.store(true, SeqCst);
            while !RELEASE.load(SeqCst) {
                assert!(before.elapsed() < Duration::from_millis(500), "descriptor setup did not finish");
                thread::yield_now();
            }
            thread::sleep(Duration::from_millis(7));
        }
        "/hold-primary" => {
            assert!(PRIMARY.get());
            poll_fn(|cx| {
                if rt::draining() { PRIMARY_DRAINING.store(true, SeqCst) }
                if RELEASE.load(SeqCst) { return Poll::Ready(()) }
                *PRIMARY_REQUEST.lock().unwrap() = Some(cx.waker().clone());
                Poll::Pending
            }).await;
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
        "/signal-at-end" if !PRIMARY.get() => {
            *RETIRING_GROUP.lock().unwrap() = local(|h| h.group.clone());
            rt::on_end(signal_on_worker_end);
        }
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
            rt::run(async move { http::serve_loops(l, http::Limits::default(), &route).await.unwrap() }).unwrap();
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
    wait_for_loops(&mut clients, limit);
    clients
}
fn wait_for_loops(clients: &mut [Client], limit: usize) {
    let deadline = Instant::now() + Duration::from_millis(550);
    loop {
        for c in &mut *clients {
            if get(c, "/warm").1 == limit { return }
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

type Backlog = (SocketAddr, mpsc::Sender<Vec<TcpStream>>);
static AT_STOP_BACKLOG: Mutex<Option<Backlog>> = Mutex::new(None);

fn queue_clients(addr: SocketAddr) -> Vec<TcpStream> {
    use std::io::Write;
    let crlf: &[u8] = &[13, 10];
    let get = [b"GET / HTTP/1.1", crlf, b"Host: local", crlf, crlf].concat();
    (0..3).map(|_| {
        let mut client = TcpStream::connect_timeout(&addr, Duration::from_millis(100)).unwrap();
        client.set_read_timeout(Some(Duration::from_millis(650))).unwrap();
        client.write_all(&get).unwrap();
        client
    }).collect()
}

pub(in super::super) fn before_stop_backlog() {
    // The group lock prevents any normal accept until shutdown has dealt with this queue.
    if let Some((addr, tx)) = AT_STOP_BACKLOG.lock().unwrap().take() { tx.send(queue_clients(addr)).unwrap(); }
}

fn check_backlog_answers(clients: Vec<TcpStream>, status_body: Option<&[u8]>) {
    use std::io::Read;
    let crlf = std::str::from_utf8(&[13, 10]).unwrap();
    for mut c in clients {
        let mut bytes = Vec::new();
        c.read_to_end(&mut bytes).expect("connection reset with a request still queued");
        let reply = std::str::from_utf8(&bytes).unwrap();
        let (head, body) = reply.split_once(&format!("{crlf}{crlf}")).expect("no shutdown response");
        assert!(head.starts_with("HTTP/1.1 200 ") && head.lines().any(|line| line == "connection: close"), "{reply:?}");
        if let Some(expected) = status_body { assert_eq!(body.as_bytes(), expected) }
    }
}

fn solo_backlog<const UPLOAD: bool>(configured: bool) {
    use std::{future::Future, pin::pin};
    let _serial = SERIAL.lock().unwrap();
    let listener = test_listener(9718);
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let job = thread::spawn(move || {
        if configured { rt::loops(4) }
        rt::run(async move {
            async fn reply(_: &Req<'_>, _: &mut Ctx) -> Reply {
                Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"queued") }
            }
            let mut serve = pin!(async move {
                #[cfg(feature = "upload")]
                if UPLOAD { return crate::upload::serve_on(listener, Default::default(), |_| crate::upload::Take::Whole(1024), &reply).await }
                if configured { http::serve_loops(listener, Default::default(), &reply).await }
                else { http::serve_on(listener, Default::default(), &reply).await }
            });
            poll_fn(|cx| {
                assert!(serve.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            }).await;
            rt::spawn(async move {
                let clients = queue_clients(addr);
                rt::stop_before_epoll();
                tx.send(clients).unwrap();
            });
            serve.await.unwrap();
        }).unwrap();
    });
    let clients = rx.recv_timeout(Duration::from_millis(400)).unwrap();
    job.join().unwrap();
    check_backlog_answers(clients, Some(b"queued"));
}

#[test]
fn shutdown_accepts_the_backlog_with_one_loop() { solo_backlog::<false>(false) }
#[test]
fn shutdown_accepts_the_backlog_before_growth() { solo_backlog::<false>(true) }
#[cfg(feature = "upload")]
#[test]
fn shutdown_accepts_the_upload_backlog() { solo_backlog::<true>(false) }

#[test]
fn shutdown_answers_a_request_queued_longer_than_the_first_byte_wait() {
    let _serial = SERIAL.lock().unwrap();
    let listener = test_listener(9718);
    let addr = listener.local_addr().unwrap();
    let clients = queue_clients(addr);
    thread::spawn(move || rt::run(async move {
        async fn reply(_: &Req<'_>, _: &mut Ctx) -> Reply {
            Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"queued") }
        }
        // Leave the completed handshakes and requests in the kernel queue for over 25 ms.
        rt::sleep(Duration::from_millis(40)).await;
        rt::stop_before_epoll();
        http::serve_on(listener, Default::default(), &reply).await.unwrap();
    }).unwrap()).join().unwrap();
    check_backlog_answers(clients, Some(b"queued"));
}

#[test]
fn shutdown_does_not_extend_the_wait_on_a_connection_already_polled() {
    use std::{future::Future, os::unix::net::UnixStream, pin::pin, rc::Rc};
    let _serial = SERIAL.lock().unwrap();
    let (_client, socket) = UnixStream::pair().unwrap();
    socket.set_nonblocking(true).unwrap();
    thread::spawn(move || rt::run(async move {
        let socket = rt::Io::new(socket.into()).unwrap();
        let mut conn = pin!(http::conn::<_, false>(socket, Rc::new(|_, _, _| async { unreachable!() }), false, rt::live()));
        poll_fn(|cx| {
            assert!(conn.as_mut().poll(cx).is_pending());
            rt::stop_before_epoll();
            assert!(conn.as_mut().poll(cx).is_ready());
            Poll::Ready(())
        }).await;
    }).unwrap()).join().unwrap();
}

#[test]
fn shutdown_gives_only_queued_connections_a_short_first_byte_wait() {
    use std::{future::Future, io::{Read, Write}, pin::pin};
    let _serial = SERIAL.lock().unwrap();
    // Other test binaries compete for the fixed test ports immediately after close.
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let job = thread::spawn(move || {
        rt::run(async move {
            async fn reply(_: &Req<'_>, _: &mut Ctx) -> Reply {
                Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"late") }
            }
            let mut serve = pin!(http::serve_on(listener, Default::default(), &reply));
            let clients = poll_fn(|cx| {
                assert!(serve.as_mut().poll(cx).is_pending());
                let late = TcpStream::connect_timeout(&addr, Duration::from_millis(100)).unwrap();
                let silent = TcpStream::connect_timeout(&addr, Duration::from_millis(100)).unwrap();
                for c in [&late, &silent] { c.set_read_timeout(Some(Duration::from_millis(650))).unwrap() }
                let at = Instant::now();
                rt::stop_before_epoll();
                assert!(serve.as_mut().poll(cx).is_ready());
                let after_close = TcpStream::connect(addr);
                assert!(after_close.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused), "{after_close:?}");
                Poll::Ready((late, silent, at))
            }).await;
            rt::sleep(Duration::from_millis(5)).await;
            tx.send(clients).unwrap();
        }).unwrap();
    });
    let (mut late, mut silent, at) = rx.recv_timeout(Duration::from_millis(400)).unwrap();
    // Both connections had finished the handshake. No request byte was sent until after close.
    let crlf: &[u8] = &[13, 10];
    late.write_all(&[b"GET / HTTP/1.1", crlf, b"Host: local", crlf, crlf].concat()).unwrap();
    check_backlog_answers(vec![late], Some(b"late"));
    assert_eq!(silent.read(&mut [0]).unwrap(), 0);
    assert!(at.elapsed() < Duration::from_millis(250), "silent socket held shutdown open");
    job.join().unwrap();
}

fn group_backlog(loops: usize) {
    let _serial = SERIAL.lock().unwrap();
    let server = Server::start(loops, 9718, None);
    let mut clients = warm(&server, loops, 12);
    let (tx, rx) = mpsc::channel();
    *AT_STOP_BACKLOG.lock().unwrap() = Some((server.addr, tx));
    get(&mut clients[0], "/stop");
    let clients = rx.recv_timeout(Duration::from_millis(400)).unwrap();
    server.finish();
    check_backlog_answers(clients, None);
}

#[test]
fn shutdown_accepts_the_backlog_with_two_loops() { group_backlog(2) }
#[test]
fn shutdown_accepts_the_backlog_with_four_loops() { group_backlog(4) }

#[test]
fn a_failed_listener_rearm_leaves_the_descriptor_available_to_retry() {
    use std::os::fd::{AsFd, OwnedFd};
    let _serial = SERIAL.lock().unwrap();
    let listener: OwnedFd = test_listener(9718).into();
    thread::spawn(move || rt::run(async move {
        // An existing watch makes a second EPOLL_CTL_ADD fail with EEXIST.
        rt::watch_listener(listener.as_fd()).unwrap();
        let Err((e, listener)) = rt::Io::retry_listener(listener) else { panic!("duplicate add succeeded") };
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        rt::unwatch(rt::epoll(), listener.as_raw_fd()).unwrap();
        rt::clear_listener_watch();
        let _listener = rt::Io::retry_listener(listener).unwrap();
        rt::stop_before_epoll();
    }).unwrap()).join().unwrap();
}

fn queued_when_shutdown_begins<const MANAGED: bool>() {
    use super::super::{HERE, Here, NO_TASK, open_group};
    use std::{io::{Read, Write}, os::unix::net::UnixStream, pin::pin, rc::Rc};
    let loops = if MANAGED { 2 } else { 1 };
    let _serial = SERIAL.lock().unwrap();
    let (mut client, socket) = UnixStream::pair().unwrap();
    let mut writer = client.try_clone().unwrap();
    socket.set_nonblocking(true).unwrap();
    let job = thread::spawn(move || {
        struct Stop;
        impl Drop for Stop { fn drop(&mut self) { signal_this_thread() } }
        async fn reply(_: &Req<'_>, _: &mut Ctx) -> Reply {
            Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"ok") }
        }
        rt::loops(loops);
        rt::run(async move {
            let _stop = Stop;
            let request = |fd, b, last| http::request(fd, b, last, http::Limits::default(), &reply);
            let socket = rt::Io::new(socket.into()).unwrap();
            let fd = socket.fd();
            if MANAGED {
                let listener = rt::Io::listener(test_listener(9703).into()).unwrap();
                let group = open_group(&listener, http::dispatch(request), 4096, 1).unwrap();
                HERE.with_borrow_mut(|h| *h = Some(Here { lane: group.roster[0].get().unwrap().clone(), group: group.clone(), index: 0, listener_task: NO_TASK }));
                OPEN.fetch_add(1, SeqCst);
                assert!(group.grow(true));
                assert_eq!(rt::running(), loops);
            }
            const GET: &[u8] = b"GET / HTTP/1.1\r\nHost: local\r\n\r\n";
            writer.write_all(GET).unwrap();
            let mut conn = pin!(http::conn::<_, MANAGED>(socket, Rc::new(request), false, rt::live()));
            poll_fn(|cx| {
                assert!(conn.as_mut().poll(cx).is_pending());
                // Poll both requests in one turn, with no epoll event to clear the dry flag.
                writer.write_all(GET).unwrap();
                rt::drain_before_epoll(fd);
                assert!(conn.as_mut().poll(cx).is_ready());
                Poll::Ready(())
            }).await;
        }).unwrap();
    });
    job.join().unwrap();
    let mut replies = String::new();
    client.read_to_string(&mut replies).expect("socket closed with an unread request");
    let (first, rest) = replies.split_once("\r\n\r\n").unwrap();
    assert!(first.starts_with("HTTP/1.1 200 ") && !first.contains("connection: close"));
    let (last, body) = rest.strip_prefix("ok").unwrap().split_once("\r\n\r\n").expect("missing shutdown reply");
    assert!(last.starts_with("HTTP/1.1 200 ") && last.lines().any(|line| line == "connection: close"));
    assert_eq!(body, "ok");
    assert_eq!(OPEN.load(SeqCst), 0);
}

#[test]
fn request_already_queued_at_shutdown_on_one_loop() { queued_when_shutdown_begins::<false>() }

#[test]
fn request_already_queued_at_shutdown_in_a_group() { queued_when_shutdown_begins::<true>() }

#[test]
fn timer_resumed_handler_stall_is_visible_to_a_free_loop() {
    let _serial = SERIAL.lock().unwrap();
    let server = Server::start(2, 9703, None);
    let mut clients = warm(&server, 2, 12);
    let mut busy = clients.pop().unwrap();
    reset();
    *TIMER.lock().unwrap() = None;
    MOVES.lock().unwrap().clear();
    TRACE_MOVES.store(true, SeqCst);
    send(&mut busy, "/timer-stall");
    await_condition(SHORT, || ACTIVE.load(SeqCst));
    let TimerSample { group, owner, turn } = TIMER.lock().unwrap().take().expect("timer did not resume in an HTTP group");
    assert_ne!(turn, 0, "a resumed timer was not marked active: {}", snapshot(&group));
    let deadline = Instant::now() + Duration::from_millis(60);
    let port = loop {
        let moves = MOVES.lock().unwrap();
        if let Some(&(_, _, port)) = moves.iter().find(|&&(from, active, _)| (from, active) == (owner, turn)) { break port; }
        assert!(Instant::now() < deadline, "no idle connection moved from loop {owner} on turn {turn}: {} moves={moves:?}", snapshot(&group));
        drop(moves);
        thread::yield_now();
    };
    let index = clients.iter().position(|c| c.get_ref().local_addr().unwrap().port() == port).unwrap();
    let mut waiting = clients.swap_remove(index);
    waiting.get_ref().set_read_timeout(Some(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))).unwrap();
    send(&mut waiting, "/");
    let ready = waiting.fill_buf().map(|b| !b.is_empty());
    let still_active = group.roster[owner].get().unwrap().turn() == turn;
    let active_snapshot = snapshot(&group);
    RELEASE.store(true, SeqCst);
    TRACE_MOVES.store(false, SeqCst);
    assert_eq!(read(&mut busy).0, 200);
    waiting.get_ref().set_read_timeout(Some(SHORT)).unwrap();
    let (status, got) = read(&mut waiting);
    drop((busy, waiting, clients));
    server.stop();
    assert!(matches!(ready, Ok(true)) && still_active, "idle connection stayed on busy loop {owner} for turn {turn}: {ready:?} {active_snapshot}");
    assert_eq!((status, got.as_str()), (200, if owner == 0 { "1 2" } else { "0 2" }), "{active_snapshot}");
}

#[test]
fn thread_directed_term_in_retiring_worker_drains_primary_work() {
    let _serial = SERIAL.lock().unwrap();
    let server = Server::start(2, 9714, None);
    reset();
    SIGNALLED.store(0, SeqCst);
    PRIMARY_DRAINING.store(false, SeqCst);
    // Start the request before growth so it stays on the primary. Keep it pending without a timer.
    let mut busy = connect(server.addr);
    send(&mut busy, "/hold-primary");
    await_condition(SHORT, || PRIMARY_REQUEST.lock().unwrap().is_some());
    let mut clients: Vec<_> = (0..6).map(|_| connect(server.addr)).collect();
    wait_for_loops(&mut clients, 2);
    on_loop(&mut clients, "/signal-at-end", true);
    let group = RETIRING_GROUP.lock().unwrap().take().unwrap();
    drop(clients);
    let worker = group.roster[1].get().unwrap();
    let deadline = Instant::now() + SHORT;
    while worker.count() != 0 {
        assert!(Instant::now() < deadline, "worker still has connections: {}", snapshot(&group));
        thread::yield_now();
    }
    let deadline = Instant::now() + Duration::from_millis(1500);
    while SIGNALLED.load(SeqCst) == 0 {
        assert!(Instant::now() < deadline, "worker did not raise SIGTERM before the deadline: {}", snapshot(&group));
        thread::yield_now();
    }
    assert_eq!(SIGNALLED.load(SeqCst), 2);
    let deadline = Instant::now() + SHORT;
    while !PRIMARY_DRAINING.load(SeqCst) {
        assert!(Instant::now() < deadline, "primary did not begin draining: {}", snapshot(&group));
        thread::yield_now();
    }
    assert_eq!(server.done.try_recv(), Err(mpsc::TryRecvError::Empty));
    RELEASE.store(true, SeqCst);
    PRIMARY_REQUEST.lock().unwrap().take().unwrap().wake();
    let (status, reply) = read(&mut busy);
    assert_eq!(status, 200);
    assert!(reply.starts_with("0 "), "reply came from another loop: {reply}");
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
    static WARM_SENT: AtomicBool = AtomicBool::new(false);
    fn signal_after_send() {
        // A request sent after drain begins may get a reset on a previously idle connection.
        await_condition(SHORT, || WARM_SENT.load(SeqCst));
        signal_this_thread();
    }
    let _serial = SERIAL.lock().unwrap();
    WARM_SENT.store(false, SeqCst);
    let server = Server::start(4, 9715, Some(signal_after_send));
    let mut busy = connect(server.addr);
    let mut warm = connect(server.addr);
    get(&mut busy, "/");
    // The first long turn only makes the loop look closer at the next.
    get(&mut warm, "/warm");
    reset();
    send(&mut busy, "/pending");
    send(&mut warm, "/warm");
    WARM_SENT.store(true, SeqCst);
    await_condition(SHORT, || ACTIVE.load(SeqCst));
    let (status, body) = read(&mut warm);
    assert_eq!(status, 200);
    assert_eq!(body.split_once(' ').unwrap().0, "0");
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

thread_local!(static STOP_AFTER_ACCEPT: Cell<bool> = const { Cell::new(false) });
pub(in super::super) fn after_accept(group: &Group) {
    if STOP_AFTER_ACCEPT.replace(false) { group.stop(0); rt::stop(); }
}

fn held_input_at_stop(inbox: bool) {
    use super::super::{Peer, Reservation, listen, open_group};
    use std::{io::{Read, Write}, os::unix::net::UnixStream};
    trait TestSocket: Read + Write {}
    impl TestSocket for UnixStream {}
    impl TestSocket for TcpStream {}

    let _serial = SERIAL.lock().unwrap();
    let listener = test_listener(9717);
    let timeout = Some(Duration::from_millis(650));
    let (mut client, parked) = if inbox {
        let (client, socket) = UnixStream::pair().unwrap();
        client.set_read_timeout(timeout).unwrap();
        socket.set_nonblocking(true).unwrap();
        (Box::new(client) as Box<dyn TestSocket>, Some(socket))
    } else {
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(timeout).unwrap();
        (Box::new(client) as Box<dyn TestSocket>, None)
    };
    const CRLF: &[u8] = &[13, 10];
    client.write_all(&[b"GET / HTTP/1.1", CRLF, b"Host: local", CRLF, CRLF].concat()).unwrap();
    let job = thread::spawn(move || {
        rt::loops(2);
        rt::run(async move {
            async fn reply(_: &Req<'_>, _: &mut Ctx) -> Reply {
                Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"kept") }
            }
            let handler = http::dispatch(|fd, b, last| http::request(fd, b, last, http::Limits::default(), &reply));
            let listener = rt::Io::listener(listener.into()).unwrap();
            let group = open_group(&listener, handler.clone(), 32, usize::from(!inbox)).unwrap();
            drop(listener);
            let lane = group.state().peer(0).lane.clone();
            if let Some(socket) = parked {
                OPEN.fetch_add(1, SeqCst);
                group.state().send(0, Socket { fd: socket.into(), reservation: Reservation, last: false, until: None });
                group.stop(0);
                rt::stop();
            } else {
                // Offer a destination to which the accept would have been handed off before stop.
                let mut peer = Peer::new(Arc::default(), 1);
                peer.waker = Some(Waker::noop().clone());
                group.state().peers.push(Some(peer));
                STOP_AFTER_ACCEPT.set(true);
            }
            listen(group, 0, &*handler()).await.unwrap();
            if !inbox { lane.remove(1); }
        }).unwrap();
    });
    let mut reply = Vec::new();
    let result = client.read_to_end(&mut reply);
    job.join().unwrap();
    assert!(result.is_ok(), "queued request was reset: {result:?}");
    let reply = std::str::from_utf8(&reply).unwrap();
    let crlf = std::str::from_utf8(CRLF).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 ") && reply.contains(&format!("{crlf}connection: close{crlf}"))
        && reply.ends_with(&format!("{crlf}{crlf}kept")), "{reply:?}");
    assert_eq!(OPEN.load(SeqCst), 0);
}

#[test]
fn shutdown_answers_a_request_queued_in_an_inbox() { held_input_at_stop(true) }
#[test]
fn shutdown_answers_a_request_accepted_as_stop_begins() { held_input_at_stop(false) }

#[test]
fn shutdown_closes_the_listener_while_a_loop_is_in_a_handler() {
    let _serial = SERIAL.lock().unwrap();
    let server = Server::start(4, 9717, None);
    let mut clients = warm(&server, 4, 12);
    let mut stalled = clients.pop().unwrap();
    reset();
    send(&mut stalled, "/descriptor-gate");
    await_condition(Duration::from_millis(150), || ACTIVE.load(SeqCst));
    assert_eq!(get(&mut clients[0], "/stop").1, 4);
    let deadline = Instant::now() + Duration::from_millis(200);
    let refused = loop {
        if TcpStream::connect_timeout(&server.addr, Duration::from_millis(10)).is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused) { break true }
        if Instant::now() >= deadline { break false }
        thread::yield_now();
    };
    RELEASE.store(true, SeqCst);
    assert_eq!(read(&mut stalled).0, 200);
    server.finish();
    assert!(refused, "the listener stayed open until the stalled handler was released");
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
                    http::serve_loops(test_listener(9708), http::Limits::default(), &route)).await;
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
        let mut client = connect(server.addr);
        let mut other = connect(server.addr);
        get(&mut other, "/");
        // The first long turn only makes the loop look closer at the next.
        get(&mut client, "/warm");
        reset();
        send(&mut client, "/descriptor-gate");
        await_condition(SHORT, || ACTIVE.load(SeqCst));
        // Fill the table while the sole loop is still in the handler. An accept waits in the kernel.
        let mut waiting = connect(server.addr);
        let mut taken = Vec::new();
        while let Ok(f) = std::fs::File::open("/dev/null") { taken.push(f) }
        let free = free.parse::<usize>().unwrap();
        for _ in 0..free { taken.pop(); }
        GROWTH.lock().unwrap().clear();
        TRACE_GROWTH.store(true, SeqCst);
        RELEASE.store(true, SeqCst);
        assert_eq!(read(&mut client), (200, "0 1".into()));
        let deadline = Instant::now() + SHORT;
        // The group now owns one listener. The worker needs its three loop fds and two wake copies.
        if free >= 5 {
            while get(&mut client, "/warm").1 == 1 {
                assert!(Instant::now() < deadline, "growth still required extra listener descriptors");
            }
            assert!(GROWTH.lock().unwrap().is_empty());
        } else {
            while GROWTH.lock().unwrap().is_empty() {
                assert!(Instant::now() < deadline, "no failed growth attempt: turn={:?}", SOLO_TURN.lock().unwrap());
                thread::yield_now();
            }
            assert_eq!(get(&mut client, "/"), (0, 1), "attempts: {:?}", GROWTH.lock().unwrap());
        }
        drop(taken);
        TRACE_GROWTH.store(false, SeqCst);
        get(&mut waiting, "/");
        let until = Instant::now() + Duration::from_millis(450);
        while get(&mut client, "/warm").1 == 1 { assert!(Instant::now() < until, "did not grow after pressure cleared: {:?}", GROWTH.lock().unwrap()); }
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

#[test]
fn a_retired_workers_dropped_logs_are_reported_by_the_primary() {
    use std::{io::{Read, Write}, process::{Command, Stdio}};
    const CHILD: &str = "MOTE_TEST_RETIRED_LOGS";
    const LINES: i64 = 100;
    if std::env::var_os(CHILD).is_some() {
        std::io::stdin().read_exact(&mut [0]).unwrap();
        rt::loops(2);
        rt::run(async {
            rt::start_loop(|| async {
                for _ in 0..LINES { crate::log::event("info", &"x".repeat(200), &[]); }
            }).unwrap();
            while rt::running() > 1 { rt::sleep(Duration::from_millis(1)).await }
            println!("\nretired");
            std::io::stdin().read_exact(&mut [0]).unwrap();
            crate::log::event("info", "primary still serving", &[]);
            signal_this_thread();
        }).unwrap();
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "http::parallel::tests::review::a_retired_workers_dropped_logs_are_reported_by_the_primary", "--nocapture"])
        .env(CHILD, "1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut errors = child.stderr.take().unwrap();
    let mut input = child.stdin.take().unwrap();
    unsafe extern "C" { fn fcntl(fd: i32, cmd: i32, ...) -> i32; }
    // SAFETY: F_SETPIPE_SZ takes one integer and errors owns the pipe descriptor.
    assert_eq!(unsafe { fcntl(errors.as_raw_fd(), 1031, 4096) }, 4096);
    input.write_all(&[1]).unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    assert!(output.by_ref().lines().any(|line| line.unwrap() == "retired"));
    let mut log = vec![0u8; 4096];
    let n = errors.read(&mut log).unwrap();
    assert!(n > 0);
    log.truncate(n);
    input.write_all(&[1]).unwrap();
    errors.read_to_end(&mut log).unwrap();
    assert!(child.wait().unwrap().success());
    let mut reports = 0;
    let mut whole = 0;
    for line in String::from_utf8(log).unwrap().lines() {
        let line: serde_json::Value = serde_json::from_str(line).unwrap();
        if line["msg"] == "log lines dropped" { reports += line["lines"].as_i64().unwrap() }
        else { whole += 1 }
    }
    assert!(reports > 0);
    assert_eq!(whole + reports, LINES + 1);
}
/// Loop 0 ends a turn within a millisecond of the last scan while loop 1 starts one. Whoever comes second has to see the
/// other: loop 0 waits for a short time only, or loop 1 wakes it. These are the engine's own functions, without sockets.
#[test]
#[ignore = "looks for a rare race for ten seconds"]
fn a_turn_that_ends_between_two_scans_watches_one_that_starts() {
    use super::super::{AtomicU64, HERE, Here, NO_TASK, Peer, State, WATCH, before_wait, begin_turn};
    use std::sync::{Arc, Barrier, Mutex, OnceLock};
    struct Count(AtomicUsize);
    impl std::task::Wake for Count { fn wake(self: Arc<Self>) { self.0.fetch_add(1, SeqCst); } }
    let roster: Box<[OnceLock<Arc<super::super::Lane>>]> = (0..2).map(|_| OnceLock::new()).collect();
    let peers = roster.iter().map(|cell| Some(Peer::new(cell.get_or_init(Arc::default).clone(), 1))).collect();
    let group = Arc::new(Group {
        limit: 2, max: 2, window: 3000000, count: AtomicUsize::new(2),
        state: Mutex::new(State { listener: None, peers, stop: None, last_grow: 1, sample_at: 1, last_reopen: None }),
        start: Box::new(|_, _| unreachable!()), roster, origin: Instant::now(), stop_tick: AtomicU64::new(0),
        // Never time for a scan here.
        scan_at: AtomicU64::new(u64::MAX), monitor: AtomicUsize::new(1), monitor_until: AtomicU64::new(0), watch_needed: AtomicBool::new(true),
    });
    let woken = Arc::new(Count(AtomicUsize::new(0)));
    for lane in &group.roster {
        let lane = lane.get().unwrap();
        lane.motion.listening.store(true, SeqCst);
        *lane.watch.lock().unwrap() = Some(woken.clone().into());
    }
    let (gate, over) = (Arc::new(Barrier::new(2)), Arc::new(AtomicBool::new(false)));
    let enter = |index: usize| HERE.set(Some(Here { group: group.clone(), lane: group.roster[index].get().unwrap().clone(), index, listener_task: NO_TASK }));
    let (mut rounds, mut missed) = (0u64, 0u64);
    thread::scope(|scope| {
        let (g, o) = (gate.clone(), over.clone());
        let enter = &enter;
        scope.spawn(move || {
            enter(1);
            let mut n = 0u64;
            loop {
                g.wait();
                if o.load(SeqCst) { break }
                for _ in 0..n * 31 % 257 { std::hint::spin_loop() }
                n += 1;
                WATCH.set(false);
                begin_turn(Instant::now());
                g.wait();
            }
            HERE.set(None);
        });
        enter(0);
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(10) {
            group.roster[1].get().unwrap().motion.turn.store(0, SeqCst);
            group.monitor.store(1, SeqCst);
            group.watch_needed.store(true, SeqCst);
            woken.0.store(0, SeqCst);
            let now = Instant::now();
            group.roster[0].get().unwrap().motion.turn.store(group.tick_at(now), SeqCst);
            gate.wait();
            for _ in 0..rounds * 17 % 263 { std::hint::spin_loop() }
            let wait = before_wait(now, now, -1);
            gate.wait();
            rounds += 1;
            missed += u64::from(wait < 0 && woken.0.load(SeqCst) == 0);
        }
        over.store(true, SeqCst);
        gate.wait();
        HERE.set(None);
    });
    eprintln!("{missed} of {rounds} turns began with nobody to watch them");
    assert_eq!(missed, 0);
}
