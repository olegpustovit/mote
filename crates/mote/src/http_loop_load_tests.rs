use super::*;

const WINDOW: Duration = Duration::from_secs(3);
const LATENCY: Duration = Duration::from_millis(50);
pub(super) static GROUP: Mutex<Option<Arc<Group>>> = Mutex::new(None);
static HELD: Mutex<Option<(usize, usize, Waker)>> = Mutex::new(None);
static PIPELINE_GROW: Mutex<Option<Instant>> = Mutex::new(None);

fn pipeline_grew() { *PIPELINE_GROW.lock().unwrap() = Some(Instant::now()); }

pub(super) async fn hold_worker(lane: usize, client: usize) {
    poll_fn(|cx| {
        let mut held = HELD.lock().unwrap();
        if RELEASE.load(Relaxed) || held.as_ref().is_some_and(|(id, _, _)| *id != client) { return Poll::Ready(()) }
        *held = Some((client, lane, cx.waker().clone()));
        Poll::Pending
    }).await
}

fn start(limit: usize) -> (SocketAddr, JoinHandle<()>, Vec<BufReader<TcpStream>>, Arc<Group>) {
    start_with_window(limit, WINDOW)
}

fn start_with_window(limit: usize, window: Duration) -> (SocketAddr, JoinHandle<()>, Vec<BufReader<TcpStream>>, Arc<Group>) {
    GROWS.store(0, Relaxed);
    let (addr, server) = server_with_window(limit, 9703, None, window);
    let mut clients: Vec<_> = (0..8).map(|_| connect(addr)).collect();
    grow(&mut clients, limit);
    get(&mut clients[0], "/load-group");
    let group = GROUP.lock().unwrap().take().unwrap();
    (addr, server, clients, group)
}

fn grow(clients: &mut [BufReader<TcpStream>], limit: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        for c in &mut *clients { if get(c, "/grow").1 == limit { return } }
        assert!(Instant::now() < deadline, "did not start {limit} loops");
    }
}

fn stop(addr: SocketAddr, server: JoinHandle<()>) {
    get(&mut connect(addr), "/shutdown");
    server.join().unwrap();
    assert_eq!(OPEN.load(Relaxed), 0);
}

fn work(clients: &mut [BufReader<TcpStream>], span: Duration, cadence: Duration, path: &str, check: impl Fn(usize)) -> Duration {
    let start = Instant::now();
    let mut at = start;
    let mut worst = Duration::ZERO;
    let len = clients.len();
    for i in 0.. {
        if at >= start + span { break }
        thread::sleep(at.saturating_duration_since(Instant::now()));
        let sent = Instant::now();
        let (_, count) = get(&mut clients[i % len], path);
        worst = worst.max(sent.elapsed());
        check(count);
        at += cadence;
    }
    worst
}

