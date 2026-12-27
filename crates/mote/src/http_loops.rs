//! A thread owns its HTTP futures. Only sockets between requests can move.
use super::{Connection, Next, RESERVE, conn, most};
use crate::{log, rt::{self, Io}, sys};
use std::{cell::{Cell, RefCell}, collections::HashMap, future::{Future, poll_fn}, io, net::TcpListener, os::fd::{AsRawFd, BorrowedFd, OwnedFd}, panic::{AssertUnwindSafe, catch_unwind}, pin::pin, rc::Rc, sync::{Arc, Mutex, MutexGuard, atomic::{AtomicUsize, Ordering::Relaxed}}, task::{Poll, Waker}, thread::{self, JoinHandle}, time::{Duration, Instant}};

const STALL: Duration = Duration::from_millis(3);
const SATURATED: Duration = Duration::from_millis(100);
const QUIET: Duration = Duration::from_millis(if cfg!(test) { 250 } else { 3000 });
static GROUPS: AtomicUsize = AtomicUsize::new(0);
static OPEN: AtomicUsize = AtomicUsize::new(0);
struct Reservation;
impl Drop for Reservation { fn drop(&mut self) { OPEN.fetch_sub(1, Relaxed); } }
struct Socket {
    fd: OwnedFd, reservation: Arc<Reservation>, last: bool, until: Option<Instant>,
}
struct Idle { task: u32, ep: i32, reservation: Option<Arc<Reservation>>, last: bool, until: Instant }
#[derive(Default)]
struct Lane {
    idle: Mutex<HashMap<i32, Option<Idle>>>,
    target: AtomicUsize,
}
struct Peer {
    lane: Arc<Lane>, waker: Option<Waker>, inbox: Vec<Socket>, displaced: Vec<u32>, count: usize,
    turn: Option<Instant>, active_since: Instant, retiring: bool, handle: Option<JoinHandle<()>>,
}
impl Peer {
    fn new() -> Self {
        Self { lane: Arc::default(), waker: None, inbox: Vec::new(), displaced: Vec::new(), count: 0,
            turn: None, active_since: Instant::now(), retiring: false, handle: None }
    }
    fn wake(&self) { if let Some(w) = &self.waker { w.wake_by_ref() } }
    fn stuck(&self, now: Instant) -> bool { self.turn.is_some_and(|start| now - start >= STALL) }
}
struct State {
    peers: Vec<Option<Peer>>, stop: Option<Instant>, last_work: Instant, last_grow: Instant, monitor: Option<usize>,
}
impl State {
    fn peer(&mut self, i: usize) -> &mut Peer { self.peers[i].as_mut().unwrap() }
    fn least(&self, now: Instant) -> Option<usize> {
        self.peers.iter().enumerate().filter_map(|(i, p)| {
            let p = p.as_ref()?;
            (p.waker.is_some() && !p.retiring && !p.stuck(now)).then_some((p.count, i))
        }).min().map(|(_, i)| i)
    }
    fn send(&mut self, to: usize, socket: Socket) {
        let peer = self.peer(to);
        peer.count += 1;
        let notify = peer.inbox.is_empty();
        peer.inbox.push(socket);
        if notify { peer.wake() }
    }
    fn redirect(&mut self, from: usize, to: usize) {
        let source = self.peer(from);
        let packets = std::mem::take(&mut source.inbox);
        source.count -= packets.len();
        for packet in packets { self.send(to, packet) }
    }
    fn steal(&mut self, from: usize, to: usize, most: usize) {
        let lane = self.peer(from).lane.clone();
        let mut idle = lane.idle.lock().unwrap();
        // Take at most what fits in one turn; leave unrelated connection polls time to run.
        let fds: Vec<_> = idle.iter().filter_map(|(&fd, place)| place.as_ref().map(|_| fd)).take(most).collect();
        for fd in fds {
            let old = idle[&fd].as_ref().unwrap();
            // SAFETY: the owner removes this entry under this lock before it may close fd.
            let Ok(new) = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned() else { break };
            if rt::unwatch(old.ep, fd).is_err() { continue }
            let Idle { task, reservation, last, until, .. } = idle.get_mut(&fd).unwrap().take().unwrap();
            // Old single-loop sockets keep a marker until their original task drops.
            if reservation.is_some() { idle.remove(&fd); }
            let reservation = reservation.unwrap_or_else(|| Arc::new(Reservation));
            let source = self.peer(from);
            source.count -= 1;
            source.displaced.push(task);
            self.send(to, Socket { fd: new, reservation, last, until: Some(until) });
        }
        if idle.is_empty() { *idle = HashMap::new() }
        if !self.peer(from).displaced.is_empty() { self.peer(from).wake() }
    }
}
type Start = dyn Fn(Arc<Group>, usize) -> io::Result<JoinHandle<()>> + Send + Sync;
struct Group {
    listener: TcpListener, limit: usize, max: usize, state: Mutex<State>, count: AtomicUsize,
    start: Box<Start>,
}
impl Group {
    fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap() }
    fn grow(self: &Arc<Self>, state: &mut State) {
        let Some(i) = (1..self.limit).find(|&i| state.peers.get(i).is_none_or(Option::is_none)) else { return };
        state.peers.resize_with(state.peers.len().max(i + 1), || None);
        state.peers[i] = Some(Peer::new());
        self.count.fetch_add(1, Relaxed);
        let thread = (self.start)(self.clone(), i).unwrap_or_else(|e| fatal(&e.to_string()));
        state.peer(i).handle = Some(thread);
        state.last_grow = Instant::now();
    }
    fn reap(&self, state: &mut State) -> bool {
        let mut reaped = false;
        for (index, p) in state.peers.iter_mut().enumerate().skip(1) {
            if p.as_ref().and_then(|p| p.handle.as_ref()).is_some_and(JoinHandle::is_finished) {
                let mut dead = p.take().unwrap();
                if dead.handle.take().unwrap().join().is_err() { fatal("worker panicked") }
                self.count.fetch_sub(1, Relaxed);
                if state.monitor == Some(index) { state.monitor = None; }
                reaped = true;
            }
        }
        if reaped && self.count.load(Relaxed) == 1 {
            state.peers.truncate(1);
            state.peers.shrink_to_fit();
            let primary = state.peer(0);
            let mut idle = primary.lane.idle.lock().unwrap();
            if idle.is_empty() { *idle = HashMap::new() }
            primary.displaced.shrink_to_fit();
        }
        reaped
    }
    fn stop(&self) {
        let mut state = self.state();
        state.stop.get_or_insert_with(Instant::now);
        for p in state.peers.iter_mut().flatten() { p.inbox.clear(); p.wake() }
    }
}

