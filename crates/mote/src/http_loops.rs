//! A thread owns its HTTP futures. Only sockets between requests can move.
use super::{DRAIN_ACCEPTS, Dispatch, LocalDispatch, RESERVE, ServeFuture, accept_pause, most};
use crate::{rt::{self, Io, fatal, groups}, sys};
use std::{cell::{Cell, RefCell}, future::{Future, poll_fn}, io, net::TcpListener, os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd}, pin::pin, sync::{Arc, Mutex, MutexGuard, OnceLock, atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::{Relaxed, SeqCst}}}, task::{Poll, Waker}, thread::JoinHandle, time::{Duration, Instant}};

const STALL: Duration = Duration::from_millis(3);
const SATURATED: Duration = Duration::from_millis(100);
const QUIET: Duration = Duration::from_millis(if cfg!(test) { 250 } else { 3000 });
const NO_MONITOR: usize = usize::MAX;
const NEED_MONITOR: usize = usize::MAX - 1;
const DRAIN: u8 = 1;
const RETIRE: u8 = 2;
static OPEN: AtomicUsize = AtomicUsize::new(0);
struct Reservation;
impl Drop for Reservation { fn drop(&mut self) { OPEN.fetch_sub(1, Relaxed); } }
struct Socket {
    fd: OwnedFd, reservation: Reservation, last: bool, until: Option<Instant>,
}
struct Idle { task: u32, ep: i32, reservation: Option<Reservation>, last: bool, until: Instant }
enum Place { Busy(Option<Reservation>), Idle(Idle), Taken }
/// Keep only live descriptors. An unrelated high descriptor does not grow this table.
#[derive(Default)]
struct Sockets(Vec<(i32, Place)>);
impl Sockets {
    fn find(&self, fd: i32) -> Result<usize, usize> { self.0.binary_search_by_key(&fd, |(fd, _)| *fd) }
    fn remove(&mut self, fd: i32) -> Option<Place> { self.find(fd).ok().map(|i| self.0.remove(i).1) }
}
#[repr(align(64))]
#[derive(Default)]
struct Activity {
    turn: AtomicU64, awake_since: AtomicU64, busy: AtomicU64, count: AtomicUsize, phase: AtomicU8, listening: AtomicBool,
    #[cfg(test)] last_work: AtomicU64,
}
#[derive(Default)]
struct Lane { motion: Activity, sockets: Mutex<Sockets>, watch: Mutex<Option<Waker>> }
impl Lane {
    fn count(&self) -> usize { self.motion.count.load(Relaxed) }
    fn add(&self, n: usize) { self.motion.count.fetch_add(n, Relaxed); }
    fn remove(&self, n: usize) { self.motion.count.fetch_sub(n, Relaxed); }
    fn draining(&self) -> bool { self.motion.phase.load(Relaxed) != 0 }
    fn retiring(&self) -> bool { self.motion.phase.load(Relaxed) == RETIRE }
    fn turn(&self) -> u64 { self.motion.turn.load(SeqCst) }
    fn stuck(&self, now: u64) -> bool {
        let turn = self.turn();
        turn != 0 && now.saturating_sub(turn) >= micros(STALL)
    }
}
struct Peer {
    lane: Arc<Lane>, waker: Option<Waker>, listener_ep: Option<i32>, inbox: Vec<Socket>, displaced: Vec<u32>, handle: Option<JoinHandle<()>>,
}
impl Peer {
    fn new(lane: Arc<Lane>, tick: u64) -> Self {
        lane.motion.awake_since.store(tick, Relaxed);
        #[cfg(test)]
        lane.motion.last_work.store(tick, Relaxed);
        lane.motion.busy.store(0, Relaxed);
        lane.motion.phase.store(0, Relaxed);
        lane.motion.turn.store(0, SeqCst);
        Self { lane, waker: None, listener_ep: None, inbox: Vec::new(), displaced: Vec::new(), handle: None }
    }
    fn wake(&self) { if let Some(w) = &self.waker { w.wake_by_ref() } }
}
fn micros(d: Duration) -> u64 { d.as_micros() as u64 }
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct Reopen { at: u64, stalled_for: u64, saturated_for: u64 }
struct State {
    listener: Option<TcpListener>, peers: Vec<Option<Peer>>, stop: Option<Instant>, last_grow: u64, sample_at: u64,
    #[cfg(test)] last_reopen: Option<Reopen>,
}
impl State {
    fn listener_ready(&self) -> bool { self.listener.as_ref().is_some_and(|l| rt::readable(l.as_raw_fd())) }
    fn peer(&mut self, i: usize) -> &mut Peer { self.peers[i].as_mut().unwrap() }
    fn least(&self, now: u64) -> Option<usize> {
        self.peers.iter().enumerate().filter_map(|(i, p)| {
            let p = p.as_ref()?;
            (p.waker.is_some() && !p.lane.draining() && !p.lane.stuck(now)).then_some((p.lane.count(), i))
        }).min().map(|(_, i)| i)
    }
    fn send(&mut self, to: usize, socket: Socket) {
        let peer = self.peer(to);
        peer.lane.add(1);
        let notify = peer.inbox.is_empty();
        peer.inbox.push(socket);
        if notify { peer.wake() }
    }
    fn redirect(&mut self, from: usize, to: usize) {
        let source = self.peer(from);
        let packets = std::mem::take(&mut source.inbox);
        source.lane.remove(packets.len());
        for packet in packets { self.send(to, packet) }
    }
    #[inline(never)]
    fn steal(&mut self, from: usize, to: usize, mut most: usize) -> (bool, bool) {
        let lane = self.peer(from).lane.clone();
        let mut idle = lane.sockets.lock().unwrap();
        let mut blocked = false;
        // Take at most what fits in one turn; leave unrelated connection polls time to run.
        for (fd, place) in &mut idle.0 {
            if most == 0 { break }
            let Place::Idle(old) = &*place else { continue };
            let Ok(new) = take_descriptor(*fd) else { blocked = true; break };
            if rt::unwatch(old.ep, *fd).is_err() { blocked = true; continue }
            let Place::Idle(Idle { task, reservation, last, until, .. }) = std::mem::replace(place, Place::Taken) else { unreachable!() };
            let reservation = match reservation { Some(reservation) => reservation, None => Reservation };
            let source = self.peer(from);
            source.lane.remove(1);
            source.displaced.push(task);
            self.send(to, Socket { fd: new, reservation, last, until: Some(until) });
            most -= 1;
        }
        if !self.peer(from).displaced.is_empty() { self.peer(from).wake() }
        (most == 0, blocked)
    }
    fn reopen(&mut self, tick: u64) -> bool {
        let mut reopened = false;
        for peer in self.peers.iter().flatten().skip(1) {
            if peer.lane.motion.phase.load(Relaxed) == DRAIN {
                peer.lane.motion.phase.store(0, Relaxed);
                peer.wake();
                reopened = true;
            }
        }
        if reopened {
            self.sample_at = tick;
            for peer in self.peers.iter().flatten() { peer.lane.motion.busy.store(0, Relaxed); }
        }
        reopened
    }
    fn light(&mut self, tick: u64, window: u64) -> bool {
        let elapsed = tick.saturating_sub(self.sample_at);
        if elapsed < window { return false }
        self.sample_at = tick;
        let mut busy = 0u64;
        let mut stalled = false;
        for peer in self.peers.iter().flatten() {
            let turn = peer.lane.turn();
            let active = if turn == 0 { 0 } else { tick.saturating_sub(turn) };
            stalled |= active >= micros(SATURATED);
            // A turn crossing the sample can count twice. This only postpones retirement by a window.
            busy = busy.saturating_add(peer.lane.motion.busy.swap(0, Relaxed)).saturating_add(active);
        }
        !stalled && busy < elapsed.saturating_mul(3) / 10
    }
}
fn take_descriptor(fd: i32) -> io::Result<OwnedFd> {
    // SAFETY: callers hold the lane's socket table lock while this entry still owns fd.
    unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()
}
type Start = dyn Fn(Arc<Group>, usize) -> io::Result<groups::Launch> + Send + Sync;
fn can_retry(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::WouldBlock | io::ErrorKind::OutOfMemory)
        || matches!(e.raw_os_error(), Some(23 | 24)) // The system or process descriptor table is full.
}
struct Group {
    limit: usize, max: usize, window: u64, state: Mutex<State>, count: AtomicUsize,
    start: Box<Start>, roster: Box<[OnceLock<Arc<Lane>>]>, origin: Instant, stop_tick: AtomicU64, scan_at: AtomicU64,
    monitor: AtomicUsize, monitor_until: AtomicU64, watch_needed: AtomicBool,
}
impl Group {
    fn tick(&self) -> u64 { self.tick_at(Instant::now()) }
    fn tick_at(&self, at: Instant) -> u64 { micros(at.duration_since(self.origin)) + 1 }
    fn scan_now(&self, tick: u64) -> bool {
        let next = self.scan_at.load(Relaxed);
        tick >= next && self.scan_at.compare_exchange(next, tick + 1000, Relaxed, Relaxed).is_ok()
    }
    fn wake_monitor(&self, active: usize, tick: u64) {
        // A newly woken watcher may be inside the scan cooldown. Do not leave it parked until retirement.
        self.monitor_until.store(tick + micros(STALL), Relaxed);
        let mut looks = 0;
        loop {
            let mut stored = false;
            for (i, cell) in self.roster.iter().enumerate() {
                let Some(lane) = cell.get() else { continue };
                if i == active || !lane.motion.listening.load(Relaxed) || lane.retiring() || lane.turn() != 0 { continue }
                // Pair selection with the candidate publishing an active turn before it checks the monitor.
                self.monitor.store(i, SeqCst);
                stored = true;
                if lane.turn() == 0 && let Some(waker) = &*lane.watch.lock().unwrap() {
                    waker.wake_by_ref();
                    return;
                }
            }
            // A lane ending its turn in the scan cooldown may already have read the old monitor.
            // After publishing this, look again for any lane that could have missed it.
            self.monitor.store(NEED_MONITOR, SeqCst);
            self.watch_needed.store(true, SeqCst);
            looks += 1;
            // A candidate stored in this look may have hidden the request from a lane that ended its turn.
            if looks >= 2 && !stored { return }
        }
    }
    fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap() }
    fn grow(self: &Arc<Self>, initial: bool) -> bool {
        let mut state = self.state();
        let tick = self.tick();
        if state.listener.is_none() || !initial && tick - state.last_grow < micros(SATURATED) { return false }
        let Some(i) = (1..self.limit).find(|&i| state.peers.get(i).is_none_or(Option::is_none)) else { return false };
        if i == state.peers.len() { state.peers.push(None); }
        if self.count.load(Relaxed) == 1 {
            state.sample_at = tick;
            state.peer(0).lane.motion.busy.store(0, Relaxed);
        }
        state.peers[i] = Some(Peer::new(self.roster[i].get_or_init(Arc::default).clone(), tick));
        self.count.fetch_add(1, Relaxed);
        state.last_grow = tick;
        drop(state);
        // The runtime runs the app's growth hooks before starting the first worker.
        let result = (self.start)(self.clone(), i).and_then(groups::start_worker);
        let mut state = self.state();
        match result {
            Ok(thread) => { state.peer(i).handle = Some(thread); true }
            Err(e) if can_retry(&e) => {
                #[cfg(all(test, not(miri)))]
                tests::review::growth_blocked(Some(self), &e);
                state.peers[i] = None;
                self.count.fetch_sub(1, Relaxed);
                false
            }
            Err(e) => fatal(&e.to_string()),
        }
    }
    fn reap(&self, state: &mut State) -> bool {
        let mut reaped = false;
        for (index, p) in state.peers.iter_mut().enumerate().skip(1) {
            if p.as_ref().and_then(|p| p.handle.as_ref()).is_some_and(JoinHandle::is_finished) {
                let mut dead = p.take().unwrap();
                if dead.handle.take().unwrap().join().is_err() { fatal("worker panicked") }
                *dead.lane.sockets.lock().unwrap() = Sockets::default();
                dead.lane.watch.lock().unwrap().take();
                self.count.fetch_sub(1, Relaxed);
                if self.monitor.load(Relaxed) == index { self.monitor.store(NO_MONITOR, Relaxed); }
                reaped = true;
            }
        }
        if reaped && self.count.load(Relaxed) == 1 {
            state.peers.truncate(1);
            state.peers.shrink_to_fit();
            let primary = state.peer(0);
            let mut idle = primary.lane.sockets.lock().unwrap();
            if idle.0.is_empty() { *idle = Sockets::default() }
            primary.displaced.shrink_to_fit();
        }
        reaped
    }
    fn stop(&self, index: usize) {
        let mut state = self.state();
        state.stop.get_or_insert_with(|| {
            let tick = self.tick();
            self.stop_tick.store(tick, Relaxed);
            self.origin + Duration::from_micros(tick - 1)
        });
        if let Some(listener) = state.listener.take() {
            #[cfg(all(test, not(miri)))]
            tests::review::before_stop_backlog();
            // Remove the watches even if another process owns a copy of the listening socket.
            for p in state.peers.iter_mut().flatten() {
                if let Some(ep) = p.listener_ep.take() { let _ = rt::unwatch(ep, listener.as_raw_fd()); }
                p.wake();
            }
            let can_drain = |p: &Peer| p.waker.is_some() && !p.lane.retiring();
            let target = if can_drain(state.peer(index)) { index }
                else { state.peers.iter().position(|p| p.as_ref().is_some_and(can_drain)).unwrap_or(0) };
            for _ in 0..DRAIN_ACCEPTS.min(self.max.saturating_sub(OPEN.load(Relaxed))) {
                let Ok(fd) = rt::accept_now(listener.as_raw_fd()) else { break };
                let Some(socket) = reserve(fd, self.max) else { break };
                state.send(target, socket);
            }
        }
    }
}

