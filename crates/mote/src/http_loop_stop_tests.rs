//! rt::stop() from handlers, tasks, destructors and hooks, with signals, retirement and growth. STEPS=n runs more cases.
use super::{OPEN, SERIAL, connect, get, read, send};
use crate::{http::{self, Body, Ctx, Reply, Req}, rt};
use std::{cell::Cell, io::BufRead, net::{SocketAddr, TcpListener, TcpStream},
    sync::{atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst}, mpsc::{self, Receiver}},
    thread::{self, JoinHandle}, time::{Duration, Instant}};

type Client = std::io::BufReader<TcpStream>;
/// Long enough for a busy machine. Only what never comes is a fault, or what needs the four seconds of a drain.
const SOON: Duration = Duration::from_secs(3);
static ENDED: AtomicUsize = AtomicUsize::new(0);
thread_local!(static PRIMARY: Cell<bool> = const { Cell::new(false) });

#[track_caller]
fn await_condition(time: Duration, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + time;
    while !condition() {
        assert!(Instant::now() < deadline, "condition did not arrive within {time:?}");
        thread::yield_now();
    }
}
fn end() { ENDED.fetch_add(1, SeqCst); }

async fn route(req: &Req<'_>, ctx: &mut Ctx) -> Reply {
    match req.path {
        "/warm" => {
            let end = Instant::now() + Duration::from_millis(7);
            while Instant::now() < end { std::hint::spin_loop() }
        }
        "/hang" => std::future::poll_fn(|_| if rt::draining() { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }).await,
        "/spin-hang" => { spin(Duration::from_millis(7)); std::future::poll_fn(|_| if rt::draining() { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }).await }
        "/stop-now" => { rt::stop(); rt::stop(); rt::sleep(Duration::from_millis(50)).await; }
        "/stop-at-end" if !PRIMARY.get() => rt::on_end(rt::stop),
        "/page" => return Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Stream(Box::pin(std::future::pending())) },
        _ => {}
    }
    ctx.out.extend_from_slice(format!("{} {}", usize::from(!PRIMARY.get()), rt::running()).as_bytes());
    Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
}
fn listener() -> TcpListener {
    let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    l.set_nonblocking(true).unwrap();
    l
}
struct Server { addr: SocketAddr, job: JoinHandle<()>, done: Receiver<()> }
impl Server {
    fn start(limit: usize, grow: Option<fn()>) -> Self {
        let l = listener();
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
        self.done.recv_timeout(SOON).expect("runtime did not drain");
        self.job.join().unwrap();
        assert_eq!(OPEN.load(SeqCst), 0);
    }
}
fn warm(server: &Server, limit: usize, count: usize) -> Vec<Client> {
    let mut first = connect(server.addr);
    assert_eq!(get(&mut first, "/"), (0, 1));
    let mut clients: Vec<_> = (1..count).map(|_| connect(server.addr)).chain([first]).collect();
    for c in &mut clients { get(c, "/"); }
    let deadline = Instant::now() + SOON;
    loop {
        for c in &mut clients {
            if get(c, "/warm").1 == limit { return clients }
        }
        assert!(Instant::now() < deadline, "did not start {limit} loops");
    }
}
fn find_owner(clients: &mut [Client], worker: bool) -> usize { on_loop(clients, "/", worker) }
fn on_loop(clients: &mut [Client], route: &str, worker: bool) -> usize {
    let deadline = Instant::now() + SOON;
    loop {
        if let Some(i) = clients.iter_mut().position(|c| get(c, route).0 == usize::from(worker)) { return i }
        assert!(Instant::now() < deadline, "missing loop for client");
    }
}