struct Here { group: Arc<Group>, lane: Arc<Lane>, index: usize, listener_task: u32 }
#[derive(Clone, Copy)]
struct Solo { task: u32, listener: i32, count: usize, began: Instant, turn: Instant, grow: bool }
fn solo_change(f: impl FnOnce(&mut Solo)) {
    if let Some(mut solo) = SOLO.get() { f(&mut solo); SOLO.set(Some(solo)) }
}
thread_local! {
    static HERE: RefCell<Option<Here>> = const { RefCell::new(None) };
    static SOLO: Cell<Option<Solo>> = const { Cell::new(None) };
    static WATCH: Cell<bool> = const { Cell::new(false) };
}
fn local<T>(f: impl FnOnce(&Here) -> T) -> Option<T> { HERE.with_borrow(|h| h.as_ref().map(f)) }
pub(crate) fn concurrent_logs() -> bool { GROUPS.load(Relaxed) > 0 }
pub(crate) fn attached() -> bool { local(|_| ()).is_some() }
pub(crate) fn running() -> Option<usize> { local(|h| h.group.count.load(Relaxed)) }
pub(crate) fn signal() { local(|h| h.group.stop()); }
pub(crate) fn runtime_failed(reason: &str) { if attached() { fatal(reason) } }
pub(crate) fn fatal(reason: &str) -> ! {
    log::event("error", "HTTP loop failed", &[("error", log::F::S(reason))]);
    // SAFETY: the error was written. Failed runtime state cannot run its destructors safely.
    unsafe { sys::_exit(1) }
}
pub(crate) fn begin_turn() -> Option<Instant> {
    local(|h| {
        let mut s = h.group.state();
        if s.stop.is_some() { return s.stop }
        if s.peer(h.index).retiring { return Some(Instant::now()) }
        // An eventfd can wake a handler waiting on blocking work as well as an idle listener.
        if WATCH.replace(false) && !rt::ready_except(h.listener_task) { return None }
        if s.monitor == Some(h.index) || s.monitor.is_some_and(|i| s.peers[i].as_ref().is_none_or(|p| p.retiring || p.waker.is_none())) {
            s.monitor = None;
        }
        let now = Instant::now();
        s.peer(h.index).turn = Some(now);
        // If nobody has a short wait armed, a parked peer must take a look at this turn.
        if s.monitor.is_none() && let Some((i, w)) = s.peers.iter().enumerate().find_map(|(i, p)| {
            let p = p.as_ref()?;
            (i != h.index && p.turn.is_none() && !p.retiring && p.waker.is_some()).then_some((i, p))
        }) { w.wake(); s.monitor = Some(i); }
        None
    }).unwrap_or_else(|| { solo_change(|s| s.turn = Instant::now()); None })
}

