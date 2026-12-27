use super::{Backend, Conn, ROUTE, Route, SHARED, Setting, Settings, Waiter, Waiting, end as end_local, expire_waiters, pool, reap_idle};
use crate::{Pg, State, Statement};
use mote::rt::{self, Io};
use std::{cell::Cell, future::{Future, poll_fn}, os::fd::OwnedFd, pin::pin, sync::{Mutex, MutexGuard}, task::{Poll, Waker}, time::{Duration, Instant}};

/// Sets the most loops for the runtime and enables sharing PostgreSQL connections between them.
/// Call before starting the runtime. One loop uses the ordinary local pool.
pub fn loops(most: usize) {
    rt::loops(most);
    if most > 1 {
        let _ = SHARED.set(&API);
        rt::on_grow(grow);
        rt::on_end(end_local);
        ROUTE.set(Route::Local);
    }
}

static API: Backend = Backend { enter, shrink, end, poll, cancel, put, settings, retry, reap,
    #[cfg(any(test, feature = "test"))]
    clear,
};

// The protocol state can travel once its socket has left epoll.
struct Parked {
    fd: OwnedFd, r: Vec<u8>, at: usize, w: Vec<u8>, stmts: Vec<Statement>, cache: bool, wait: u32,
    #[cfg(feature = "jobs")]
    ring: bool,
}
impl Parked {
    #[inline(never)]
    fn take(pg: Pg) -> Option<Self> {
        #[cfg(feature = "listen")]
        if pg.notifications.is_some() { return None; }
        Some(Self { fd: pg.s?.into_fd(), r: pg.r, at: pg.at, w: pg.w, stmts: pg.stmts, cache: pg.cache, wait: pg.wait,
            #[cfg(feature = "jobs")]
            ring: pg.ring })
    }
    #[inline(never)]
    fn attach(self) -> Option<Pg> {
        Some(Pg { s: Some(Io::new(self.fd).ok()?), r: self.r, at: self.at, w: self.w, stmts: self.stmts, cache: self.cache,
            state: State::Idle, begin: false, wait: self.wait,
            #[cfg(feature = "listen")]
            notifications: None,
            #[cfg(feature = "jobs")]
            ring: self.ring })
    }
}

struct Remote { local: Waiting, wake: Option<Waker>, notified: Option<Instant> }
struct Pool {
    open: usize, serial: u64, wait: Vec<Remote>, free: Vec<(Parked, Instant)>,
}
struct Shared {
    settings: Settings, pool: Pool, users: usize, reapers: Vec<(usize, Waker)>, alarmed: bool,
    clocks: Vec<(usize, Waker)>, expires: Option<Instant>, handoff: Option<Instant>,
}
type Registry = Vec<(usize, Shared)>;
static GROUPS: Mutex<Registry> = Mutex::new(Vec::new());
thread_local! {
    static OWNER: u8 = const { 0 };
    static CLOCK: Cell<Option<u32>> = const { Cell::new(None) };
}

#[inline(never)]
fn lock(mutex: &Mutex<Registry>) -> MutexGuard<'_, Registry> { mutex.lock().unwrap_or_else(|e| e.into_inner()) }
fn loop_id() -> usize { OWNER.with(|p| std::ptr::from_ref(p).addr()) }
fn find(groups: &mut Registry) -> Option<&mut Shared> {
    let id = rt::group();
    groups.iter_mut().find(|(group, _)| *group == id).map(|(_, state)| state)
}
#[inline(never)]
fn locked() -> (MutexGuard<'static, Registry>, usize) {
    let id = rt::group();
    let groups = lock(&GROUPS);
    let index = groups.iter().position(|(group, _)| *group == id).unwrap();
    (groups, index)
}
fn with_shared<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    let (mut groups, i) = locked();
    f(&mut groups[i].1)
}
fn leave(groups: &mut Registry) {
    let id = rt::group();
    if let Some(i) = groups.iter().position(|(group, _)| *group == id) { groups.swap_remove(i); }
    if groups.is_empty() { *groups = Vec::new(); }
}