/// Runs one test of this file again in a child that has SIGTERM blocked from its first thread on.
fn child(test: &str, key: &str, case: &str) -> std::process::Command {
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    // SAFETY: only signal calls between fork and exec, on a set that is initialized first.
    unsafe { std::os::unix::process::CommandExt::pre_exec(&mut c, || {
        let mut set = std::mem::zeroed();
        crate::sys::sigemptyset(&mut set);
        crate::sys::sigaddset(&mut set, crate::sys::SIGTERM);
        crate::sys::sigprocmask(crate::sys::SIG_BLOCK, &set, std::ptr::null_mut());
        Ok(())
    }); }
    let name = format!("{}::{test}", module_path!().trim_start_matches("mote::"));
    c.args(["--exact", &name, "--include-ignored", "--nocapture"]).env(key, case);
    c
}
fn complaint(o: &std::process::Output) -> String {
    let err = String::from_utf8_lossy(&o.stderr);
    format!("{:?} {}", o.status, err.lines().filter(|l| !l.contains("\"request\"")).take(4).collect::<Vec<_>>().join(" | "))
}
fn threads() -> Vec<i32> { std::fs::read_dir("/proc/self/task").unwrap().filter_map(|t| t.ok()?.file_name().to_str()?.parse().ok()).collect() }
fn loop_threads() -> Vec<i32> {
    threads().into_iter().filter(|t| std::fs::read_to_string(format!("/proc/self/task/{t}/comm")).is_ok_and(|n| n.trim() == "mote-loop")).collect()
}
fn term_process() {
    // SAFETY: a plain signal to this process.
    unsafe { unsafe extern "C" { fn kill(pid: i32, signal: i32) -> i32; } kill(std::process::id() as i32, 15); }
}
/// Runs a test again in one child for each case, four at a time. All must end well. Returns what each printed.
fn children(test: &str, key: &str, cases: impl Iterator<Item = String> + Send) -> Vec<String> {
    let cases = std::sync::Mutex::new(cases);
    let (mut bad, mut seen) = (Vec::new(), Vec::new());
    thread::scope(|scope| {
        let work = || std::iter::from_fn(|| cases.lock().unwrap().next()).map(|case| (child(test, key, &case).output().unwrap(), case)).collect::<Vec<_>>();
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(work)).collect();
        for (o, case) in threads.into_iter().flat_map(|t| t.join().unwrap()) {
            if o.status.code() != Some(0) { bad.push(format!("{case}: {}", complaint(&o))) }
            seen.push(String::from_utf8_lossy(&o.stdout).into_owned());
        }
    });
    assert!(bad.is_empty(), "{bad:#?}");
    seen
}
fn steps(usual: u64) -> std::ops::Range<u64> { 0..std::env::var("STEPS").map_or(usual, |n| n.parse().unwrap()) }
fn ends_whole(server: Server) {
    server.done.recv_timeout(SOON).expect("runtime did not end");
    server.job.join().unwrap();
    assert_eq!(OPEN.load(SeqCst), 0);
    let end = Instant::now() + SOON;
    while !loop_threads().is_empty() { assert!(Instant::now() < end, "a worker outlived the runtime"); }
}
fn spin(d: Duration) { let t = Instant::now(); while t.elapsed() < d { std::hint::spin_loop() } }

/// A server whose load window is short, so that its workers drain, reopen and retire many times a second.
fn hasty(limit: usize, window: Duration) -> Server {
    let l = listener();
    let addr = l.local_addr().unwrap();
    let (tx, done) = mpsc::channel();
    let job = thread::spawn(move || {
        PRIMARY.set(true);
        super::LOAD_WINDOW.set(Some(window.as_micros() as u64));
        rt::loops(limit);
        rt::run(async move { http::serve_loops(l, http::Limits::default(), &route).await.unwrap() }).unwrap();
        tx.send(()).unwrap();
    });
    Server { addr, job, done }
}
/// One client thread: requests on kept sockets, some of them long, sockets that come and go, and open pages.
/// Returns the requests, the slowest one, and how many got no answer. Those are allowed only once OVER is set.
static OVER: AtomicBool = AtomicBool::new(false);
fn customers(addr: SocketAddr, seed: u64, span: Duration) -> (usize, Duration, usize) {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut dice = move |n: u64| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x % n };
    let open = || {
        let c = TcpStream::connect(addr).ok()?;
        c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        c.set_nodelay(true).unwrap();
        Some(Client::new(c))
    };
    let mut kept: Vec<Client> = (0..5).filter_map(|_| open()).collect();
    let mut pages = std::collections::VecDeque::new();
    let begin = Instant::now();
    let (mut n, mut worst, mut unanswered) = (0, Duration::ZERO, 0);
    while begin.elapsed() < span && !kept.is_empty() {
        // 60 ms of load, then 90 ms with little.
        let load = begin.elapsed().as_millis() % 150 < 60;
        let i = dice(kept.len() as u64) as usize;
        let page = dice(40) == 0;
        let path = if page { "/page" } else if load && dice(3) == 0 { "/warm" } else { "/" };
        let sent = Instant::now();
        use std::io::Write;
        let ok = write!(kept[i].get_mut(), "GET {path} HTTP/1.1\r\nHost: a\r\n\r\n").is_ok();
        n += 1;
        let mut line = String::new();
        let got = kept[i].read_line(&mut line);
        if !ok || !line.starts_with("HTTP/1.1 200") {
            assert!(OVER.load(SeqCst), "{path} on a kept socket got {line:?} {got:?} after {:?}", sent.elapsed());
            unanswered += 1;
            break;
        }
        worst = worst.max(sent.elapsed());
        let mut len = 0;
        loop {
            line.clear();
            kept[i].read_line(&mut line).unwrap();
            if line == "\r\n" { break }
            if let Some(l) = line.strip_prefix("content-length: ") { len = l.trim().parse().unwrap() }
        }
        std::io::Read::read_exact(&mut kept[i], &mut vec![0; len]).unwrap();
        if page { pages.push_back(kept.swap_remove(i)); if pages.len() > 2 { pages.pop_front(); } }
        else if dice(30) == 0 { kept.swap_remove(i); }
        while kept.len() < 5 { match open() { Some(c) => kept.push(c), None => { assert!(OVER.load(SeqCst)); break } } }
        if !load { thread::sleep(Duration::from_micros(500 + dice(4000))); }
    }
    (n, worst, unanswered)
}