pub(crate) fn before_wait(wait: i32) -> (Option<Instant>, i32) {
    local(|h| {
        let g = &h.group;
        let now = Instant::now();
        let mut s = g.state();
        let reaped = g.reap(&mut s);
        let p = s.peers[h.index].as_ref().unwrap();
        let slow = p.stuck(now);
        let connections = OPEN.load(Relaxed);
        let saturated = p.turn.is_some() && connections >= 2 && now - p.active_since >= SATURATED;
        // A monitor can detect a slow turn even after moving its remaining connections away.
        let stalled = slow || s.peers.iter().flatten().any(|p| p.stuck(now));
        let waiting = connections >= 2 || (stalled && rt::readable(g.listener.as_raw_fd()));
        if slow || (p.turn.is_some() && wait == 0) { s.last_work = now }
        let count = g.count.load(Relaxed);
        let grow = s.stop.is_none() && count < g.limit && (stalled && waiting || saturated) && (count == 1 || now - s.last_grow >= SATURATED);
        if grow && count == 1 && h.index == 0 {
            drop(s);
            rt::growing();
            s = g.state();
        }
        if grow && s.stop.is_none() && (count > 1 || h.index == 0) { g.grow(&mut s); }
        if s.stop.is_none() && g.count.load(Relaxed) > 1 {
            if now - s.last_work >= QUIET && !s.peer(0).stuck(now) {
                for from in 1..s.peers.len() {
                    if s.peers[from].as_ref().is_none_or(|p| p.retiring) { continue }
                    s.steal(from, 0, 64);
                    let p = s.peer(from);
                    if p.count == 0 { p.retiring = true; p.wake(); if s.monitor == Some(from) { s.monitor = None } }
                }
            } else if let Some(to) = s.least(now) {
                for from in 0..s.peers.len() {
                    if from == to || s.peers[from].as_ref().is_none_or(|p| p.retiring) { continue }
                    if s.peer(from).stuck(now) {
                        s.redirect(from, to);
                        s.steal(from, to, 64);
                        // The exclusive wake for a new client may already belong to the stalled epoll.
                        if rt::readable(g.listener.as_raw_fd()) { s.peer(to).wake() }
                    } else {
                        let excess = s.peer(from).count.saturating_sub(s.peer(to).count) / 2;
                        if excess > 0 {
                            s.steal(from, to, excess.min(64));
                            if s.peer(from).count > s.peer(to).count + 1 { s.peer(from).lane.target.store(to + 1, Relaxed); }
                        }
                    }
                }
            }
        }
        s.peer(h.index).turn = None;
        let inspect = s.peers.iter().flatten().any(|p| p.retiring || p.turn.is_some());
        let limit = if s.stop.is_some() && count > 1 { 3 }
            else if inspect && (s.monitor.is_none() || s.monitor == Some(h.index)) { s.monitor = Some(h.index); 3 }
            else if count > 1 && (s.monitor == Some(h.index) || s.monitor.is_none() && h.index == 0) {
                s.monitor = None;
                if now - s.last_work < QUIET { (QUIET.saturating_sub(now - s.last_work).as_millis() as i32 + 1).max(1) }
                else { i32::MAX }
            } else { i32::MAX };
        // A monitor timeout is not activity, and should not wake another monitor.
        let quiet = !inspect && s.stop.is_none() && now - s.last_work >= QUIET;
        drop(s);
        // A worker's allocator and stack cannot release their pages until after its join.
        if reaped && quiet { rt::compact_now() }
        WATCH.set(wait != 0);
        (Some(now), if wait < 0 { if limit == i32::MAX { -1 } else { limit } } else { wait.min(limit) })
    }).unwrap_or_else(|| {
        let mut timeout = wait;
        let now = Instant::now();
        solo_change(|s| {
            if !s.grow && !rt::draining() && (s.count >= 2 && now - s.began >= SATURATED
                || now - s.turn >= STALL && (s.count >= 2 || rt::readable(s.listener))) {
                s.grow = true;
                rt::wake(s.task);
                timeout = 0;
            }
        });
        (SOLO.get().map(|_| now), timeout)
    })
}
pub(crate) fn after_wait(before: Instant, events: usize) {
    if local(|h| {
        let now = Instant::now();
        let mut s = h.group.state();
        let p = s.peer(h.index);
        if now - before >= Duration::from_millis(1) { p.active_since = now }
        if events != 0 {
            WATCH.set(false);
            // Inbox and completion wakes are bounded by the quiet deadline from real socket work.
            if p.count > 0 { s.last_work = now }
        }
    }).is_none() {
        solo_change(|s| if Instant::now() - before >= Duration::from_millis(1) { s.began = Instant::now() });
    }
}
/// At a shutdown deadline the runtime may drop the listener before it returns.
pub(crate) fn finish() {
    SOLO.set(None);
    let Some(h) = HERE.with_borrow_mut(Option::take) else { return };
    if h.index != 0 { return }
    h.group.stop();
    let (deadline, jobs) = {
        let mut state = h.group.state();
        let deadline = state.stop.unwrap() + Duration::from_secs(4);
        let jobs: Vec<_> = state.peers.iter_mut().skip(1).flatten().filter_map(|p| p.handle.take()).collect();
        (deadline, jobs)
    };
    for job in jobs {
        while !job.is_finished() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { fatal("worker did not drain before shutdown deadline") }
            thread::sleep(left.min(Duration::from_millis(2)));
        }
        if job.join().is_err() { fatal("worker panicked") }
    }
    GROUPS.fetch_sub(1, Relaxed);
}