struct Here { group: Arc<Group>, lane: Arc<Lane>, index: usize, listener_task: u32 }
const NO_TASK: u32 = u32::MAX;
struct Solo { task: Cell<u32>, listener: Cell<i32>, count: Cell<usize>, began: Cell<Option<Instant>>, retry: Cell<Option<Instant>>, grow: Cell<bool> }
impl Solo {
    const fn new() -> Self { Self { task: Cell::new(NO_TASK), listener: Cell::new(-1), count: Cell::new(0), began: Cell::new(None), retry: Cell::new(None), grow: Cell::new(false) } }
    fn active(&self) -> bool { self.task.get() != NO_TASK }
}
thread_local! {
    static HERE: RefCell<Option<Here>> = const { RefCell::new(None) };
    static SOLO: Solo = const { Solo::new() };
    static WATCH: Cell<bool> = const { Cell::new(false) };
}
struct SoloGuard;
impl Drop for SoloGuard { fn drop(&mut self) { SOLO.with(|s| s.task.set(NO_TASK)) } }
fn local<T>(f: impl FnOnce(&Here) -> T) -> Option<T> { HERE.with_borrow(|h| h.as_ref().map(f)) }
pub(crate) fn signal() { groups::stop(); local(|h| h.group.stop(h.index)); }
pub(crate) static ENGINE: rt::Engine = rt::Engine {
    serve, read_idle, close_http, begin_turn, before_wait, after_wait, signal, finish,
    concurrent_logs: || groups::concurrent() || crate::log::tail_pending(),
    start_job: groups::start_job, enter: groups::enter, count: groups::count, group_id: groups::group_id, stopping: groups::stopping,
    wait_for_group: groups::wait_for_group, is_worker: groups::is_worker, leave: groups::leave,
};
thread_local! {
    /// After a long turn on one loop: until when to look closer, when it last looked, and how long this thread had waited for a CPU by then.
    static CLOSER: Cell<Option<(Instant, Instant, u64)>> = const { Cell::new(None) };
    #[cfg(test)]
    static WAITED: Cell<Option<u64>> = const { Cell::new(None) };
}
/// Nanoseconds this thread was ready to run and had no CPU, if the kernel says.
fn waited() -> Option<u64> {
    #[cfg(test)]
    if let Some(w) = WAITED.get() { return Some(w) }
    let mut b = [0; 64];
    // One read gives all three numbers. The second is the wait.
    let n = io::Read::read(&mut std::fs::File::open("/proc/thread-self/schedstat").ok()?, &mut b).ok()?;
    let digits = b[..n].split(|&b| b == b' ').nth(1)?;
    Some(digits.iter().fold(0, |n, &b| n * 10 + u64::from(b & 15)))
}
#[cold]
fn look_closer(until: Instant, now: Instant) { CLOSER.set(waited().filter(|_| now < until).map(|w| (until, now, w))) }
/// For a long turn on a loop that is alone: how long it was put aside for other processes, if it would have been short
/// without that. The first long turn only starts the measuring and gives zero: a stall that does not come back within
/// the quiet window needs no second loop.
#[cold]
fn put_aside(turn: Duration, now: Instant) -> Option<Duration> {
    let w = waited()?;
    let Some((.., before)) = CLOSER.replace(Some((now + Duration::from_secs(3), now, w))) else { return Some(Duration::ZERO) };
    let aside = Duration::from_nanos(w.saturating_sub(before));
    (turn.saturating_sub(aside) < STALL).then_some(aside)
}
pub(crate) fn begin_turn(now: Instant) -> Option<Instant> {
    // A look costs a few system calls. One that is less than a millisecond old is wrong by less than that.
    if let Some((until, at, _)) = CLOSER.get() && now - at >= Duration::from_millis(1) { look_closer(until, now) }
    local(|h| {
        let g = &h.group;
        let stop = g.stop_tick.load(Relaxed);
        if stop != 0 { return Some(g.origin + Duration::from_micros(stop - 1)) }
        if h.lane.retiring() { return Some(now) }
        // A remote wake can resume a handler as well as tell a quiet listener to take a look.
        if WATCH.replace(false) && !rt::ready_except(h.listener_task) { return None }
        let tick = g.tick_at(now);
        h.lane.motion.turn.store(tick, SeqCst);
        let monitor = g.monitor.load(SeqCst);
        if g.count.load(Relaxed) > 1 && (monitor == h.index || g.watch_needed.load(SeqCst) && g.watch_needed.swap(false, SeqCst)) {
            g.wake_monitor(h.index, tick);
        }
        None
    }).flatten()
}

