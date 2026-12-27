//! What the loops of a group share, and the wake of a watcher that waits without a deadline.
use super::{SERIAL, connect, get, signal_this_thread, test_listener};
use crate::{http::{self, Body, Ctx, Reply, Req}, rt};
use std::{sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst}, mpsc}, thread, time::{Duration, Instant}};

#[test]
fn a_panicking_growth_or_worker_end_hook_exits_the_process() {
    const CHILD: &str = "MOTE_TEST_PANICKING_HOOK";
    fn broken() { panic!("hook panic") }
    if let Ok(case) = std::env::var(CHILD) {
        rt::loops(2);
        if case == "growth" { rt::on_grow(broken) }
        rt::run(async {
            rt::start_loop(|| async { rt::on_end(broken) }).unwrap();
            while rt::running() > 1 { rt::sleep(Duration::from_millis(1)).await }
            super::signal_this_thread();
        }).unwrap();
        panic!("the runtime went on after a hook panicked");
    }
    for (case, expected) in [("growth", "growth callback panicked"), ("end", "runtime end callback panicked")] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", concat!(module_path!(), "::a_panicking_growth_or_worker_end_hook_exits_the_process").trim_start_matches("mote::"), "--nocapture"])
            .env(CHILD, case).output().unwrap();
        let err = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{case}: {err}");
        assert!(err.contains("HTTP loop failed") && err.contains(expected), "{case}: {err}");
    }
}

#[test]
fn job_loops_share_the_transfer_limits() {
    let (tx, rx) = mpsc::channel();
    let job = thread::spawn(move || {
        rt::loops(2);
        rt::run(async move {
            let mut held: Vec<_> = (0..3).map(|_| rt::Transfer::Upload.take(4).unwrap()).collect();
            let (a, b) = (std::sync::Arc::new(AtomicUsize::new(9)), std::sync::Arc::new(AtomicBool::new(false)));
            let (seen, go) = (a.clone(), b.clone());
            rt::start_loop(move || async move {
                let own: Vec<_> = (0..4).map_while(|_| rt::Transfer::Upload.take(4)).collect();
                seen.store(own.len(), SeqCst);
                while !go.load(SeqCst) { rt::sleep(Duration::from_millis(1)).await }
            }).unwrap();
            while a.load(SeqCst) == 9 { rt::sleep(Duration::from_millis(1)).await }
            let full = rt::Transfer::Upload.take(4).is_none();
            held.pop();
            let room = rt::Transfer::Upload.take(4).is_some();
            b.store(true, SeqCst);
            while rt::running() > 1 { rt::sleep(Duration::from_millis(1)).await }
            drop(held);
            // All free again, after the worker has gone with its own.
            let all = (0..5).map_while(|_| rt::Transfer::Upload.take(4)).collect::<Vec<_>>().len();
            tx.send((a.load(SeqCst), full, room, all)).unwrap();
            super::signal_this_thread();
        }).unwrap();
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), (1, true, true, 4));
    job.join().unwrap();
}