struct Attached {
    group: Arc<Group>, lane: Arc<Lane>, index: usize, io: Option<Io>, reservation: Option<Arc<Reservation>>,
    until: Option<Instant>, last: bool, waiting: bool,
}
impl Attached {
    fn withdraw(&mut self) -> bool {
        if !std::mem::take(&mut self.waiting) { return true }
        let removed = self.lane.idle.lock().unwrap().remove(&self.io().fd()).is_some();
        if !removed { self.reservation = None }
        removed
    }
}
impl Drop for Attached {
    fn drop(&mut self) {
        if self.withdraw() && self.reservation.is_some() { self.group.state().peer(self.index).count -= 1 }
    }
}
impl Connection for Attached {
    fn io(&self) -> &Io { self.io.as_ref().unwrap() }
    async fn idle(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
        let until = self.until.take().unwrap_or_else(|| Instant::now() + Duration::from_secs(secs.into()));
        if let Some(to) = self.lane.target.swap(0, Relaxed).checked_sub(1) {
            if !self.withdraw() { return Err(io::ErrorKind::ConnectionAborted.into()) }
            let mut s = self.group.state();
            if s.stop.is_none() && s.peers.get(to).and_then(Option::as_ref).is_some_and(|p| !p.retiring && !p.stuck(Instant::now()) && p.count + 1 < s.peers[self.index].as_ref().unwrap().count) {
                s.peer(self.index).count -= 1;
                s.send(to, Socket { fd: self.io.take().unwrap().into_fd(), reservation: self.reservation.take().unwrap(), last: self.last, until: Some(until) });
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
        }
        // Only the read poll temporarily owns this right. It never publishes an idle socket after reading bytes.
        let lane = self.lane.clone();
        let io = self.io.as_ref().unwrap();
        let fd = io.fd();
        let mut read = pin!(io.read_idle_by(b, until));
        poll_fn(|cx| {
            if std::mem::take(&mut self.waiting) && lane.idle.lock().unwrap().remove(&fd).is_none() {
                self.reservation = None;
                return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
            }
            let result = read.as_mut().poll(cx);
            if result.is_pending() {
                let entry = Idle { ep: rt::epoll(), task: rt::current(), reservation: self.reservation.clone(), last: self.last, until };
                lane.idle.lock().unwrap().insert(fd, Some(entry));
                self.waiting = true;
            }
            result
        }).await
    }
}

fn install<F: Future<Output = Next> + 'static>(group: &Arc<Group>, lane: &Arc<Lane>, index: usize, s: Socket, request: &Rc<impl Fn(i32, Vec<u8>, bool) -> F + 'static>) {
    let Socket { fd, reservation, last, until } = s;
    if let Ok(io) = Io::new(fd) {
        let fd = io.fd();
        let until = until.unwrap_or_else(|| Instant::now() + Duration::from_secs(if last { 1 } else { 3 }));
        let socket = Attached { group: group.clone(), lane: lane.clone(), index, io: Some(io), reservation: Some(reservation.clone()), until: Some(until), last, waiting: true };
        let task = rt::spawn_id(conn(socket, request.clone(), last, rt::live()));
        let entry = Idle { ep: rt::epoll(), task, reservation: Some(reservation), last, until };
        lane.idle.lock().unwrap().insert(fd, Some(entry));
    } else { group.state().peer(index).count -= 1; }
}
async fn listen<F: Future<Output = Next> + 'static>(l: Io, group: Arc<Group>, index: usize, request: Rc<impl Fn(i32, Vec<u8>, bool) -> F + 'static>) -> io::Result<()> {
    let lane = group.state().peer(index).lane.clone();
    HERE.with_borrow_mut(|here| *here = Some(Here { group: group.clone(), index, lane: lane.clone(), listener_task: rt::current() }));
    let mut accepted = 0;
    while !rt::draining() {
        let mut accept = pin!(rt::accept(l.fd()));
        let fd = poll_fn(|cx| {
            if rt::draining() { return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())) }
            let mut s = group.state();
            let p = s.peer(index);
            if p.waker.is_none() { p.waker = Some(cx.waker().clone()) }
            for id in p.displaced.drain(..) { rt::wake(id) }
            let packets = std::mem::take(&mut p.inbox);
            drop(s);
            for packet in packets { install(&group, &lane, index, packet, &request) }
            accept.as_mut().poll(cx)
        }).await;
        let fd = match fd {
            Ok(fd) => fd,
            Err(_) if rt::draining() => break,
            Err(_) => { rt::sleep(Duration::from_millis(20)).await; continue }
        };
        if let Ok(open) = OPEN.try_update(Relaxed, Relaxed, |n| (n < group.max).then_some(n + 1)) {
            rt::nodelay(fd.as_raw_fd());
            let last = open >= group.max - RESERVE.min(group.max / 8);
            let socket = Socket { fd, reservation: Arc::new(Reservation), last, until: None };
            let mut s = group.state();
            let now = Instant::now();
            s.last_work = now;
            let to = s.least(now).unwrap_or(index);
            if to == index {
                s.peer(index).count += 1;
                drop(s);
                install(&group, &lane, index, socket, &request);
            } else if s.stop.is_none() { s.send(to, socket) }
        }
        accepted += 1;
        if accepted == 32 {
            accepted = 0;
            yield_now().await;
        }
    }
    let mut s = group.state();
    let peer = s.peer(index);
    peer.waker = None;
    peer.inbox.clear();
    if index != 0 { s.peer(0).wake() }
    Ok(())
}