fn inspect(h: &Here, tick: u64, turn: u64, quiet: u64) -> bool {
    let g = &h.group;
    let mut s = g.state();
    let reaped = g.reap(&mut s);
    let connections = OPEN.load(Relaxed);
    let count = g.count.load(Relaxed);
    let own = if turn == 0 { 0 } else { tick.saturating_sub(turn) };
    let aside = if count == 1 && own >= micros(STALL) { put_aside(Duration::from_micros(own), g.origin + Duration::from_micros(tick - 1)) } else { None };
    if let Some(aside) = aside {
        let since = &h.lane.motion.awake_since;
        since.store((since.load(Relaxed) + micros(aside)).min(tick), Relaxed);
    }
    // A long turn that was not measured decides nothing. If the loop is saturated, its next turn says so.
    let saturated = turn != 0 && aside != Some(Duration::ZERO) && connections >= 2 && tick.saturating_sub(h.lane.motion.awake_since.load(Relaxed)) >= micros(SATURATED);
    #[cfg(test)]
    let mut stalled_for = if turn == 0 { 0 } else { tick.saturating_sub(turn) };
    let stalled = own >= micros(STALL) && aside.is_none() || s.peers.iter().flatten().any(|p| {
        #[cfg(not(test))]
        { p.lane.stuck(tick) }
        #[cfg(test)]
        {
            let turn = p.lane.turn();
            let elapsed = if turn == 0 { 0 } else { tick.saturating_sub(turn) };
            stalled_for = stalled_for.max(elapsed);
            elapsed >= micros(STALL)
        }
    });
    let waiting = connections >= 2 || stalled && s.listener_ready();
    let pressure = stalled && waiting || saturated;
    let reopened = s.stop.is_none() && pressure && s.reopen(tick);
    #[cfg(test)]
    if reopened {
        let saturated_for = if saturated { tick.saturating_sub(h.lane.motion.awake_since.load(Relaxed)) } else { 0 };
        s.last_reopen = Some(Reopen { at: tick, stalled_for, saturated_for });
    }
    let grow = s.stop.is_none() && !reopened && pressure && count < g.limit && (count == 1 || tick.saturating_sub(s.last_grow) >= micros(SATURATED));
    if grow && (count > 1 || h.index == 0) {
        drop(s);
        g.grow(false);
        s = g.state();
    }
    let original_monitor = g.monitor.load(SeqCst);
    let mut monitor = original_monitor;
    let mut more_to_move = false;
    let mut resample = false;
    let mut retry_move = false;
    if s.stop.is_none() && g.count.load(Relaxed) > 1 {
        let shrink = !pressure && s.light(tick, quiet);
        for from in 1..s.peers.len() {
            let Some(p) = &s.peers[from] else { continue };
            if p.lane.retiring() { continue }
            if !p.lane.draining() {
                if !shrink { resample = true; continue }
                p.lane.motion.phase.store(DRAIN, Relaxed);
                s.redirect(from, 0);
            }
            let (batch, blocked) = s.steal(from, 0, 64);
            more_to_move |= batch;
            retry_move |= blocked;
            let p = s.peer(from);
            if p.lane.count() == 0 {
                p.lane.motion.phase.store(RETIRE, Relaxed);
                p.wake();
                if monitor == from { monitor = NO_MONITOR }
            }
        }
        if let Some(to) = s.least(tick) {
            for from in 0..s.peers.len() {
                if from == to || s.peers[from].as_ref().is_none_or(|p| p.lane.draining()) { continue }
                if s.peer(from).lane.stuck(tick) {
                    s.redirect(from, to);
                    #[cfg(all(test, not(miri)))]
                    let before = s.peer(to).inbox.len();
                    s.steal(from, to, 64);
                    #[cfg(all(test, not(miri)))]
                    if tests::review::tracing_moves() {
                        let turn = s.peer(from).lane.turn();
                        tests::review::stalled_moves(g, from, turn, &s.peer(to).inbox[before..]);
                    }
                    // The exclusive accept wake may already belong to the stalled epoll.
                    if s.listener_ready() { s.peer(to).wake() }
                } else {
                    let excess = s.peer(from).lane.count().saturating_sub(s.peer(to).lane.count()) / 2;
                    if excess > 0 { s.steal(from, to, excess.min(64)); }
                }
            }
        }
    }
    // Publish the need for a wake before scanning turns. A peer either sees this or is seen active here.
    g.watch_needed.store(true, SeqCst);
    let inspecting = s.peers.iter().flatten().any(|p| p.lane.turn() != 0 || p.lane.retiring());
    let until = if g.count.load(Relaxed) <= 1 { 0 }
        else if inspecting || more_to_move { tick + micros(STALL) }
        else if resample { s.sample_at + quiet }
        else if retry_move { tick + quiet }
        else { 0 }; // Requests on draining lanes wake their own epoll when they can proceed.
    g.monitor_until.store(until, Relaxed);
    // Keep an assigned watcher even with no deadline. Clearing it here can erase a concurrent
    // assignment to the same loop and leave its wake with nobody to watch.
    if g.count.load(Relaxed) <= 1 { monitor = NO_MONITOR }
    else if monitor == NO_MONITOR || s.peers.get(monitor).and_then(Option::as_ref).is_none_or(|p| p.lane.retiring() || p.lane.turn() != 0) {
        monitor = h.index;
    }
    let _ = g.monitor.compare_exchange(original_monitor, monitor, SeqCst, SeqCst);
    reaped && !inspecting && s.stop.is_none()
}
pub(crate) fn before_wait(turn: Instant, now: Instant, wait: i32) -> i32 {
    local(|h| {
        let g = &h.group;
        let tick = g.tick_at(now);
        let workers = g.count.load(Relaxed) > 1;
        let turn = h.lane.motion.turn.load(Relaxed);
        if workers && turn != 0 { h.lane.motion.busy.fetch_add(tick.saturating_sub(turn), Relaxed); }
        h.lane.motion.turn.store(0, SeqCst);
        #[cfg(test)]
        if turn != 0 && (wait == 0 || tick.saturating_sub(turn) >= micros(STALL)) { h.lane.motion.last_work.store(tick, Relaxed) }
        let scanned = g.scan_now(tick) || h.lane.draining() && !h.lane.retiring() && h.lane.count() == 0;
        if scanned && inspect(h, tick, turn, g.window) { rt::compact_after_workers(h.lane.count() == 0) }
        let monitor = g.monitor.load(SeqCst);
        let adopt = monitor == NEED_MONITOR && workers;
        if adopt { let _ = g.monitor.compare_exchange(NEED_MONITOR, h.index, SeqCst, SeqCst); }
        let until = if g.stop_tick.load(Relaxed) != 0 && workers { tick + micros(STALL) }
            else if monitor == h.index || adopt {
                // A waker can race with a scan that publishes the quiet timeout. Until we scan again,
                // this monitor must assume a peer has started work.
                let until = g.monitor_until.load(Relaxed);
                if scanned { until } else if until == 0 { tick + micros(STALL) } else { until.min(tick + micros(STALL)) }
            }
            else { 0 };
        let limit = if until == 0 { wait } else {
            let ms = until.saturating_sub(tick).div_ceil(1000).max(1) as i32;
            if wait < 0 { ms } else { wait.min(ms) }
        };
        WATCH.set(wait != 0);
        limit
    }).unwrap_or_else(|| SOLO.with(|s| {
        if s.active() && !s.grow.get() && !rt::draining() {
            let count = s.count.get();
            let long = now - turn >= STALL && (count >= 2 || rt::readable(s.listener.get()));
            let aside = if long { put_aside(now - turn, now) } else { None };
            // Only the time without a CPU is taken off. The rest of the turn was work and counts towards saturation.
            if let Some(aside) = aside { s.began.set(s.began.get().map(|began| (began + aside).min(now))) }
            if aside != Some(Duration::ZERO)
                && (long && aside.is_none() || count >= 2 && s.began.get().is_some_and(|began| now - began >= SATURATED))
                && s.retry.get().is_none_or(|retry| now >= retry) {
                #[cfg(all(test, not(miri)))]
                tests::review::growth_turn(turn, now, count);
                s.grow.set(true);
                rt::wake(s.task.get());
                return 0;
            }
        }
        wait
    }))
}
pub(crate) fn after_wait(before: Instant, now: Instant, events: &[sys::epoll_event], wake_fd: i32) {
    if local(|h| {
        let tick = h.group.tick_at(now);
        if now - before >= Duration::from_millis(1) { h.lane.motion.awake_since.store(tick, Relaxed) }
        if events.iter().any(|e| e.u64 as i32 != wake_fd) {
            WATCH.set(false);
            #[cfg(test)]
            if h.lane.count() > 0 { h.lane.motion.last_work.store(tick, Relaxed) }
        }
    }).is_none() && now - before >= Duration::from_millis(1) {
        SOLO.with(|s| if s.active() { s.began.set(Some(now)) });
    }
}
/// At a shutdown deadline the runtime may drop the listener before it returns.
pub(crate) fn finish() {
    finish_http();
    groups::finish_jobs();
}
fn finish_http() {
    SOLO.with(|s| s.task.set(NO_TASK));
    let Some(h) = HERE.with_borrow_mut(Option::take) else { return };
    if h.index != 0 { return }
    h.group.stop(0);
    let (deadline, jobs) = {
        let mut state = h.group.state();
        // Allow for the worker's four-second drain, decisecond timer and epoll rounding,
        // scheduling delay, and dropping tasks and running end hooks before the thread exits.
        let deadline = state.stop.unwrap() + Duration::from_secs(6);
        let jobs: Vec<_> = state.peers.iter_mut().skip(1).flatten().filter_map(|p| p.handle.take()).collect();
        (deadline, jobs)
    };
    groups::join_until(jobs, deadline);
}