fn live_page(client: &mut BufReader<TcpStream>) -> usize {
    send(client, "/live-page");
    let mut line = String::new();
    client.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 200 "), "{line:?}");
    let mut owner = None;
    loop {
        line.clear();
        assert_ne!(client.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" { return owner.unwrap() }
        if let Some(lane) = line.strip_prefix("x-loop: ") { owner = Some(lane.trim().parse().unwrap()); }
    }
}

fn wait_for(deadline: Instant, why: &str, check: impl Fn() -> bool) {
    while !check() {
        assert!(Instant::now() < deadline, "{why}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn pipelined_requests_give_an_ordinary_client_a_turn() {
    let _serial = SERIAL.lock().unwrap();
    let growth_limit = Duration::from_secs(1);
    let mut measurements = Vec::new();
    for limit in [1, 2] {
        PIPELINE_GROW.lock().unwrap().take();
        let listener = test_listener(9703);
        let addr = listener.local_addr().unwrap();
        let (start, go) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            go.recv().unwrap();
            rt::loops(limit);
            rt::on_grow(pipeline_grew);
            rt::run(async move { http::serve_loops(listener, http::Limits::default(), &route).await.unwrap() }).unwrap();
        });
        let pipeline = b"GET /work?2000 HTTP/1.1\r\nHost: local\r\n\r\n".repeat(32);
        let pipe = || {
            let mut client = connect(addr);
            client.get_mut().write_all(&pipeline).unwrap();
            client
        };
        // Put the ordinary request last in the listener's first batch of 32 accepts.
        let mut pipes: Vec<_> = (0..31).map(|_| pipe()).collect();
        let mut ordinary = connect(addr);
        ordinary.get_mut().set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        send(&mut ordinary, "/");
        pipes.push(pipe());
        let began = Instant::now();
        start.send(()).unwrap();
        assert_eq!(read(&mut ordinary).0, 200);
        let ordinary_delay = began.elapsed();
        while limit > 1 && PIPELINE_GROW.lock().unwrap().is_none() && began.elapsed() < growth_limit { thread::sleep(Duration::from_millis(1)); }
        let growth = PIPELINE_GROW.lock().unwrap().map(|at| at - began);
        measurements.push((limit, ordinary_delay, growth));
        drop(pipes);
        stop(addr, server);
    }
    eprintln!("pipelined workload (limit, ordinary reply, first growth): {measurements:?}");
    // One turn is about 64 ms of CPU work. Without yielding, it takes about two seconds before the ordinary reply.
    // Leave room for scheduling delays when builds run alongside the test.
    for (limit, ordinary, growth) in measurements {
        assert!(ordinary < Duration::from_millis(500), "{limit} loops: ordinary response took {ordinary:?}");
        if limit > 1 { assert!(growth.is_some_and(|delay| delay < growth_limit), "growth took {growth:?}"); }
    }
}

#[test]
#[ignore = "uses production load windows with one streaming client on every loop"]
fn a_burst_reopens_draining_workers_with_live_pages() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [2, 4] {
        let (addr, server, mut clients, group) = start(limit);
        for cycle in 0..2 {
            if cycle != 0 {
                clients = (0..8).map(|_| connect(addr)).collect();
                grow(&mut clients, limit);
            }
            let mut pages: Vec<_> = (0..limit).map(|_| None).collect();
            for mut c in clients.drain(..) {
                let i = live_page(&mut c);
                pages[i].get_or_insert(c);
            }
            let deadline = Instant::now() + Duration::from_secs(1);
            while pages.iter().any(Option::is_none) {
                assert!(Instant::now() < deadline, "did not start a live page on every loop");
                let mut c = connect(addr);
                let i = live_page(&mut c);
                pages[i].get_or_insert(c);
            }
            wait_for(Instant::now() + WINDOW * 2, "workers did not drain before the burst", || {
                (1..limit).all(|i| group.roster[i].get().unwrap().motion.phase.load(Relaxed) == DRAIN)
            });
            RELEASE.store(false, Relaxed);
            STALLED.store(false, Relaxed);
            let mut slow = connect(addr);
            send(&mut slow, "/stall");
            let started = Instant::now();
            let deadline = started + Duration::from_millis(200);
            wait_for(deadline, "the primary did not start the stall", || STALLED.load(std::sync::atomic::Ordering::Acquire));
            assert_eq!(STALLED_LANE.load(Relaxed), 0);
            let mut burst = Vec::new();
            let mut seen = 1u64; // The stalled request is running on the primary.
            while seen.count_ones() as usize != limit {
                assert!(Instant::now() < deadline, "the burst reached only lanes {seen:b}");
                let mut c = connect(addr);
                c.get_mut().set_read_timeout(Some(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))).unwrap();
                let (lane, count) = get(&mut c, "/");
                assert_eq!(count, limit);
                assert_ne!(lane, 0, "a request waited for the stalled primary");
                seen |= 1 << lane;
                burst.push(c);
            }
            assert!(Instant::now() < deadline);
            assert!((1..limit).all(|i| !group.roster[i].get().unwrap().draining()));
            assert_eq!(GROWS.load(Relaxed), cycle + 1, "created a new group while reusing workers");
            eprintln!("{limit} loops, cycle {cycle}, every draining worker answered by {:?}", started.elapsed());
            RELEASE.store(true, Relaxed);
            assert_eq!(read(&mut slow).0, 200);
            drop((pages, burst, slow));
            wait_for(Instant::now() + WINDOW * 2, "workers did not retire after pages closed", || group.count.load(Relaxed) == 1);
        }
        stop(addr, server);
    }
}

