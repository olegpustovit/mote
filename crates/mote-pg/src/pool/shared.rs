use super::{Backend, Conn, ROUTE, Route, SHARED, Setting, Settings, Waiter, Waiting, end as end_local, expire_waiters, pool, reap_idle};
use crate::{Pg, State, Statement};
use mote::rt::{self, Io};
use std::{collections::VecDeque, os::fd::OwnedFd, sync::{Mutex, MutexGuard}, task::{Poll, Waker}, time::{Duration, Instant}};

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

static API: Backend = Backend { enter, shrink, end, poll, cancel, put, settings, retry, expire, reap,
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

struct Remote { local: Waiting, wake: Option<Waker>, notified: bool }
struct Pool {
    open: usize, serial: u64, wait: VecDeque<Remote>, free: Vec<(Parked, Instant)>,
}
struct Shared { settings: Settings, pool: Pool, users: usize, reapers: Vec<(usize, Waker)>, alarmed: bool }
type Registry = Vec<(usize, Shared)>;
static GROUPS: Mutex<Registry> = Mutex::new(Vec::new());
thread_local!(static OWNER: u8 = const { 0 });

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
    true
}
fn grow() {
    // The main loop may start another worker before observing that the previous one retired.
    if matches!(ROUTE.get(), Route::Group(_)) { return; }
    rt::on_end(end_local);
    let (settings, pool) = pool(|p| {
        let mut wait = VecDeque::new();
        while let Some(local) = p.wait.pop_front() {
            rt::wake(local.task);
            wait.push_back(Remote { local, wake: None, notified: false });
        }
        p.wait = VecDeque::new();
        let mut open = std::mem::take(&mut p.open);
        let mut free = Vec::new();
        for (pg, at) in std::mem::take(&mut p.free) {
            if let Some(c) = Parked::take(pg) { free.push((c, at)); }
            else { open -= 1; }
        }
        (p.settings(), Pool { open, serial: p.serial, wait, free })
    });
    let state = Shared { settings, pool, users: 1, reapers: Vec::new(), alarmed: false };
    lock(&GROUPS).push((rt::group(), state));
    ROUTE.set(Route::Group(&API));
    start_reaper();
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
        while let Some(w) = s.pool.wait.pop_front() { p.wait.push_back(w.local); }
        if let Some(w) = p.wait.front() { rt::wake(w.task); }
        for (_, wake) in &s.reapers { wake.wake_by_ref(); }
    }));
    leave(&mut lock(&GROUPS));
}
fn end() {
    let mut groups = lock(&GROUPS);
    let state = find(&mut groups).unwrap();
    state.reapers.retain(|(id, _)| *id != loop_id());
    state.users -= 1;
    if state.users == 0 { leave(&mut groups); }
    else { for (_, wake) in &state.reapers { wake.wake_by_ref(); } }
}
fn settings(change: Option<Setting>) -> Settings {
    with_shared(|s| { if let Some(change) = change { s.settings.set(change); } s.settings })
}

fn available(p: &Pool, max: usize) -> usize { p.free.len() + max.saturating_sub(p.open) }
fn wake_waiters(p: &mut Pool, max: usize) {
    let n = available(p, max);
    for w in p.wait.iter_mut().take(n) {
        // A busy loop might see many returns to the pool before it next polls its waiter.
        if !std::mem::replace(&mut w.notified, true) && let Some(wake) = &w.wake { wake.wake_by_ref(); }
    }
}
fn remove(p: &mut Pool, max: usize, serial: u64) {
    if let Some(i) = p.wait.iter().position(|w| w.local.serial == serial) {
        p.wait.remove(i);
        wake_waiters(p, max);
    }
}
fn cancel(serial: u64) { with_shared(|s| remove(&mut s.pool, s.settings.max, serial)); }
fn poll(waiter: &mut Waiter, deadline: Instant, wake: &Waker) -> Option<Conn> {
    with_shared(|s| {
        let p = &mut s.pool;
        let max = s.settings.max;
        let n = available(p, max);
        // Reserve only the slots the oldest callers can consume.
        let turn = match waiter.0 {
            Some((serial, _)) => p.wait.iter().take(n).any(|w| w.local.serial == serial),
            None => p.wait.is_empty() || p.wait.len() < n,
        };
        if turn {
            let conn = if let Some(c) = take(p) { Some(Conn(Some(c))) }
                else if p.open < max { p.open += 1; Some(Conn(None)) }
                else { None };
            if conn.is_some() {
                if let Some((serial, _)) = waiter.0.take() { remove(p, max, serial); }
                return conn;
            }
        }
        let task = rt::current();
        if let Some((serial, _)) = waiter.0 {
            if let Some(w) = p.wait.iter_mut().find(|w| w.local.serial == serial) {
                w.notified = false;
                if w.local.task != task || w.wake.is_none() {
                    w.local.task = task;
                    w.wake = Some(wake.clone());
                }
            }
        } else {
            p.serial = p.serial.wrapping_add(1);
            p.wait.push_back(Remote { local: Waiting { serial: p.serial, task, deadline }, wake: Some(wake.clone()), notified: false });
            waiter.0 = Some((p.serial, deadline));
        }
        if pool(|p| !std::mem::replace(&mut p.expiring, true)) { rt::spawn(expire_waiters()); }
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
fn expire() -> Option<Instant> {
    let now = Instant::now();
    with_shared(|s| {
        // Different loops can join the FIFO in a different order from when they started waiting.
        let p = &mut s.pool;
        let old_len = p.wait.len();
        let mut next = None;
        p.wait.retain(|w| {
            if w.local.deadline <= now {
                if let Some(wake) = &w.wake { wake.wake_by_ref(); }
                return false;
            }
            next = Some(next.map_or(w.local.deadline, |at: Instant| at.min(w.local.deadline)));
            true
        });
        if p.wait.len() != old_len { wake_waiters(p, s.settings.max); }
        next
    })
}
fn put(c: Option<Pg>) {
    let c = c.filter(|c| c.state == State::Idle).and_then(Parked::take);
    with_shared(|s| {
        let p = &mut s.pool;
        if let Some(c) = c { p.free.push((c, Instant::now())); }
        else { p.open -= 1; }
        wake_waiters(p, s.settings.max);
        if !s.alarmed && s.settings.idle.0.is_some() && p.open > s.settings.min && !p.free.is_empty() {
            s.alarmed = true;
            for (_, wake) in &s.reapers { wake.wake_by_ref(); }
        }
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
        if p.open != before { wake_waiters(p, s.settings.max); }
        s.alarmed = wait.is_some();
        wait.map_or(Poll::Pending, |d| Poll::Ready(Some(d)))
    })
}
#[cfg(any(test, feature = "test"))]
fn clear() { with_shared(|s| { s.pool.open -= s.pool.free.len(); s.pool.free = Vec::new(); }); }

#[cfg(test)]
#[path = "tests.rs"]
pub(crate) mod tests;