fn read_idle(fd: i32, last: bool, secs: u32, first: &mut bool, b: &mut Vec<u8>) -> Poll<io::Result<usize>> {
    local(|h| {
        let until = {
            let mut sockets = h.lane.sockets.lock().unwrap();
            let mut deadline = None;
            if let Ok(i) = sockets.find(fd) {
                let slot = &mut sockets.0[i].1;
                match slot {
                    Place::Taken => return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())),
                    Place::Idle(Idle { reservation, until, .. }) => {
                        deadline = Some(*until);
                        *slot = Place::Busy(reservation.take());
                    }
                    Place::Busy(_) => {},
                }
            }
            deadline.or_else(|| rt::idle_deadline(fd)).unwrap_or_else(|| Instant::now() + Duration::from_secs(secs.into()))
        };
        if h.lane.draining() && hand_back(h, fd, last, until) {
            // The primary owns the descriptor now. Drop the local copy without reading it.
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        let result = rt::poll_idle(fd, b, until, first);
        if result.is_pending() {
            let mut sockets = h.lane.sockets.lock().unwrap();
            let mut entry = Idle { ep: rt::epoll(), task: rt::current(), reservation: None, last, until };
            match sockets.find(fd) {
                Ok(i) => {
                    let slot = &mut sockets.0[i].1;
                    let Place::Busy(reservation) = slot else { unreachable!() };
                    entry.reservation = reservation.take();
                    *slot = Place::Idle(entry);
                }
                Err(i) => sockets.0.insert(i, (fd, Place::Idle(entry))),
            }
        }
        result
    }).unwrap_or_else(|| rt::poll_idle(fd, b, secs, first))
}
#[cold]
fn hand_back(h: &Here, fd: i32, last: bool, until: Instant) -> bool {
    let mut state = h.group.state();
    if state.stop.is_some() || !h.lane.draining() { return false }
    let mut sockets = h.lane.sockets.lock().unwrap();
    let Ok(i) = sockets.find(fd) else { return false };
    let Place::Busy(reservation) = &mut sockets.0[i].1 else { unreachable!() };
    // At this request boundary only the old owner can read fd. A failed transfer leaves it usable.
    let Ok(new) = take_descriptor(fd) else { return false };
    if rt::unwatch(rt::epoll(), fd).is_err() { return false }
    let reservation = match reservation.take() { Some(held) => held, None => Reservation };
    sockets.0[i].1 = Place::Taken;
    h.lane.remove(1);
    state.send(0, Socket { fd: new, reservation, last, until: Some(until) });
    true
}
fn close_http(fd: i32) {
    if local(|h| {
        let state = h.lane.sockets.lock().unwrap().remove(fd);
        match state {
            Some(Place::Taken) => return,
            Some(Place::Busy(Some(reservation)) | Place::Idle(Idle { reservation: Some(reservation), .. })) => drop(reservation),
            _ => { OPEN.fetch_sub(1, Relaxed); }
        }
        h.lane.remove(1);
    }).is_none() { SOLO.with(|s| s.count.set(s.count.get() - 1)) }
}
fn install(lane: &Lane, s: Socket, dispatch: &LocalDispatch) {
    let Socket { fd, reservation, last, until } = s;
    if let Ok(io) = Io::new(fd) {
        let fd = io.fd();
        let until = until.unwrap_or_else(|| Instant::now() + Duration::from_secs(if last { 1 } else { 3 }));
        let task = dispatch(io, last);
        let entry = Idle { ep: rt::epoll(), task, reservation: Some(reservation), last, until };
        let mut sockets = lane.sockets.lock().unwrap();
        let i = sockets.find(fd).unwrap_err();
        sockets.0.insert(i, (fd, Place::Idle(entry)));
    } else { lane.remove(1); }
}
struct ListenerWatch<'a> { group: &'a Group, index: usize }
impl Drop for ListenerWatch<'_> {
    fn drop(&mut self) {
        let mut s = self.group.state();
        let peer = s.peer(self.index);
        peer.waker = None;
        peer.lane.motion.listening.store(false, Relaxed);
        *peer.lane.watch.lock().unwrap() = None;
        if let Some(ep) = peer.listener_ep.take() && let Some(l) = &s.listener { let _ = rt::unwatch(ep, l.as_raw_fd()); }
        rt::clear_listener_watch();
        if self.index != 0 { s.peer(0).wake() }
    }
}