#[test]
fn the_load_sample_uses_all_lanes_and_leaves_a_long_turn_alone() {
    let lanes: Vec<_> = (0..4).map(|_| Arc::<Lane>::default()).collect();
    let mut state = State { listener: None, peers: lanes.iter().map(|l| Some(Peer::new(l.clone(), 1))).collect(), stop: None, last_grow: 1, sample_at: 1, last_reopen: None };
    let window = micros(WINDOW);
    for lane in &lanes { lane.motion.busy.store(450_000, Relaxed) }
    assert!(!state.light(window, window));
    assert!(!state.light(window + 1, window)); // Four lanes used 60% of one core.
    lanes[0].motion.turn.store(2 * window - 100_000, SeqCst);
    assert!(!state.light(2 * window + 1, window));
    lanes[0].motion.turn.store(0, SeqCst);
    for lane in &lanes { lane.motion.busy.store(200_000, Relaxed) }
    assert!(state.light(3 * window + 1, window));
}

#[test]
fn a_draining_worker_hands_back_the_reservation_with_its_socket() {
    let _serial = SERIAL.lock().unwrap();
    let (_, server, mut clients, group) = start_with_window(2, QUIET);
    RELEASE.store(false, Relaxed);
    for (i, c) in clients.iter_mut().enumerate() { send(c, &format!("/hold-worker?{i}")); }
    let deadline = Instant::now() + Duration::from_secs(1);
    wait_for(deadline, "a worker did not start a request", || HELD.lock().unwrap().is_some());
    let (client, lane, wake) = HELD.lock().unwrap().clone().unwrap();
    let mut held = clients.swap_remove(client);
    drop(clients);
    let worker = group.roster[lane].get().unwrap();
    wait_for(deadline, "the worker did not drain with only the started request", || {
        worker.motion.phase.load(Relaxed) == DRAIN && OPEN.load(Relaxed) == 1
    });
    RELEASE.store(true, Relaxed);
    wake.wake();
    assert_eq!(read(&mut held).0, 200);
    assert_eq!(get(&mut held, "/").0, 0);
    let still_open = OPEN.load(Relaxed);
    HELD.lock().unwrap().take();
    get(&mut held, "/shutdown");
    server.join().unwrap();
    assert_eq!(still_open, 1);
    assert_eq!(OPEN.load(Relaxed), 0);
}

#[test]
#[ignore = "uses production load windows on real TCP connections"]
fn a_request_a_second_on_each_kept_socket_still_retires_workers() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [2, 4] {
        let (addr, server, mut clients, group) = start(limit);
        let start = Instant::now();
        let mut retired = None;
        let mut worst = Duration::ZERO;
        for round in 0..7 {
            thread::sleep((start + Duration::from_secs(round)).saturating_duration_since(Instant::now()));
            for c in &mut clients {
                let sent = Instant::now();
                let (_, count) = get(c, "/");
                worst = worst.max(sent.elapsed());
                if count == 1 { retired.get_or_insert(start.elapsed()); }
            }
        }
        assert_eq!(group.count.load(Relaxed), 1);
        assert!(retired.unwrap() < WINDOW * 2 + Duration::from_millis(50));
        assert!(worst < LATENCY, "worst request {worst:?}");
        eprintln!("{limit} loops, retired by {:?}, worst request {worst:?}", retired.unwrap());
        drop(clients);
        stop(addr, server);
    }
}

#[test]
#[ignore = "drives real TCP at about 60% of a core for ten seconds per limit"]
fn steady_moderate_load_keeps_the_workers() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [2, 4] {
        let (addr, server, mut clients, _) = start(limit);
        let worst = work(&mut clients, Duration::from_secs(10), Duration::from_millis(2), "/work?1200", |count| assert_eq!(count, limit));
        eprintln!("{limit} loops held for ten seconds, worst request {worst:?}");
        drop(clients);
        stop(addr, server);
    }
}

