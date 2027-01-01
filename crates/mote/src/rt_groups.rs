//! The membership of a runtime and the workers it has started.
use super::{self as rt, Task, sys};
use std::{cell::{Cell, RefCell}, future::Future, io, os::fd::{AsRawFd, BorrowedFd, OwnedFd}, panic::{AssertUnwindSafe, catch_unwind}, sync::{Arc, Mutex, atomic::{AtomicU64, AtomicUsize, Ordering::{AcqRel, Acquire, Relaxed, Release}}}, thread::{self, JoinHandle}, time::{Duration, Instant}};

pub(crate) type Launch = Box<dyn FnOnce() -> Task + Send>;
struct Group {
    id: usize, began: Instant, count: AtomicUsize, stop: AtomicU64, hooks: rt::Hooks,
    wakes: Mutex<Vec<WakeSlot>>, jobs: Mutex<Vec<JoinHandle<()>>>,
}
enum WakeSlot { Vacant, Ready(OwnedFd) }
struct Member { group: Arc<Group>, slot: usize }
thread_local! {
    static ID: Cell<usize> = const { Cell::new(0) };
    static MEMBER: RefCell<Option<Member>> = const { RefCell::new(None) };
    static INHERITED: Cell<rt::Hooks> = const { Cell::new(rt::Hooks::EMPTY) };
    static WAKE: Cell<i32> = const { Cell::new(-1) };
    static GROWING: Cell<bool> = const { Cell::new(false) };
    #[cfg(all(test, not(miri)))] static FAIL_SPAWN: Cell<bool> = const { Cell::new(false) };
}
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
static PARALLEL: AtomicUsize = AtomicUsize::new(0);
fn next_id() -> usize {
    NEXT_ID.try_update(Relaxed, Relaxed, |id| id.checked_add(1)).expect("runtime group numbers exhausted")
}
fn local<T>(f: impl FnOnce(&Member) -> T) -> Option<T> {
    MEMBER.try_with(|m| m.borrow().as_ref().map(f)).ok().flatten()
}

/// The identity of the current runtime's group. Returns zero outside a runtime.
#[doc(hidden)] pub fn group() -> usize {
    if !rt::active() { return 0 }
    rt::engine().and_then(|e| (e.group_id)()).unwrap_or_else(|| {
        let id = ID.get();
        if id != 0 { id } else { let id = next_id(); ID.set(id); id }
    })
}

/// Starts a loop in this runtime's group and creates its future on the new thread.
#[doc(hidden)] pub fn start_loop<F: Future<Output = ()> + 'static>(f: impl FnOnce() -> F + Send + 'static) -> io::Result<()> {
    let engine = rt::engine().filter(|_| rt::active()).ok_or_else(|| io::Error::other("start_loop requires rt::loops(n > 1) before rt::run"))?;
    (engine.start_job)(Box::new(move || Box::pin(f())))
}