/// All workers drain with an open page each, so the watcher waits without a deadline. Then turns begin on them, while the
/// watcher scans or has just scanned. The engine's own functions again, with the threads of three loops.
#[test]
#[ignore = "looks for a rare race for twenty seconds"]
fn a_turn_on_a_draining_worker_wakes_a_watcher_without_a_deadline() {
    use super::super::{AtomicU64, Group, HERE, Here, NEED_MONITOR, NO_MONITOR, NO_TASK, Peer, State, WATCH, before_wait, begin_turn};
    use std::sync::{Arc, Barrier, Mutex, OnceLock};
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    struct Count(AtomicUsize);
    impl std::task::Wake for Count { fn wake(self: Arc<Self>) { self.0.fetch_add(1, SeqCst); } }
    let roster: Box<[OnceLock<Arc<super::super::Lane>>]> = (0..3).map(|_| OnceLock::new()).collect();
    let peers = roster.iter().map(|cell| Some(Peer::new(cell.get_or_init(Arc::default).clone(), 1))).collect();
    let group = Arc::new(Group {
        listener: std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap(), limit: 3, max: 9, window: 250_000, count: AtomicUsize::new(3),
        state: Mutex::new(State { peers, stop: None, last_grow: 1, sample_at: 1, last_reopen: None }),
        start: Box::new(|_, _| unreachable!()), roster, origin: Instant::now(), stop_tick: AtomicU64::new(0),
        scan_at: AtomicU64::new(0), monitor: AtomicUsize::new(NO_MONITOR), monitor_until: AtomicU64::new(0), watch_needed: AtomicBool::new(true),
    });
    let woken: Vec<_> = (0..3).map(|_| Arc::new(Count(AtomicUsize::new(0)))).collect();
    let lanes: Vec<_> = group.roster.iter().map(|l| l.get().unwrap().clone()).collect();
    for (i, lane) in lanes.iter().enumerate() {
        lane.motion.listening.store(true, SeqCst);
        *lane.watch.lock().unwrap() = Some(woken[i].clone().into());
        // An open page on each worker.
        if i > 0 { lane.motion.phase.store(super::super::DRAIN, SeqCst); lane.add(1); }
    }
    let (gate, over) = (Barrier::new(3), AtomicBool::new(false));
    let spread: u64 = std::env::var("SPREAD").map_or(199, |n| n.parse().unwrap());
    let (mut rounds, mut missed, mut forever, mut by_wake) = (0u64, 0u64, 0u64, 0u64);
    let enter = |index: usize| HERE.set(Some(Here { group: group.clone(), lane: lanes[index].clone(), index, listener_task: NO_TASK }));
    thread::scope(|scope| {
        for index in [1, 2] {
            let (enter, gate, over) = (&enter, &gate, &over);
            scope.spawn(move || {
                enter(index);
                let mut n = index as u64 * 7;
                loop {
                    gate.wait();
                    if over.load(SeqCst) { break }
                    n += 1;
                    for _ in 0..n * 31 % spread { std::hint::spin_loop() }
                    // Loop 2 sits out every other round.
                    if index == 1 || n.is_multiple_of(2) { WATCH.set(false); begin_turn(Instant::now()); }
                    gate.wait();
                }
                HERE.set(None);
            });
        }
        enter(0);
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(20) {
            for l in &lanes { l.motion.turn.store(0, SeqCst); }
            for w in &woken { w.0.store(0, SeqCst); }
            // What earlier turns and scans can have left: each kind of monitor, and that a wake is asked for.
            group.monitor.store([NO_MONITOR, 0, 1, 2, NEED_MONITOR][rounds as usize % 5], SeqCst);
            group.monitor_until.store(0, SeqCst);
            group.watch_needed.store(true, SeqCst);
            group.scan_at.store(if rounds % 3 == 0 { u64::MAX } else { 0 }, SeqCst);
            let now = Instant::now();
            lanes[0].motion.turn.store(group.tick_at(now), SeqCst);
            gate.wait();
            for _ in 0..rounds * 17 % (spread + 6) { std::hint::spin_loop() }
            let mut wait = before_wait(now, now, -1);
            gate.wait();
            forever += u64::from(wait < 0);
            if wait < 0 && woken[0].0.load(SeqCst) > 0 {
                by_wake += 1;
                // The wake is seen inside the cooldown, or with a scan.
                group.scan_at.store(if rounds % 2 == 0 { u64::MAX } else { 0 }, SeqCst);
                let now = Instant::now();
                wait = before_wait(now, now, -1);
            }
            rounds += 1;
            // A worker that does nothing can have been chosen and woken instead.
            let other = group.monitor.load(SeqCst);
            let elsewhere = (1..3).contains(&other) && lanes[other].turn() == 0 && woken[other].0.load(SeqCst) > 0;
            // A few ms more only say that this thread was off the processor inside before_wait.
            if !(0..=4).contains(&wait) && !elsewhere {
                eprintln!("round {rounds}: waits {wait} ms, monitor {other}, turns {:?}, woken {:?}", lanes.iter().map(|l| l.turn()).collect::<Vec<_>>(), woken.iter().map(|w| w.0.load(SeqCst)).collect::<Vec<_>>());
                missed += u64::from(!(0..100).contains(&wait));
            }
        }
        over.store(true, SeqCst);
        gate.wait();
        HERE.set(None);
    });
    eprintln!("{rounds} rounds, {forever} waits without a deadline, {by_wake} of them woken, {missed} with nobody to watch");
    assert_eq!(missed, 0);
}