static GREW: AtomicUsize = AtomicUsize::new(0);
static ASKED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
fn stop_at_second_growth() {
    if GREW.fetch_add(1, SeqCst) == 1 { *ASKED.lock().unwrap() = Some(Instant::now()); rt::stop() }
}
/// The second time the server grows from the end of a turn, not from a task. The loop must not wait with the stop queued.
#[test]
#[ignore = "waits for the three quiet seconds of a retirement"]
fn stop_in_a_later_growth_hook_is_heard_at_once() {
    const CHILD: &str = "MOTE_TEST_REVIEW_REGROW";
    if std::env::var(CHILD).is_ok() {
        let l = listener();
        let addr = l.local_addr().unwrap();
        let (tx, done) = mpsc::channel();
        let job = thread::spawn(move || {
            PRIMARY.set(true);
            super::LOAD_WINDOW.set(Some(3_000_000));
            rt::loops(2);
            rt::on_grow(stop_at_second_growth);
            rt::run(async move { http::serve_loops(l, http::Limits::default(), &route).await.unwrap() }).unwrap();
            tx.send(()).unwrap();
        });
        let server = Server { addr, job, done };
        let mut clients = warm(&server, 2, 2);
        await_condition(Duration::from_secs(12), || loop_threads().is_empty());
        // Both sockets have a handler that waits for something else, so no loop takes one and nothing else happens.
        send(&mut clients[1], "/hang");
        thread::sleep(Duration::from_millis(20));
        send(&mut clients[0], "/spin-hang");
        await_condition(SOON, || ASKED.lock().unwrap().is_some());
        server.done.recv_timeout(SOON).expect("runtime did not end");
        println!("\nheard after {}", ASKED.lock().unwrap().unwrap().elapsed().as_millis());
        std::process::exit(0);
    }
    let seen = children("stop_in_a_later_growth_hook_is_heard_at_once", CHILD, steps(16).map(|n| n.to_string()));
    let mut heard: Vec<u64> = seen.iter().map(|out| out.lines().find_map(|l| l.strip_prefix("heard after ")).unwrap().parse().unwrap()).collect();
    heard.sort_unstable();
    assert!(heard.iter().all(|&ms| ms < 500), "ms from rt::stop() to the end of rt::run: {heard:?}");
}

#[test]
fn a_handler_that_stops_the_group_still_answers() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for worker in [false, true] {
        let server = Server::start(4, None);
        let mut clients = warm(&server, 4, 8);
        let i = find_owner(&mut clients, worker);
        send(&mut clients[i], "/stop-now");
        assert_eq!(read(&mut clients[i]).0, 200);
        drop(clients);
        server.finish();
    }
}