struct SoloSocket { io: Io, last: bool }
impl Drop for SoloSocket {
    fn drop(&mut self) {
        if local(|h| {
            let entry = h.lane.idle.lock().unwrap().remove(&self.io.fd());
            if !matches!(entry, Some(None)) {
                OPEN.fetch_sub(1, Relaxed);
                h.group.state().peer(0).count -= 1;
            }
        }).is_none() { solo_change(|s| s.count -= 1) }
    }
}
impl Connection for SoloSocket {
    fn io(&self) -> &Io { &self.io }
    async fn idle(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
        let until = Instant::now() + Duration::from_secs(secs.into());
        let mut read = pin!(self.io.read_idle_by(b, until));
        poll_fn(|cx| {
            local(|h| {
                let fd = self.io.fd();
                {
                    let mut idle = h.lane.idle.lock().unwrap();
                    if matches!(idle.get(&fd), Some(None)) { return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())) }
                    idle.remove(&fd);
                }
                let result = read.as_mut().poll(cx);
                if result.is_pending() {
                    h.lane.idle.lock().unwrap().insert(fd, Some(Idle { task: rt::current(), ep: rt::epoll(), reservation: None, last: self.last, until }));
                }
                result
            }).unwrap_or_else(|| read.as_mut().poll(cx))
        }).await
    }
}
async fn yield_now() {
    let mut first = true;
    poll_fn(|cx| if std::mem::take(&mut first) { cx.waker().wake_by_ref(); Poll::Pending } else { Poll::Ready(()) }).await;
}
async fn solo_listen<F: Future<Output = Next> + 'static>(l: &Io, max: usize, request: &Rc<impl Fn(i32, Vec<u8>, bool) -> F + 'static>) {
    let now = Instant::now();
    SOLO.set(Some(Solo { task: rt::current(), listener: l.fd(), count: 0, began: now, turn: now, grow: false }));
    let mut accepted = 0;
    while !rt::draining() {
        let mut accept = pin!(rt::accept(l.fd()));
        let Some(fd) = poll_fn(|cx| {
            if SOLO.get().unwrap().grow { Poll::Ready(None) } else { accept.as_mut().poll(cx).map(Some) }
        }).await else { break };
        let fd = match fd {
            Ok(fd) => fd,
            Err(_) if rt::draining() => break,
            Err(_) => { rt::sleep(Duration::from_millis(20)).await; continue }
        };
        let open = Rc::strong_count(request) - 1;
        if open < max {
            rt::nodelay(fd.as_raw_fd());
            if let Ok(io) = Io::new(fd) {
                let last = open >= max - RESERVE.min(max / 8);
                solo_change(|s| s.count += 1);
                rt::spawn(conn(SoloSocket { io, last }, request.clone(), last, rt::live()));
            }
        }
        accepted += 1;
        if accepted == 32 { accepted = 0; yield_now().await }
    }
}