fn start_reaper() {
    let start = pool(|p| !std::mem::replace(&mut p.reaping, true));
    if start { rt::spawn(reap_idle()); }
}
fn enter() -> bool {
    let mut groups = lock(&GROUPS);
    let Some(state) = find(&mut groups) else { return false; };
    state.users += 1;
    drop(groups);
    rt::on_end(end_local);
    start_reaper();
    start_clock();
    true
}
fn grow() {
    // The main loop may start another worker before observing that the previous one retired.
    if matches!(ROUTE.get(), Route::Group(_)) { return; }
    rt::on_end(end_local);
    let (settings, pool) = pool(|p| {
        let mut wait = Vec::new();
        while let Some(local) = p.wait.pop_front() {
            rt::wake(local.task);
            wait.push(Remote { local, wake: None, notified: None });
        }
        p.wait = Default::default();
        let mut open = std::mem::take(&mut p.open);
        let mut free = Vec::new();
        for (pg, at) in std::mem::take(&mut p.free) {
            if let Some(c) = Parked::take(pg) { free.push((c, at)); }
            else { open -= 1; }
        }
        (p.settings(), Pool { open, serial: p.serial, wait, free })
    });
    let expires = pool.wait.iter().map(|w| w.local.deadline).min();
    let state = Shared { settings, pool, users: 1, reapers: Vec::new(), alarmed: false, clocks: Vec::new(), expires, handoff: None };
    lock(&GROUPS).push((rt::group(), state));
    ROUTE.set(Route::Group(&API));
    start_reaper();
    start_clock();
}
fn shrink() {
    // The runtime has already dropped the other loops' tasks and run their end hooks.
    with_shared(|s| pool(|p| {
        p.configure(s.settings);
        p.open = s.pool.open;
        p.serial = s.pool.serial;
        for (c, at) in std::mem::take(&mut s.pool.free) {
            if let Some(pg) = c.attach() { p.free.push((pg, at)); }
            else { p.open -= 1; }
        }
        p.wait.extend(s.pool.wait.drain(..).map(|w| w.local));
        if let Some(w) = p.wait.front() {
            rt::wake(w.task);
            if !std::mem::replace(&mut p.expiring, true) { rt::spawn(expire_waiters()); }
        }
        alert(&s.reapers);
    }));
    leave(&mut lock(&GROUPS));
}
fn end() {
    let mut groups = lock(&GROUPS);
    let state = find(&mut groups).unwrap();
    let id = loop_id();
    state.reapers.retain(|(i, _)| *i != id);
    state.clocks.retain(|(i, _)| *i != id);
    state.users -= 1;
    if state.users == 0 { leave(&mut groups); }
    else { alert(&state.reapers); }
}
fn settings(change: Option<Setting>) -> Settings {
    with_shared(|s| { if let Some(change) = change { s.settings.set(change); } s.settings })
}