#[test]
#[ignore = "compares paced and sustained connections while a worker has a started request"]
fn new_connections_succeed_while_a_worker_drains_a_started_request() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [2, 4] {
        let (addr, server, mut clients, group) = start(limit);
        RELEASE.store(false, Relaxed);
        for (i, c) in clients.iter_mut().enumerate() { send(c, &format!("/hold-worker?{i}")); }
        let deadline = Instant::now() + Duration::from_millis(500);
        let (client, lane, wake) = loop {
            if let Some(held) = HELD.lock().unwrap().clone() { break held }
            assert!(Instant::now() < deadline, "a worker did not start a request");
            thread::yield_now();
        };
        let mut busy = clients.swap_remove(client);
        drop(clients);
        let worker = group.roster[lane].get().unwrap();
        let deadline = Instant::now() + WINDOW * 2;
        let mut seen = loop {
            let state = group.state();
            if worker.motion.phase.load(Relaxed) == DRAIN { break state.last_reopen.map_or(0, |event| event.at) }
            drop(state);
            assert!(Instant::now() < deadline, "worker still admitting requests");
            thread::sleep(Duration::from_millis(1));
        };
        let mut interruptions = 0;
        let mut check_draining = || {
            let (last, phase) = {
                let state = group.state();
                (state.last_reopen, worker.motion.phase.load(Relaxed))
            };
            if let Some(event) = last.filter(|event| event.at > seen) {
                assert!(event.stalled_for >= micros(STALL), "reopened during paced traffic after a {}µs stall and {}µs without rest", event.stalled_for, event.saturated_for);
                seen = event.at;
                interruptions += 1;
                assert!(interruptions <= 5, "too many interruptions keeping the worker from draining");
                wait_for(Instant::now() + WINDOW * 2, "worker did not drain again after the stall", || worker.motion.phase.load(Relaxed) == DRAIN);
                return false;
            }
            assert_eq!(phase, DRAIN);
            true
        };
        let mut worst = Duration::ZERO;
        let mut served_while_draining = 0;
        for i in 1..=2000 {
            check_draining();
            let sent = Instant::now();
            let (owner, _) = get(&mut connect(addr), "/");
            worst = worst.max(sent.elapsed());
            if check_draining() {
                assert_eq!(owner, 0, "paced request {i} of 2,000 reached lane {owner}");
                served_while_draining += 1;
            }
            // Periodic rests keep this part below the saturation rule.
            if i % 16 == 0 { thread::sleep(Duration::from_millis(2)); }
        }
        check_draining();
        assert!(served_while_draining >= 1995);
        let mut burst_worst = Duration::ZERO;
        let mut reopened = false;
        for _ in 0..2000 {
            let sent = Instant::now();
            // This burst occupies a turn often enough to trip the saturation rule on a fast host, too.
            get(&mut connect(addr), "/work?100");
            burst_worst = burst_worst.max(sent.elapsed());
            reopened |= !worker.draining();
        }
        assert!(reopened, "the sustained burst never reopened the worker");
        wait_for(Instant::now() + WINDOW * 2, "the worker did not drain again after the burst", || worker.motion.phase.load(Relaxed) == DRAIN);
        RELEASE.store(true, Relaxed);
        wake.wake();
        let (status, reply) = read(&mut busy);
        assert_eq!(status, 200);
        assert_eq!(reply.split_once(' ').unwrap().0.parse::<usize>().unwrap(), lane);
        // The socket that just finished on the worker can answer its next request on the primary.
        assert_eq!(get(&mut busy, "/").0, 0);
        HELD.lock().unwrap().take();
        eprintln!("{limit} loops, {served_while_draining}/2,000 paced connections served in DRAIN, {interruptions} stall interruptions, 2,000 successful burst connections, worst requests {worst:?} and {burst_worst:?}");
        drop(busy);
        stop(addr, server);
    }
}

#[test]
#[ignore = "alternates four-second periods of higher and lower TCP load"]
fn alternating_load_reports_growth_and_worst_delay() {
    let _serial = SERIAL.lock().unwrap();
    for limit in [2, 4] {
        let (addr, server, mut clients, group) = start(limit);
        let mut worst = Duration::ZERO;
        let mut phases = Vec::new();
        for round in 0..4 {
            let high = round % 2 == 1;
            let (cadence, path) = if high { (Duration::from_millis(10), "/work?7000") } else { (Duration::from_millis(125), "/") };
            worst = worst.max(work(&mut clients, Duration::from_secs(4), cadence, path, |_| {}));
            phases.push(group.count.load(Relaxed));
        }
        let growths = GROWS.load(Relaxed);
        assert!((2..=3).contains(&growths), "{growths} growths across phases {phases:?}");
        assert!(worst < LATENCY, "worst request {worst:?}, phases {phases:?}");
        eprintln!("{limit} loops, growths {growths} including warmup, phase counts {phases:?}, worst request {worst:?}");
        drop(clients);
        stop(addr, server);
    }
}