fn reserve(fd: OwnedFd, max: usize) -> Option<Socket> {
    let open = OPEN.try_update(Relaxed, Relaxed, |n| (n < max).then_some(n + 1)).ok()?;
    rt::nodelay(fd.as_raw_fd());
    let last = open >= max - RESERVE.min(max / 8);
    Some(Socket { fd, reservation: Reservation, last, until: None })
}

async fn listen(group: Arc<Group>, index: usize, dispatch: &LocalDispatch) -> io::Result<()> {
    let lane = group.state().peer(index).lane.clone();
    HERE.with_borrow_mut(|here| *here = Some(Here { group: group.clone(), index, lane: lane.clone(), listener_task: rt::current() }));
    #[cfg(all(test, not(miri)))]
    tests::arm_worker_poll_failure(index);
    let watch = ListenerWatch { group: &group, index };
    if rt::draining() || groups::stopping().is_some() { group.stop(index); }
    let register = poll_fn(|cx| {
        let mut s = group.state();
        if !lane.retiring() && let Some(l) = s.listener.as_ref() {
            rt::watch_listener(l.as_fd())?;
            let p = s.peer(index);
            p.listener_ep = Some(rt::epoll());
            p.waker = Some(cx.waker().clone());
            *lane.watch.lock().unwrap() = Some(cx.waker().clone());
            lane.motion.listening.store(true, Relaxed);
            return Poll::Ready(Ok::<_, io::Error>(()));
        }
        Poll::Ready(Ok(()))
    }).await;
    register?;
    let mut accepted = 0;
    loop {
        let fd = poll_fn(|_| {
            let mut s = group.state();
            let p = s.peer(index);
            for id in p.displaced.drain(..) { rt::wake(id) }
            let packets = std::mem::take(&mut p.inbox);
            // The same lock covers accept and revocation. No loop can use a closed listener fd.
            let fd = match s.listener.as_ref() {
                Some(l) if !lane.retiring() && !rt::draining() => Some(rt::accept_now(l.as_raw_fd())),
                _ => None,
            };
            drop(s);
            for packet in packets { install(&lane, packet, dispatch) }
            match fd {
                Some(Err(e)) if e.kind() == io::ErrorKind::WouldBlock => Poll::Pending,
                Some(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {
                    rt::wake(rt::current());
                    Poll::Pending
                }
                _ => Poll::Ready(fd),
            }
        }).await;
        let fd = match fd {
            Some(Ok(fd)) => fd,
            Some(Err(_)) => { accept_pause().await; continue }
            None => break,
        };
        #[cfg(all(test, not(miri)))]
        tests::review::after_accept(&group);
        if let Some(socket) = reserve(fd, group.max) {
            let mut s = group.state();
            let tick = group.tick();
            #[cfg(test)]
            lane.motion.last_work.store(tick, Relaxed);
            let to = if s.stop.is_some() { index }
                else { s.least(tick).unwrap_or_else(|| if lane.draining() { 0 } else { index }) };
            if to == index {
                lane.add(1);
                drop(s);
                install(&lane, socket, dispatch);
            } else { s.send(to, socket) }
        }
        accepted += 1;
        if accepted == 32 { accepted = 0; yield_now().await }
    }
    drop(watch);
    Ok(())
}

async fn yield_now() {
    let mut first = true;
    poll_fn(|cx| if std::mem::take(&mut first) { cx.waker().wake_by_ref(); Poll::Pending } else { Poll::Ready(()) }).await;
}
async fn solo_listen(fd: i32, max: usize, dispatch: &LocalDispatch) {
    let mut accepted = 0;
    let mut left = DRAIN_ACCEPTS;
    loop {
        let mut accept = pin!(rt::accept(fd, || {
            left > 0 && SOLO.with(|s| s.count.get()) < max && { left -= 1; true }
        }));
        let Some(fd) = poll_fn(|cx| {
            if !rt::draining() && SOLO.with(|s| s.grow.get()) { Poll::Ready(None) } else { accept.as_mut().poll(cx) }
        }).await else { break };
        let fd = match fd {
            Ok(fd) => fd,
            Err(_) => { accept_pause().await; continue }
        };
        let open = SOLO.with(|s| s.count.get());
        if open < max {
            rt::nodelay(fd.as_raw_fd());
            if let Ok(io) = Io::new(fd) {
                let last = open >= max - RESERVE.min(max / 8);
                SOLO.with(|s| s.count.set(open + 1));
                dispatch(io, last);
            }
        }
        accepted += 1;
        if accepted == 32 && !rt::draining() { accepted = 0; yield_now().await }
    }
}

fn serve(listener: TcpListener, dispatch: Arc<Dispatch>) -> ServeFuture {
    Box::pin(serve_at_most(listener, dispatch, most()))
}
async fn serve_at_most(listener: TcpListener, dispatch: Arc<Dispatch>, max: usize) -> io::Result<()> {
    if local(|_| ()).is_some() || SOLO.with(Solo::active) { return Err(io::Error::other("Only one listener may use serve_loops with multiple loops. Use serve_on for other listeners")) }
    let mut l = Io::listener(listener.into())?;
    let handler = dispatch();
    let _live = rt::live();
    SOLO.with(|s| {
        s.task.set(rt::current()); s.listener.set(l.fd());
        s.began.set(Some(Instant::now())); s.retry.set(None); s.grow.set(false);
    });
    let solo = SoloGuard;
    let group = loop {
        solo_listen(l.fd(), max, &*handler).await;
        if rt::draining() { return Ok(()) }
        let open = SOLO.with(|s| s.count.get());
        match open_group(&l, dispatch.clone(), max, open) {
            Ok(group) => {
                // No worker starts while the original listener is still owned by the solo loop.
                drop(l);
                OPEN.fetch_add(open, Relaxed);
                if group.grow(true) { break group }
                OPEN.fetch_sub(open, Relaxed);
                let mut fd: OwnedFd = group.state().listener.take().unwrap().into();
                SOLO.with(|s| { s.listener.set(-1); s.grow.set(false); });
                loop {
                    if rt::draining() {
                        solo_listen(fd.as_raw_fd(), max, &*handler).await;
                        return Ok(())
                    }
                    match Io::retry_listener(fd) {
                        Ok(rearmed) => { l = rearmed; break }
                        Err((_, retained)) => { fd = retained; accept_pause().await }
                    }
                }
                SOLO.with(|s| s.listener.set(l.fd()));
            }
            Err(e) if can_retry(&e) => {
                #[cfg(all(test, not(miri)))]
                tests::review::growth_blocked(None, &e);
            }
            Err(e) => return Err(e),
        }
        SOLO.with(|s| { s.retry.set(Some(Instant::now() + SATURATED)); s.grow.set(false); });
    };
    drop(solo);
    SOLO.with(|s| s.count.set(0));
    rt::wake_all();
    listen(group.clone(), 0, &*handler).await?;
    group.stop(0);
    while group.count.load(Relaxed) > 1 { rt::sleep(Duration::from_millis(3)).await }
    Ok(())
}

fn open_group(l: &Io, dispatch: Arc<Dispatch>, max: usize, open: usize) -> io::Result<Arc<Group>> {
    // SAFETY: l remains open through the duplication.
    let listener = TcpListener::from(unsafe { BorrowedFd::borrow_raw(l.fd()) }.try_clone_to_owned()?);
    let limit = rt::loop_limit();
    let roster: Box<[OnceLock<Arc<Lane>>]> = (0..limit).map(|_| OnceLock::new()).collect();
    let primary = Peer::new(roster[0].get_or_init(Arc::default).clone(), 1);
    primary.lane.add(open);
    let window = micros(QUIET);
    #[cfg(all(test, not(miri)))]
    let window = tests::load_window(window);
    Ok(Arc::new(Group {
        limit, max, window, count: AtomicUsize::new(1),
        state: Mutex::new(State { listener: Some(listener), peers: vec![Some(primary)], stop: None, last_grow: 1, sample_at: 1, #[cfg(test)] last_reopen: None }),
        roster, origin: Instant::now(), stop_tick: AtomicU64::new(0), scan_at: AtomicU64::new(0),
        monitor: AtomicUsize::new(NO_MONITOR), monitor_until: AtomicU64::new(0), watch_needed: AtomicBool::new(true),
        start: Box::new(move |group, index| {
            let dispatch = dispatch.clone();
            Ok(Box::new(move || Box::pin(async move {
                if let Err(e) = listen(group, index, &*dispatch()).await { fatal(&e.to_string()) }
            })))
        }),
    }))
}

#[cfg(all(test, not(miri)))]
#[path = "http_loop_tests.rs"]
mod tests;

#[cfg(test)]
mod ownership_tests {
    use super::*;
    use std::{fs::File, io::{Read, Write}, thread};

    #[test]
    fn a_redirected_descriptor_outlives_the_sender() {
        let (mut reader, writer) = io::pipe().unwrap();
        let fd = take_descriptor(writer.as_raw_fd()).unwrap();
        drop(writer);
        let from = Arc::new(Lane::default());
        let to = Arc::new(Lane::default());
        let mut state = State { listener: None, peers: vec![Some(Peer::new(from.clone(), 1)), Some(Peer::new(to.clone(), 1))],
            stop: None, last_grow: 0, sample_at: 0, last_reopen: None };
        OPEN.fetch_add(1, Relaxed);
        state.send(0, Socket { fd, reservation: Reservation, last: true, until: None });
        state.redirect(0, 1);
        assert_eq!((from.count(), to.count()), (0, 1));
        thread::spawn(move || {
            let Socket { fd, reservation, last, .. } = state.peer(1).inbox.pop().unwrap();
            assert!(last);
            File::from(fd).write_all(b"moved").unwrap();
            drop(reservation);
        }).join().unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"moved");
    }
}