pub(crate) async fn serve<F, R>(listener: TcpListener, request: R) -> io::Result<()>
where F: Future<Output = Next> + 'static, R: Fn(i32, Vec<u8>, bool) -> F + Copy + Send + Sync + 'static {
    serve_at_most(listener, request, most()).await
}
async fn serve_at_most<F, R>(listener: TcpListener, request: R, max: usize) -> io::Result<()>
where F: Future<Output = Next> + 'static, R: Fn(i32, Vec<u8>, bool) -> F + Copy + Send + Sync + 'static {
    if local(|_| ()).is_some() || SOLO.get().is_some() { return Err(io::Error::other("runtime already serving in parallel")) }
    let l = Io::listener(listener.into())?;
    let handler = Rc::new(request);
    let _live = rt::live();
    solo_listen(&l, max, &handler).await;
    if rt::draining() { return Ok(()) }
    let solo = SOLO.take().unwrap();
    // SAFETY: l remains open through the duplication.
    let listener = TcpListener::from(unsafe { BorrowedFd::borrow_raw(l.fd()) }.try_clone_to_owned()?);
    let limit = rt::loop_limit();
    let now = Instant::now();
    let mut primary = Peer::new();
    primary.count = solo.count;
    let group = Arc::new(Group {
        listener, limit, max, count: AtomicUsize::new(1),
        state: Mutex::new(State { peers: vec![Some(primary)], stop: None, last_grow: now, last_work: now, monitor: None }),
        start: Box::new(move |group, index| {
            thread::Builder::new().name(format!("mote-http-{index}")).stack_size(2 << 20).spawn(move || {
                rt::loops(group.limit);
                let lane = group.state().peer(index).lane.clone();
                HERE.with_borrow_mut(|here| *here = Some(Here { group: group.clone(), lane, index, listener_task: u32::MAX }));
                let result = catch_unwind(AssertUnwindSafe(|| rt::run(async move {
                    let result = async {
                        let l = Io::listener(group.listener.try_clone()?.into())?;
                        listen(l, group, index, Rc::new(request)).await
                    }.await;
                    if let Err(e) = result { fatal(&e.to_string()) }
                })));
                match result { Ok(Ok(())) => {}, Ok(Err(e)) => fatal(&e.to_string()), Err(_) => fatal("worker panicked") }
            })
        }),
    });
    rt::growing();
    rt::share_limits();
    GROUPS.fetch_add(1, Relaxed);
    OPEN.fetch_add(solo.count, Relaxed);
    group.grow(&mut group.state());
    rt::wake_all();
    listen(l, group.clone(), 0, handler).await?;
    group.stop();
    while group.count.load(Relaxed) > 1 { rt::sleep(Duration::from_millis(3)).await }
    Ok(())
}

#[cfg(all(test, not(miri)))]
#[path = "http_loop_tests.rs"]
mod tests;