fn available(p: &Pool, max: usize) -> usize { p.free.len() + max.saturating_sub(p.open) }
const GRACE: Duration = Duration::from_millis(3);
impl Remote {
    fn ready(&self, now: Instant, polling: Option<u64>) -> bool {
        self.local.deadline > now && (polling == Some(self.local.serial) || self.notified.is_none_or(|until| until > now))
    }
}
// A reservation lasts long enough for an ordinary loop turn. A loop that fails
// to poll within that time keeps its place, but the next ready caller can use it.
fn reserve(p: &mut Pool, max: usize, now: Instant) -> bool {
    let mut n = available(p, max);
    if n == 0 { return false; }
    for w in p.wait.iter_mut().filter(|w| w.ready(now, None)) {
        if n == 0 { return true; }
        n -= 1;
        if w.notified.is_none() {
            w.notified = Some(now + GRACE);
            if let Some(wake) = &w.wake { wake.wake_by_ref(); }
        }
    }
    false
}
fn alert(clocks: &[(usize, Waker)]) { for (_, wake) in clocks { wake.wake_by_ref(); } }
fn wake_waiters(s: &mut Shared, now: Instant) {
    if reserve(&mut s.pool, s.settings.max, now) && s.handoff.is_none() {
        // Keep this alarm until it fires. Busy callers can claim and return every
        // slot between clock polls without waking all the loops on each return.
        s.handoff = Some(now + GRACE);
        alert(&s.clocks);
    }
}
fn remove(p: &mut Pool, serial: u64) {
    if let Some(i) = p.wait.iter().position(|w| w.local.serial == serial) { p.wait.remove(i); }
}
fn cancel(serial: u64) { with_shared(|s| { remove(&mut s.pool, serial); wake_waiters(s, Instant::now()); }); }
fn poll(waiter: &mut Waiter, deadline: Instant, wake: &Waker) -> Option<Conn> {
    with_shared(|s| {
        let p = &mut s.pool;
        let max = s.settings.max;
        let n = available(p, max);
        let serial = waiter.0.map(|(serial, _)| serial);
        let now = Instant::now();
        let mut oldest = p.wait.iter().filter(|w| w.ready(now, serial)).take(n);
        let turn = match serial {
            Some(serial) => oldest.any(|w| w.local.serial == serial),
            None => oldest.count() < n,
        };
        if turn {
            let conn = if let Some(c) = take(p) { Some(Conn(Some(c))) }
                else if p.open < max { p.open += 1; Some(Conn(None)) }
                else { None };
            if conn.is_some() {
                if let Some((serial, _)) = waiter.0.take() { remove(p, serial); }
                wake_waiters(s, now);
                return conn;
            }
        }
        let task = rt::current();
        if let Some((serial, _)) = waiter.0 {
            if let Some(w) = p.wait.iter_mut().find(|w| w.local.serial == serial) {
                w.notified = None;
                if w.local.task != task || w.wake.is_none() {
                    w.local.task = task;
                    w.wake = Some(wake.clone());
                }
            }
        } else {
            p.serial = p.serial.wrapping_add(1);
            p.wait.push(Remote { local: Waiting { serial: p.serial, task, deadline }, wake: Some(wake.clone()), notified: None });
            waiter.0 = Some((p.serial, deadline));
            if s.expires.is_none_or(|at| deadline < at) {
                s.expires = Some(deadline);
                alert(&s.clocks);
            }
        }
        wake_waiters(s, now);
        None
    })
}
#[inline(never)]
fn take(p: &mut Pool) -> Option<Pg> {
    while let Some((c, _)) = p.free.pop() {
        if let Some(pg) = c.attach().filter(Pg::healthy) { return Some(pg); }
        p.open -= 1;
    }
    None
}
fn retry() -> Option<Pg> {
    with_shared(|s| {
        if !s.pool.wait.is_empty() { return None; }
        take(&mut s.pool).inspect(|_| s.pool.open -= 1)
    })
}
fn start_clock() {
    if let Some(task) = CLOCK.get() {
        if task != u32::MAX { rt::wake(task); }
    } else {
        CLOCK.set(Some(u32::MAX));
        rt::spawn(watch_waiters());
    }
}
async fn watch_waiters() {
    CLOCK.set(Some(rt::current()));
    // Keep the ordinary deadline armed when a short handoff is needed. Each loop
    // can advance the queue even if the one returning the socket stops polling.
    let (mut timeout, mut handoff) = (pin!(rt::sleep(Duration::ZERO)), pin!(rt::sleep(Duration::ZERO)));
    let (mut timed, mut handed) = (None, None);
    poll_fn(|cx| {
        if super::backend().is_none() { return Poll::<()>::Pending; }
        let (expires, next) = expire(cx.waker());
        let now = Instant::now();
        for (mut sleep, armed, until) in [(timeout.as_mut(), &mut timed, expires), (handoff.as_mut(), &mut handed, next)] {
            if armed.is_some_and(|at| at <= now) { *armed = None; }
            if let Some(at) = until && armed.is_none_or(|old| at < old) {
                *armed = Some(at);
                sleep.set(rt::sleep(at.saturating_duration_since(now)));
            }
            if armed.is_some() && sleep.poll(cx).is_ready() { cx.waker().wake_by_ref(); }
        }
        Poll::Pending
    }).await
}
#[inline(never)]
fn expire(wake: &Waker) -> (Option<Instant>, Option<Instant>) {
    with_shared(|s| {
        let id = loop_id();
        if !s.clocks.iter().any(|(i, _)| *i == id) { s.clocks.push((id, wake.clone())); }
        expire_pool(s, Instant::now());
        (s.expires, s.handoff)
    })
}
fn expire_pool(s: &mut Shared, now: Instant) {
    if s.expires.is_some_and(|at| at <= now) {
        // Different loops can join the FIFO in a different order from when they started waiting.
        let mut next = None;
        s.pool.wait.retain(|w| {
            if w.local.deadline <= now {
                if let Some(wake) = &w.wake { wake.wake_by_ref(); }
                return false;
            }
            next = Some(next.map_or(w.local.deadline, |at: Instant| at.min(w.local.deadline)));
            true
        });
        s.expires = next;
    }
    if s.handoff.is_some_and(|at| at <= now) { s.handoff = None; }
    wake_waiters(s, now);
}
fn put(c: Option<Pg>) {
    let c = c.filter(|c| c.state == State::Idle).and_then(Parked::take);
    with_shared(|s| {
        let p = &mut s.pool;
        let now = Instant::now();
        if let Some(c) = c { p.free.push((c, now)); }
        else { p.open -= 1; }
        if !s.alarmed && s.settings.idle.0.is_some() && p.open > s.settings.min && !p.free.is_empty() {
            s.alarmed = true;
            alert(&s.reapers);
        }
        wake_waiters(s, now);
    });
}
fn reap(wake: &Waker) -> Poll<Option<Duration>> {
    with_shared(|s| {
        let id = loop_id();
        if !s.reapers.iter().any(|(i, _)| *i == id) { s.reapers.push((id, wake.clone())); }
        let p = &mut s.pool;
        let mut wait = None;
        let before = p.open;
        if let Some(idle) = s.settings.idle.0 {
            while p.open > s.settings.min && let Some((_, since)) = p.free.first() {
                let left = idle.saturating_sub(since.elapsed());
                if !left.is_zero() { wait = Some(left); break; }
                p.free.remove(0);
                p.open -= 1;
            }
        }
        if p.free.is_empty() { p.free = Vec::new(); }
        let closed = p.open != before;
        if closed { wake_waiters(s, Instant::now()); }
        s.alarmed = wait.is_some();
        wait.map_or(Poll::Pending, |d| Poll::Ready(Some(d)))
    })
}
#[cfg(any(test, feature = "test"))]
fn clear() { with_shared(|s| { s.pool.open -= s.pool.free.len(); s.pool.free = Vec::new(); }); }