fn duplicate(fd: i32) -> io::Result<OwnedFd> {
    // SAFETY: fd is an open eventfd on the calling thread.
    unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()
}
pub(crate) fn enter(fd: i32) {
    WAKE.set(fd);
    INHERITED.set(rt::callbacks());
}
fn wake(fd: &OwnedFd) {
    let one = 1u64;
    // SAFETY: the membership lock keeps fd open through the write.
    while unsafe { sys::write(fd.as_raw_fd(), (&raw const one).cast(), 8) } < 0
        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {}
}
pub(crate) fn group_id() -> Option<usize> { local(|m| m.group.id) }
pub(crate) fn count() -> Option<usize> { local(|m| m.group.count.load(Acquire)) }
pub(crate) fn concurrent() -> bool { PARALLEL.load(Acquire) != 0 }
pub(crate) fn is_worker() -> bool { local(|m| m.slot != 0).unwrap_or(false) }
pub(crate) fn wait_for_group() -> bool { local(|m| m.slot == 0 && m.group.count.load(Acquire) > 1).unwrap_or(false) }
pub(crate) fn stop() {
    local(|m| {
        let g = &m.group;
        let wakes = g.wakes.lock().unwrap();
        if g.stop.load(Relaxed) != 0 { return }
        g.stop.store(g.began.elapsed().as_micros() as u64 + 1, Release);
        for (i, w) in wakes.iter().enumerate() {
            if i != m.slot && let WakeSlot::Ready(w) = w { wake(w) }
        }
    });
}
pub(crate) fn stopping() -> Option<Instant> {
    local(|m| {
        let stop = m.group.stop.load(Acquire);
        (stop != 0).then(|| m.group.began + Duration::from_micros(stop - 1))
    }).flatten()
}
pub(crate) fn join_until(jobs: Vec<JoinHandle<()>>, deadline: Instant) {
    for job in jobs {
        while !job.is_finished() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { rt::fatal("worker did not drain before shutdown deadline") }
            thread::sleep(left.min(Duration::from_millis(2)));
        }
        if job.join().is_err() { rt::fatal("worker panicked") }
    }
}
pub(crate) fn finish_jobs() {
    let Some(g) = local(|m| (m.slot == 0).then(|| m.group.clone())).flatten() else { return };
    // Holding the wake lock during registration means stop also waits for every new handle.
    stop();
    let jobs = std::mem::take(&mut *g.jobs.lock().unwrap());
    join_until(jobs, stopping().unwrap() + rt::join_grace());
}
fn decrement(g: &Group) {
    // Each retirement also acquires earlier retirements, so a reader that sees one sees every worker's cleanup.
    if g.count.fetch_sub(1, AcqRel) == 2 { PARALLEL.fetch_sub(1, Release); }
}
pub(crate) fn leave() {
    WAKE.set(-1);
    let Some(Member { group: g, slot }) = MEMBER.with_borrow_mut(Option::take) else { return };
    if slot != 0 { crate::log::retire() }
    let mut wakes = g.wakes.lock().unwrap();
    wakes[slot] = WakeSlot::Vacant;
    if slot != 0 {
        decrement(&g);
        if g.stop.load(Relaxed) != 0 && let WakeSlot::Ready(root) = &wakes[0] { wake(root) }
    }
}

struct Retire;
impl Drop for Retire { fn drop(&mut self) { rt::begin_drain(Instant::now()) } }