#[test]
fn stop_during_draining_growth_and_a_signal_ends_whole() {
    const CHILD: &str = "MOTE_TEST_REVIEW_STOP";
    if let Ok(case) = std::env::var(CHILD) {
        let n: Vec<u64> = case.split(' ').map(|n| n.parse().unwrap()).collect();
        let server = hasty(4, Duration::from_millis(15));
        let addr = server.addr;
        let mut clients = warm(&server, 4, 8);
        let (how, step) = (n[0], n[1]);
        if how == 2 { for c in &mut clients { get(c, "/stop-at-end"); } }
        if how != 2 { OVER.store(false, SeqCst) } else { OVER.store(true, SeqCst) }
        drop(clients);
        let customers: Vec<_> = (1..=4).map(|i| thread::spawn(move || customers(addr, step + i, Duration::from_secs(5)))).collect();
        thread::sleep(Duration::from_millis(20) + Duration::from_micros(step * 1613 % 300_000));
        OVER.store(true, SeqCst);
        // 0: from a handler. 1: that and a signal. 2: from the end hook of the first worker that retires.
        if how < 2 && let Ok(mut c) = TcpStream::connect(addr) {
            use std::io::Write;
            let _ = c.write_all(b"GET /stop-now HTTP/1.1\r\nHost: a\r\n\r\n");
            if how == 1 { spin(Duration::from_micros(step * 37 % 400)); term_process() }
            c.set_read_timeout(Some(SOON)).unwrap();
            let mut b = [0; 12];
            let got = std::io::Read::read_exact(&mut c, &mut b);
            if how == 0 { assert!(got.is_ok() && &b == b"HTTP/1.1 200", "{got:?} {b:?}") }
        }
        for c in customers { c.join().unwrap(); }
        ends_whole(server);
        std::process::exit(0);
    }
    let cases = steps(4).flat_map(|step| (0..3).map(move |how| format!("{how} {}", step * 17)));
    eprintln!("{} shutdowns", children("stop_during_draining_growth_and_a_signal_ends_whole", CHILD, cases).len());
}

/// Loops that start loops, and stop() from any of them, their tasks' destructors or their end hooks.
#[test]
fn stop_among_jobs_that_start_jobs_ends_whole() {
    const CHILD: &str = "MOTE_TEST_REVIEW_STOP_JOBS";
    static HOW: AtomicUsize = AtomicUsize::new(0);
    static LEFT: AtomicUsize = AtomicUsize::new(0);
    struct Last;
    impl Drop for Last { fn drop(&mut self) { rt::stop() } }
    fn turn() -> bool { LEFT.fetch_sub(1, SeqCst) == 1 }
    fn hook() { if HOW.load(SeqCst) == 3 && !PRIMARY.get() && turn() { rt::stop() } }
    fn grow() { thread::sleep(Duration::from_millis(1)); if HOW.load(SeqCst) == 4 && turn() { rt::stop(); rt::stop() } }
    fn more(depth: usize) {
        rt::spawn(async move {
            while !rt::draining() {
                let _ = rt::start_loop(move || async move {
                    if depth < 3 { more(depth + 1) }
                    match HOW.load(SeqCst) {
                        0 if turn() => rt::stop(),
                        1 if turn() => { let last = Last; rt::spawn(async move { let _last = last; std::future::pending().await }) }
                        2 if turn() => { rt::stop(); term_process() }
                        _ => {}
                    }
                    let _live = rt::live();
                    rt::sleep(Duration::from_micros(700 * depth as u64)).await;
                });
                rt::sleep(Duration::from_micros(300)).await;
            }
        });
    }
    if let Ok(case) = std::env::var(CHILD) {
        let n: Vec<usize> = case.split(' ').map(|n| n.parse().unwrap()).collect();
        HOW.store(n[0], SeqCst);
        LEFT.store(n[1], SeqCst);
        let limit = n[2];
        let (tx, done) = mpsc::channel();
        let job = thread::spawn(move || {
            PRIMARY.set(true);
            rt::loops(limit);
            rt::on_grow(grow);
            rt::on_end(end);
            rt::on_end(hook);
            rt::run(async { more(0) }).unwrap();
            tx.send(ENDED.load(SeqCst)).unwrap();
        });
        let left = done.recv_timeout(SOON).expect("the runtime hangs");
        job.join().unwrap();
        thread::sleep(Duration::from_millis(50));
        assert_eq!((ENDED.load(SeqCst), loop_threads().len()), (left, 0));
        std::process::exit(0);
    }
    let cases = steps(2).flat_map(|step| (0..5).flat_map(move |how| [2, 8].map(|limit| format!("{how} {} {limit}", 1 + step * 7 % 40))));
    eprintln!("{} shutdowns", children("stop_among_jobs_that_start_jobs_ends_whole", CHILD, cases).len());
}