#[cfg(test)]
mod ownership_tests {
    use super::*;
    use std::{io::Write, os::unix::net::UnixStream, sync::mpsc};

    #[test]
    fn parked_socket_and_protocol_buffers_move_to_another_runtime() {
        let (source, mut peer) = UnixStream::pair().unwrap();
        source.set_nonblocking(true).unwrap();
        let (send, receive) = mpsc::sync_channel(1);
        crate::fuzz::block_on(move || async move {
            let pg = Parked { fd: source.into(), r: b"previous".to_vec(), at: 2, w: b"output".to_vec(), stmts: Vec::new(), cache: true, wait: 0,
                #[cfg(feature = "jobs")] ring: false }.attach().unwrap();
            send.send(Parked::take(pg).unwrap()).unwrap();
        });
        peer.write_all(b"next").unwrap();
        let parked = receive.recv().unwrap();
        crate::fuzz::block_on(move || async move {
            let pg = parked.attach().unwrap();
            assert_eq!((pg.r.as_slice(), pg.at, pg.w.as_slice()), (&b"previous"[..], 2, &b"output"[..]));
            let mut data = Vec::new();
            assert_eq!(pg.s.as_ref().unwrap().read(&mut data, 1).await.unwrap(), 4);
            assert_eq!(data, b"next");
        });
    }
}

#[cfg(test)]
#[path = "tests.rs"]
pub(crate) mod tests;