pub(crate) fn start_worker(f: Launch) -> io::Result<JoinHandle<()>> {
    start(f, false).map(Option::unwrap)
}
pub(crate) fn start_job(f: Launch) -> io::Result<()> {
    start(f, true).map(drop)
}
fn start(f: Launch, job: bool) -> io::Result<Option<JoinHandle<()>>> {
    if rt::draining() { return Err(io::ErrorKind::ConnectionAborted.into()) }
    if GROWING.get() { return Err(io::Error::other("start_loop cannot be called by an on_grow callback")) }
    let most = rt::loop_limit();
    let grace = rt::GRACE.get();
    if rt::running() >= most { return Err(io::Error::new(io::ErrorKind::WouldBlock, "runtime loop limit reached")) }
    let fds = rt::LoopFds::open(false)?;
    let wake = WakeSlot::Ready(fds.wake.try_clone()?);
    let g = if let Some(g) = local(|m| m.group.clone()) { g } else {
        let g = Arc::new(Group { id: group(), began: Instant::now(), count: AtomicUsize::new(1), stop: AtomicU64::new(0), hooks: INHERITED.get(), wakes: Mutex::new(vec![WakeSlot::Ready(duplicate(WAKE.get())?)]), jobs: Mutex::default() });
        MEMBER.with_borrow_mut(|m| *m = Some(Member { group: g.clone(), slot: 0 }));
        g
    };
    let mut wakes = g.wakes.lock().unwrap();
    if g.stop.load(Relaxed) != 0 { return Err(io::ErrorKind::ConnectionAborted.into()) }
    if g.count.load(Relaxed) >= most { return Err(io::Error::new(io::ErrorKind::WouldBlock, "runtime loop limit reached")) }
    // A worker inherits pre-run callbacks and can register additional per-loop end callbacks.
    let hooks = g.hooks;
    let child = g.clone();
    let slot = wakes.iter().position(|w| matches!(w, WakeSlot::Vacant)).unwrap_or(wakes.len());
    #[cfg(all(test, not(miri)))]
    if FAIL_SPAWN.replace(false) { return Err(io::ErrorKind::WouldBlock.into()) }
    let handle = thread::Builder::new().name("mote-loop".into()).stack_size(2 << 20).spawn(move || {
        // The parent runs its growth hooks and publishes the new member before opening this gate.
        drop(child.wakes.lock().unwrap());
        rt::loops(most);
        rt::shutdown_grace(grace);
        rt::SHARED.set(true);
        rt::inherit(hooks);
        MEMBER.with_borrow_mut(|m| *m = Some(Member { group: child, slot }));
        match catch_unwind(AssertUnwindSafe(|| rt::run_with(fds, Box::pin(async move { let _retire = Retire; f().await })))) {
            Ok(Ok(())) => {}, Ok(Err(e)) => rt::fatal(&e.to_string()), Err(_) => rt::fatal("worker panicked"),
        }
    })?;
    if g.count.load(Relaxed) == 1 {
        GROWING.set(true);
        rt::growing();
        // A partial line from the sole loop has to finish before a worker can log.
        crate::log::share();
        GROWING.set(false);
    }
    // The primary moves its live reservations after on_grow and before a worker can take any.
    rt::share_limits();
    if g.count.fetch_add(1, Release) == 1 { PARALLEL.fetch_add(1, Release); }
    if slot == wakes.len() { wakes.push(wake) } else { wakes[slot] = wake }
    if job {
        let mut jobs = g.jobs.lock().unwrap();
        while let Some(i) = jobs.iter().position(JoinHandle::is_finished) {
            if jobs.swap_remove(i).join().is_err() { rt::fatal("worker panicked") }
        }
        jobs.push(handle);
        Ok(None)
    } else { Ok(Some(handle)) }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;
    use std::{future::poll_fn, task::Poll};

    #[test]
    fn retirement_publishes_worker_cleanup_to_the_primary() {
        static STATE: AtomicUsize = AtomicUsize::new(0);
        fn grow() { STATE.store(1, Relaxed) }
        fn end() { if is_worker() { STATE.store(2, Relaxed) } }
        thread::spawn(|| {
            rt::loops(2);
            rt::on_grow(grow);
            rt::on_end(end);
            rt::run(async {
                start_loop(|| async { assert_eq!(STATE.load(Relaxed), 1); }).unwrap();
                poll_fn(|cx| {
                    if rt::running() == 1 { return Poll::Ready(()) }
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }).await;
                assert_eq!(STATE.load(Relaxed), 2);
                #[cfg(miri)]
                rt::stop();
                #[cfg(not(miri))]
                // SAFETY: this runtime blocks SIGTERM and reads it from its signalfd.
                unsafe { unsafe extern "C" { fn raise(sig: i32) -> i32; } raise(sys::SIGTERM); }
            }).unwrap();
        }).join().unwrap();
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::{future::pending, rc::Rc, sync::{Barrier, mpsc}};

    unsafe extern "C" { fn raise(signal: i32) -> i32; }
    fn stop_here() {
        // SAFETY: this runtime blocks SIGTERM and reads it from its signalfd.
        unsafe { raise(15); }
    }

    #[test]
    fn a_task_spawned_by_a_growth_hook_runs_before_sleep() {
        thread_local! {
            static STARTED: Cell<bool> = const { Cell::new(false) };
            static DELAY: Cell<Option<Duration>> = const { Cell::new(None) };
        }
        static ENGINE: rt::Engine = rt::Engine {
            // Start the worker at the same point as HTTP regrowth, after the wait was chosen.
            before_wait: |_, _, wait| {
                if !STARTED.replace(true) {
                    assert_eq!(wait, 1000);
                    start_loop(pending).unwrap();
                }
                wait
            },
            ..crate::http::parallel::ENGINE
        };
        rt::loops(2);
        rt::ENGINE.set(Some(&ENGINE));
        rt::on_grow(|| {
            let queued = Instant::now();
            rt::spawn(async move { DELAY.set(Some(queued.elapsed())); stop_here() });
        });
        rt::run(async {}).unwrap();
        let delay = DELAY.get().unwrap();
        assert!(delay < Duration::from_millis(500), "queued growth task took {delay:?}");
    }

    #[test]
    fn stop_can_start_on_the_primary_or_a_worker_or_during_growth() {
        for from in ["primary", "worker", "growth", "worker end", "signal"] {
            thread::spawn(move || {
                rt::loops(3);
                rt::on_end(|| { END_COUNT.fetch_add(1, Relaxed); });
                if from == "growth" { rt::on_grow(rt::stop) }
                rt::run(async move {
                    rt::start_loop(pending::<()>).unwrap();
                    rt::start_loop(move || async move {
                        match from {
                            "worker" => rt::stop(),
                            "worker end" => rt::on_end(rt::stop),
                            "signal" => { rt::stop(); stop_here(); }
                            _ => pending::<()>().await,
                        }
                    }).unwrap();
                    if from == "primary" {
                        rt::on_end(rt::stop);
                        rt::stop();
                        assert!(!rt::draining());
                    }
                }).unwrap();
            }).join().unwrap();
            assert_eq!(END_COUNT.swap(0, Relaxed), 3, "{from}");
        }
    }

    static END_COUNT: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn stop_leaves_an_independent_runtime_running() {
        let barrier = Arc::new(Barrier::new(2));
        let first = barrier.clone();
        let source = thread::spawn(move || {
            rt::loops(2);
            rt::run(async move {
                rt::start_loop(pending::<()>).unwrap();
                first.wait();
                rt::stop();
            }).unwrap();
        });
        thread::spawn(move || {
            rt::loops(2);
            let alive = Rc::new(Cell::new(false));
            let saw = alive.clone();
            rt::run(async move {
                rt::start_loop(pending::<()>).unwrap();
                barrier.wait();
                rt::blocking(move || source.join().unwrap()).await.unwrap();
                assert_eq!(rt::running(), 2);
                assert!(!rt::draining());
                saw.set(true);
                rt::stop();
            }).unwrap();
            assert!(alive.get(), "the independent runtime stopped too soon");
        }).join().unwrap();
    }

    thread_local! {
        static PRIMARY: Cell<bool> = const { Cell::new(false) };
        static TASK_DROPPED: Cell<bool> = const { Cell::new(false) };
    }
    static ENDED: AtomicUsize = AtomicUsize::new(0);
    static GREW: AtomicUsize = AtomicUsize::new(0);
    struct TaskProbe;
    impl Drop for TaskProbe { fn drop(&mut self) { TASK_DROPPED.set(true) } }
    fn on_end() {
        if !PRIMARY.get() && TASK_DROPPED.get() { ENDED.fetch_add(1, Relaxed); }
    }
    fn on_grow() {
        if PRIMARY.get() && rt::running() == 1 { GREW.fetch_add(1, Relaxed); }
    }

    #[test]
    fn retirement_drops_tasks_before_inherited_hooks_and_count() {
        let mut previous = 0;
        for loops in [2, 4] {
            ENDED.store(0, Relaxed);
            GREW.store(0, Relaxed);
            let (send, receive) = mpsc::channel();
            let root = thread::spawn(move || {
                PRIMARY.set(true);
                assert_eq!(rt::running(), 0);
                assert_eq!(group(), 0);
                rt::loops(loops);
                rt::on_grow(on_grow);
                rt::on_grow(on_grow);
                rt::on_end(on_end);
                rt::on_end(on_end);
                rt::run(async move {
                    let id = group();
                    for round in 1..=2 {
                        let gate = Arc::new(Barrier::new(loops));
                        for _ in 1..loops {
                            let gate = gate.clone();
                            start_loop(move || {
                                let local = Rc::new(group());
                                async move {
                                    let probe = TaskProbe;
                                    rt::spawn(async move { let _probe = probe; pending::<()>().await });
                                    assert_eq!(*local, id);
                                    assert!(rt::running() > 1);
                                    gate.wait();
                                    rt::sleep(Duration::from_millis(1)).await;
                                    assert_eq!(*local, id);
                                }
                            }).unwrap();
                        }
                        assert_eq!(rt::running(), loops);
                        assert_eq!(GREW.load(Relaxed), round);
                        assert_eq!(start_loop(|| async {}).unwrap_err().kind(), io::ErrorKind::WouldBlock);
                        gate.wait();
                        while rt::running() != 1 { rt::sleep(Duration::from_millis(1)).await }
                        assert_eq!(ENDED.load(Relaxed), round * (loops - 1));
                    }
                    send.send(id).unwrap();
                    stop_here();
                }).unwrap();
                assert_eq!(rt::running(), 0);
                assert_eq!(group(), 0);
            });
            let id = receive.recv_timeout(Duration::from_secs(3)).unwrap();
            root.join().unwrap();
            assert_ne!(id, previous);
            previous = id;
        }
    }

    #[test]
    fn signal_on_worker_drains_runtime_without_http() {
        for loops in [2, 4] {
            let (send, recv) = mpsc::channel();
            let root = thread::spawn(move || {
                rt::loops(loops);
                let ended = Arc::new(AtomicUsize::new(0));
                let children = ended.clone();
                rt::run(async move {
                    let gate = Arc::new(Barrier::new(loops));
                    for i in 1..loops {
                        let gate = gate.clone();
                        let children = children.clone();
                        start_loop(move || async move {
                            let guard = rt::live();
                            gate.wait();
                            if i == 1 { stop_here(); }
                            while !rt::draining() { rt::sleep(Duration::from_millis(1)).await }
                            rt::sleep(Duration::from_millis(4)).await;
                            children.fetch_add(1, Relaxed);
                            drop(guard);
                        }).unwrap();
                    }
                    gate.wait();
                }).unwrap();
                send.send(ended.load(Relaxed)).unwrap();
            });
            assert_eq!(recv.recv_timeout(Duration::from_secs(3)).unwrap(), loops - 1);
            root.join().unwrap();
        }
    }

    #[test]
    #[ignore = "uses the full shutdown deadline for async and blocking jobs"]
    fn run_joins_job_loops_even_after_the_primary_exhausts_its_drain() {
        static FINISHED: AtomicUsize = AtomicUsize::new(0);
        for blocks in [false, true] {
            FINISHED.store(0, Relaxed);
            let root = thread::spawn(move || {
                PRIMARY.set(true);
                rt::loops(2);
                rt::on_end(|| if !PRIMARY.get() { FINISHED.fetch_add(1, Relaxed); });
                rt::run(async move {
                    let live = Arc::new(Barrier::new(2));
                    let worker = live.clone();
                    start_loop(move || async move {
                        let _held = rt::live();
                        worker.wait();
                        while !rt::draining() { rt::sleep(Duration::from_millis(1)).await }
                        if blocks { thread::sleep(Duration::from_millis(4600)); }
                        else { pending::<()>().await }
                    }).unwrap();
                    live.wait();
                    stop_here();
                }).unwrap();
                assert_eq!(FINISHED.load(Relaxed), 1, "worker end hook was still pending (blocks={blocks})");
            });
            root.join().unwrap();
        }
    }

    #[test]
    fn a_failed_thread_start_runs_no_growth_hooks() {
        static HOOKS: AtomicUsize = AtomicUsize::new(0);
        let root = thread::spawn(|| {
            rt::loops(2);
            rt::on_grow(|| { assert_eq!(rt::running(), 1); HOOKS.fetch_add(1, Relaxed); });
            rt::run(async {
                for _ in 0..4 {
                    FAIL_SPAWN.set(true);
                    assert_eq!(start_loop(|| async {}).unwrap_err().kind(), io::ErrorKind::WouldBlock);
                    assert_eq!(rt::running(), 1);
                    assert_eq!(HOOKS.load(Relaxed), 0);
                }
                start_loop(|| async {
                    assert_eq!(HOOKS.load(Relaxed), 1);
                    assert_eq!(rt::running(), 2);
                }).unwrap();
                while rt::running() > 1 { rt::sleep(Duration::from_millis(1)).await }
                assert_eq!(HOOKS.load(Relaxed), 1);
                stop_here();
            }).unwrap();
        });
        root.join().unwrap();
    }

    #[test]
    fn job_loops_share_the_primary_memory_limit() {
        use crate::memory::{self, Held};
        for loops in [2, 4] {
            let (send, receive) = mpsc::channel();
            let root = thread::spawn(move || {
                rt::loops(loops);
                let largest = (8 + 4 * (loops - 1)) << 20;
                memory::limit(largest);
                rt::run(async move {
                    let mut primary = Held::default();
                    assert!(primary.set(8 << 20));
                    let all = Arc::new(Barrier::new(loops));
                    let checked = Arc::new(Barrier::new(loops));
                    for _ in 1..loops {
                        let (all, checked) = (all.clone(), checked.clone());
                        start_loop(move || async move {
                            let mut bytes = Held::default();
                            assert!(bytes.set(4 << 20));
                            all.wait();
                            assert!(!bytes.set(5 << 20));
                            checked.wait();
                        }).unwrap();
                    }
                    all.wait();
                    assert!(!primary.set(9 << 20));
                    checked.wait();
                    while rt::running() > 1 { rt::sleep(Duration::from_millis(1)).await }
                    assert!(primary.set(largest));
                    send.send(()).unwrap();
                    stop_here();
                }).unwrap();
            });
            receive.recv_timeout(Duration::from_secs(2)).unwrap();
            root.join().unwrap();
        }
    }

}