unsafe extern "C" {
    fn sched_getaffinity(pid: i32, size: usize, set: *mut [u64; 16]) -> i32;
    fn sched_setaffinity(pid: i32, size: usize, set: *const [u64; 16]) -> i32;
    fn sched_yield() -> i32;
}
/// Milliseconds this thread was ready to run and had no CPU.
fn without_a_cpu() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat").unwrap().split(' ').nth(1).unwrap().parse::<u64>().unwrap() / 1_000_000
}
/// Keeps this thread and those it starts on one CPU.
fn pin() {
    let mut set = [0u64; 16];
    // SAFETY: the set is live and its size is given.
    assert_eq!(unsafe { sched_getaffinity(0, 128, &mut set) }, 0);
    let word = set.iter().position(|w| *w != 0).unwrap();
    let mut one = [0u64; 16];
    one[word] = 1 << set[word].trailing_zeros();
    // SAFETY: as above, and the CPU is one this thread may use.
    assert_eq!(unsafe { sched_setaffinity(0, 128, &one) }, 0);
}
/// Loses the CPU to another thread for six milliseconds, uses next to none itself and never blocks.
fn lose_the_cpu() {
    let done = Arc::new(AtomicBool::new(false));
    thread::spawn({ let done = done.clone(); move || while !done.load(SeqCst) { std::hint::spin_loop() } });
    let (start, since) = (without_a_cpu(), Instant::now());
    while without_a_cpu() < start + 6 && since.elapsed() < Duration::from_millis(500) {
        // SAFETY: no arguments.
        unsafe { sched_yield(); }
    }
    done.store(true, SeqCst);
}

/// On a busy machine a loop with hardly any work is often put aside for some milliseconds in the middle of a turn.
/// That is no reason for another loop, which would stay for the whole quiet window. A handler that blocks is one.
#[test]
fn a_loop_that_lost_its_cpu_starts_no_worker_and_one_that_blocks_does() {
    async fn reply(req: &Req<'_>, ctx: &mut Ctx) -> Reply {
        match req.path {
            "/lost" => lose_the_cpu(),
            "/blocks" => thread::sleep(Duration::from_millis(6)),
            "/shutdown" => signal_this_thread(),
            _ => {}
        }
        ctx.out.extend_from_slice(format!("0 {}", rt::running()).as_bytes());
        Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
    }
    let _serial = SERIAL.lock().unwrap();
    let listener = test_listener(9703);
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        pin();
        rt::loops(2);
        rt::run(async move { http::serve_loops(listener, http::Limits::default(), &reply).await.unwrap() }).unwrap();
    });
    let mut clients = [connect(addr), connect(addr)];
    for c in &mut clients { get(c, "/"); }
    // The first round is the server before it ever grew, the second is one that is back at one loop.
    for round in ["first", "second"] {
        for i in 0..10 {
            get(&mut clients[i % 2], "/lost");
            assert_eq!(get(&mut clients[(i + 1) % 2], "/").1, 1, "{round} round: request {i} lost its CPU and started a worker");
        }
        assert!((0..20).any(|i| { get(&mut clients[i % 2], "/blocks"); get(&mut clients[i % 2], "/").1 == 2 }), "{round} round: no worker for a handler that blocks");
        let until = Instant::now() + Duration::from_secs(1);
        while get(&mut clients[0], "/").1 == 2 { assert!(Instant::now() < until, "{round} round: the worker stayed"); thread::sleep(Duration::from_millis(10)); }
    }
    get(&mut clients[0], "/shutdown");
    server.join().unwrap();
}
