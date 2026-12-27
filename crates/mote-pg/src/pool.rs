use crate::{Error, Pg, State, Statement, refused};
use mote::rt::{self, Io};
use std::{cell::{Cell, RefCell}, collections::VecDeque, future::poll_fn, io, os::fd::OwnedFd, sync::{Arc, Mutex, MutexGuard}, task::{Poll, Waker}, time::{Duration, Instant}};

/// How long get waits for a slot, including reconnect attempts.
const WAIT: Duration = Duration::from_secs(10);
const IDLE_SECS: u64 = 10;

/// How long a connection with nothing to do stays open, for the pool and for a [`Feed`](crate::Feed).
/// `None` keeps connections open, as an ordinary pool does. Read from a setting: seconds (decimals
/// allowed), or `0` or `keep` for `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Idle(pub Option<Duration>);
impl Default for Idle { fn default() -> Self { Self(Some(Duration::from_secs(IDLE_SECS))) } }
impl std::str::FromStr for Idle {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const WHAT: &str = "expected seconds, 0 or keep";
        if s == "keep" { return Ok(Self(None)); }
        let after = s.parse().ok().and_then(|secs| Duration::try_from_secs_f64(secs).ok()).ok_or(WHAT)?;
        Ok(Self((!after.is_zero()).then_some(after)))
    }
}

#[derive(Clone, Copy)]
struct Settings { url: &'static str, max: usize, min: usize, idle: Idle }
const DEFAULT: Settings = Settings { url: "", max: 2, min: 0, idle: Idle(Some(Duration::from_secs(IDLE_SECS))) };
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(|e| e.into_inner()) }

/// Sets the pool URL and connection limit for all loops in the group. Call before first use.
pub fn configure(url: &'static str, max: usize) { set(|s| { s.url = url; s.max = max.max(1); }); }
/// Sets how long quiet connections stay open. Call it beside [configure].
pub fn set_idle(idle: Idle) { set(|s| s.idle = idle); }
/// Keeps up to this many connections open however long they are quiet. They open on demand.
pub fn keep_open(min: usize) { set(|s| s.min = min); }
fn set(f: impl FnOnce(&mut Settings)) {
    if rt::running() == 0 {
        rt::on_grow(grow);
    } else if shared() {
        with_shared(|s| f(&mut s.settings));
        return;
    }
    let mut settings = LOCAL_SETTINGS.get();
    f(&mut settings);
    LOCAL_SETTINGS.set(settings);
}

fn configuration() -> Settings {
    if shared() { with_shared(|s| s.settings) } else { LOCAL_SETTINGS.get() }
}
#[cfg(feature = "listen")]
pub(crate) fn settings() -> (&'static str, Idle) { let s = configuration(); (s.url, s.idle) }

/// The idle protocol state and socket can travel once the socket has left epoll.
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

struct Waiting { serial: u64, task: u32, notified: bool, deadline: Instant, remote: Option<Waker> }
struct Pool<C> {
    open: usize, serial: u64, wait: VecDeque<Waiting>,
    free: Vec<(C, Instant)>, // oldest first
}
impl<C> Pool<C> {
    const fn new() -> Self { Self { open: 0, serial: 0, wait: VecDeque::new(), free: Vec::new() } }
    fn move_to<N>(&mut self, mut convert: impl FnMut(C) -> Option<N>) -> Pool<N> {
        let Self { mut open, serial, wait, free } = std::mem::replace(self, Self::new());
        let free = free.into_iter().filter_map(|(c, at)| {
            let c = convert(c);
            open -= usize::from(c.is_none());
            c.map(|c| (c, at))
        }).collect();
        Pool { open, serial, wait, free }
    }
    #[cfg(any(test, feature = "test"))]
    fn clear(&mut self) { self.open -= self.free.len(); self.free = Vec::new(); }
}
struct Shared { settings: Settings, pool: Pool<Parked>, users: usize, reapers: Vec<(usize, Waker)>, alarmed: bool }
type Groups = Vec<(usize, Arc<Mutex<Shared>>)>;
static GROUPS: Mutex<Groups> = Mutex::new(Vec::new());

fn leave(groups: &mut Groups) {
    let id = rt::group();
    groups.retain(|(group, _)| *group != id);
    if groups.is_empty() { *groups = Vec::new(); }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode { Fresh, Local, Shared }
thread_local! {
    static MODE: Cell<Mode> = const { Cell::new(Mode::Fresh) };
    static LOCAL_SETTINGS: Cell<Settings> = const { Cell::new(DEFAULT) };
    static POOL: RefCell<Pool<Pg>> = const { RefCell::new(Pool::new()) };
    static GROUP_POOL: RefCell<Option<Arc<Mutex<Shared>>>> = const { RefCell::new(None) };
    static EXPIRING: Cell<bool> = const { Cell::new(false) };
    static REAPING: Cell<bool> = const { Cell::new(false) };
}
fn pool<R>(f: impl FnOnce(&mut Pool<Pg>) -> R) -> R { POOL.with_borrow_mut(f) }
fn loop_id() -> usize { MODE.with(|m| std::ptr::from_ref(m).addr()) }
fn with_shared<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    GROUP_POOL.with_borrow(|p| f(&mut lock(p.as_ref().unwrap())))
}

fn shared() -> bool {
    let mode = MODE.get();
    mode != Mode::Local && shared_mode(mode)
}

#[cold]
#[inline(never)]
fn shared_mode(mode: Mode) -> bool {
    match mode {
        Mode::Local => false,
        Mode::Shared if rt::running() > 1 => true,
        Mode::Shared => {
            // All other loops have run their end hooks before the count goes down.
            with_shared(|s| {
                LOCAL_SETTINGS.set(s.settings);
                pool(|p| {
                    *p = s.pool.move_to(Parked::attach);
                    for w in &mut p.wait { w.remote = None; w.notified = false; }
                    wake_waiters(p, s.settings.max, false);
                });
            });
            GROUP_POOL.take();
            leave(&mut lock(&GROUPS));
            MODE.set(Mode::Local);
            false
        }
        Mode::Fresh => {
            rt::on_grow(grow);
            rt::on_end(end);
            if rt::running() > 1 {
                join();
                true
            } else {
                MODE.set(Mode::Local);
                false
            }
        }
    }
}

fn join() {
    let mut groups = lock(&GROUPS);
    let id = rt::group();
    let state = if let Some((_, state)) = groups.iter().find(|(group, _)| *group == id) { state.clone() }
    else {
        let state = Arc::new(Mutex::new(Shared {
            settings: LOCAL_SETTINGS.get(), pool: Pool::new(), users: 0, reapers: Vec::new(), alarmed: false,
        }));
        groups.push((id, state.clone()));
        state
    };
    lock(&state).users += 1;
    GROUP_POOL.replace(Some(state));
    MODE.set(Mode::Shared);
    start_reaper();
}

// Publish the settings even when a worker will make the group's first query.
fn grow() {
    if MODE.get() == Mode::Shared { return; }
    rt::on_end(end);
    join();
    with_shared(|s| s.pool = pool(|p| {
        for w in &p.wait { rt::wake(w.task); }
        p.move_to(Parked::take)
    }));
}

fn end() {
    match MODE.replace(Mode::Fresh) {
        Mode::Local => pool(|p| *p = Pool::new()),
        Mode::Shared => {
            let mut groups = lock(&GROUPS);
            let last = with_shared(|s| {
                s.reapers.retain(|(id, _)| *id != loop_id());
                s.users -= 1;
                if s.users > 0 { for (_, wake) in &s.reapers { wake.wake_by_ref(); } }
                s.users == 0
            });
            GROUP_POOL.take();
            if last { leave(&mut groups); }
        }
        Mode::Fresh => {}
    }
}

/// A connection from the pool, used as a [Pg] and given back on drop.
pub struct Conn(Option<Pg>);
impl std::ops::Deref for Conn { type Target = Pg; fn deref(&self) -> &Pg { self.0.as_ref().unwrap() } }
impl std::ops::DerefMut for Conn { fn deref_mut(&mut self) -> &mut Pg { self.0.as_mut().unwrap() } }

fn wake(w: &Waiting, shared: bool) {
    if let Some(remote) = &w.remote { remote.wake_by_ref(); }
    else if !shared { rt::wake(w.task); } // Growth already woke waiters moved from the local queue.
}
fn available<C>(p: &Pool<C>, max: usize) -> usize { p.free.len() + max.saturating_sub(p.open) }
fn wake_waiters<C>(p: &mut Pool<C>, max: usize, shared: bool) {
    if !shared {
        if let Some(w) = p.wait.front() { rt::wake(w.task); }
        return;
    }
    let n = available(p, max);
    for w in p.wait.iter_mut().take(n) {
        // A loop may be busy for many returns to the pool. Queue only one wake for the waiter.
        if !std::mem::replace(&mut w.notified, true) { wake(w, shared); }
    }
}

#[derive(Default)]
struct Waiter(Option<u64>);
impl Waiter {
    fn remove<C>(&mut self, p: &mut Pool<C>, max: usize, shared: bool) {
        let Some(serial) = self.0.take() else { return };
        if let Some(i) = p.wait.iter().position(|w| w.serial == serial) {
            p.wait.remove(i);
            if shared || i == 0 { wake_waiters(p, max, shared); }
        }
    }
    fn poll<C>(&mut self, p: &mut Pool<C>, max: usize, deadline: Instant, remote: Option<&Waker>, attach: impl FnMut(C) -> Option<Pg>) -> Poll<Option<Pg>> {
        let shared = remote.is_some();
        let turn = if shared {
            // Give the oldest callers first claim to the available slots. Another slot can
            // still be used while the oldest caller's loop comes around to polling it.
            let n = available(p, max);
            match self.0 {
                Some(serial) => p.wait.iter().take(n).any(|w| w.serial == serial),
                None => p.wait.is_empty() || p.wait.len() < n,
            }
        } else {
            match self.0 {
                Some(serial) => p.wait.front().is_some_and(|w| w.serial == serial),
                None => p.wait.is_empty(),
            }
        };
        if turn {
            let conn = if let Some(c) = take(p, attach) { Some(c) }
                else if p.open < max { p.open += 1; None }
                else { return self.wait(p, deadline, remote); };
            if shared { self.remove(p, max, true); }
            else if self.0.take().is_some() {
                p.wait.pop_front();
                wake_waiters(p, max, false);
            }
            return Poll::Ready(conn);
        }
        self.wait(p, deadline, remote)
    }
    #[cold]
    fn wait<C>(&mut self, p: &mut Pool<C>, deadline: Instant, remote: Option<&Waker>) -> Poll<Option<Pg>> {
        let task = rt::current();
        if let Some(serial) = self.0 {
            if let Some(remote) = remote && let Some(w) = p.wait.iter_mut().find(|w| w.serial == serial) {
                w.notified = false;
                if w.task != task || w.remote.is_none() {
                    w.task = task;
                    w.remote = Some(remote.clone());
                }
            }
        } else {
            p.serial = p.serial.wrapping_add(1);
            p.wait.push_back(Waiting { serial: p.serial, task, notified: false, deadline, remote: remote.cloned() });
            self.0 = Some(p.serial);
        }
        if !EXPIRING.replace(true) { rt::spawn(expire_waiters()); }
        Poll::Pending
    }
}
impl Drop for Waiter {
    fn drop(&mut self) {
        if self.0.is_none() { return; }
        if shared() { with_shared(|s| self.remove(&mut s.pool, s.settings.max, true)); }
        else { pool(|p| self.remove(p, LOCAL_SETTINGS.get().max, false)); }
    }
}

/// Gets a connection, opening one if the pool has room. It waits for one to come free, and tries
/// again while the server refuses (restarting, or too many clients), 10 s at most in all.
/// An abandoned operation or open transaction makes the slot reconnect.
pub fn get() -> impl std::future::Future<Output = Result<Conn, Error>> { get_for(WAIT) }

async fn get_for(wait: Duration) -> Result<Conn, Error> {
    let deadline = Instant::now() + wait;
    let mut waiter = Waiter::default();
    let mut slot = poll_fn(|cx| {
        if waiter.0.is_some() && Instant::now() >= deadline {
            return Poll::Ready(Err(io::Error::from(io::ErrorKind::TimedOut)));
        }
        let conn = if shared() {
            with_shared(|s| waiter.poll(&mut s.pool, s.settings.max, deadline, Some(cx.waker()), Parked::attach))
        } else { pool(|p| waiter.poll(p, LOCAL_SETTINGS.get().max, deadline, None, Some)) };
        conn.map(|c| Ok(Conn(c)))
    }).await?;
    if slot.0.is_none() { open(&mut slot, deadline).await?; }
    Ok(slot)
}

fn take<C>(p: &mut Pool<C>, mut attach: impl FnMut(C) -> Option<Pg>) -> Option<Pg> {
    while let Some((c, _)) = p.free.pop() {
        if let Some(pg) = attach(c).filter(Pg::healthy) { return Some(pg); }
        p.open -= 1;
    }
    None
}

/// Fills a slot that has been counted as open. Dropping the slot, as a cancelled caller does, frees it.
#[cold]
async fn open(slot: &mut Conn, deadline: Instant) -> Result<(), Error> {
    let url = configuration().url;
    let mut pause = Duration::from_millis(10);
    loop {
        match Pg::connect(url).await {
            Ok(pg) => { slot.0 = Some(pg); return Ok(()); }
            Err(e) if !refused(&e) || Instant::now() + pause >= deadline || rt::draining() => return Err(e),
            Err(_) => {}
        }
        rt::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_millis(500));
        // A returned connection can replace the slot after queued callers have had their turn.
        let c = if shared() { with_shared(|s| retry_free(&mut s.pool, Parked::attach)) }
            else { pool(|p| retry_free(p, Some)) };
        if let Some(pg) = c { slot.0 = Some(pg); return Ok(()); }
    }
}
fn retry_free<C>(p: &mut Pool<C>, attach: impl FnMut(C) -> Option<Pg>) -> Option<Pg> {
    if !p.wait.is_empty() { return None; }
    let c = take(p, attach)?;
    p.open -= 1;
    Some(c)
}

fn expire<C>(p: &mut Pool<C>, max: usize, shared: bool) -> Option<Instant> {
    let now = Instant::now();
    if shared {
        // Different loops can join the FIFO in a different order from when they started waiting.
        let old_len = p.wait.len();
        let mut next = None;
        p.wait.retain(|w| {
            if w.deadline <= now { wake(w, true); return false; }
            next = Some(next.map_or(w.deadline, |at: Instant| at.min(w.deadline)));
            true
        });
        if p.wait.len() != old_len { wake_waiters(p, max, true); }
        return next;
    }
    let mut expired = false;
    while p.wait.front().is_some_and(|w| w.deadline <= now) {
        wake(&p.wait.pop_front().unwrap(), false);
        expired = true;
    }
    if expired { wake_waiters(p, max, false); }
    p.wait.front().map(|w| w.deadline)
}

// One timer per loop covers the queue, even when requests are abandoned in large numbers.
async fn expire_waiters() {
    loop {
        let until = if shared() { with_shared(|s| expire(&mut s.pool, s.settings.max, true)) } else { pool(|p| expire(p, LOCAL_SETTINGS.get().max, false)) };
        let Some(until) = until else { EXPIRING.set(false); return; };
        rt::sleep(until.saturating_duration_since(Instant::now())).await;
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let connection = self.0.take().filter(|c| c.state == State::Idle);
        let mode = MODE.get();
        if mode == Mode::Fresh { return; }
        if mode == Mode::Shared && shared_mode(mode) { put_shared(connection); }
        else {
            let reap = pool(|p| put(p, connection, LOCAL_SETTINGS.get(), false));
            if reap { start_reaper(); }
        }
    }
}
fn put<C>(p: &mut Pool<C>, c: Option<C>, settings: Settings, shared: bool) -> bool {
    if let Some(c) = c { p.free.push((c, Instant::now())); }
    else { p.open -= 1; }
    wake_waiters(p, settings.max, shared);
    settings.idle.0.is_some() && p.open > settings.min && !p.free.is_empty()
}

#[cold]
fn put_shared(c: Option<Pg>) {
    let c = c.and_then(Parked::take);
    with_shared(|s| {
        if put(&mut s.pool, c, s.settings, true) && !s.alarmed {
            s.alarmed = true;
            for (_, wake) in &s.reapers { wake.wake_by_ref(); }
        }
    });
}

fn reap<C>(p: &mut Pool<C>, settings: Settings, shared: bool) -> Option<Duration> {
    let mut closed = false;
    if let Some(idle) = settings.idle.0 {
        while p.open > settings.min && let Some((_, since)) = p.free.first() {
            let left = idle.saturating_sub(since.elapsed());
            if !left.is_zero() {
                if closed { wake_waiters(p, settings.max, shared); }
                return Some(left);
            }
            p.free.remove(0);
            p.open -= 1;
            closed = true;
        }
    }
    if p.free.is_empty() { p.free = Vec::new(); }
    if closed { wake_waiters(p, settings.max, shared); }
    None
}

fn start_reaper() {
    if !REAPING.replace(true) { rt::spawn(reap_idle()); }
}

async fn reap_idle() {
    loop {
        let wait = poll_fn(|cx| {
            if shared() {
                with_shared(|s| {
                    let id = loop_id();
                    if !s.reapers.iter().any(|(i, _)| *i == id) { s.reapers.push((id, cx.waker().clone())); }
                    let wait = reap(&mut s.pool, s.settings, true);
                    s.alarmed = wait.is_some();
                    wait.map_or(Poll::Pending, |d| Poll::Ready(Some(d)))
                })
            } else { Poll::Ready(pool(|p| reap(p, LOCAL_SETTINGS.get(), false))) }
        }).await;
        let Some(wait) = wait else { REAPING.set(false); return; };
        rt::sleep(wait).await;
    }
}

#[cfg(any(test, feature = "test"))]
pub(crate) fn clear_idle() {
    if MODE.get() == Mode::Fresh { return; }
    if shared() { with_shared(|s| s.pool.clear()); }
    else { pool(Pool::clear); }
}

#[cfg(test)]
#[test]
fn cancelled_waiters_share_expiration_and_leave_the_queue() {
    crate::test::run(async |schema| {
        configure(schema.url().to_owned().leak(), 1);
        let held = get().await?;
        let mut next = std::pin::pin!(get());
        {
            let mut first = std::pin::pin!(get());
            poll_fn(|cx| {
                assert!(first.as_mut().poll(cx).is_pending());
                assert!(next.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            }).await;
            assert_eq!(pool(|p| p.wait.len()), 2);
        }
        for _ in 0..128 {
            let mut abandoned = std::pin::pin!(get());
            poll_fn(|cx| { assert!(abandoned.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        }
        pool(|p| {
            assert!(EXPIRING.get());
            assert_eq!(p.wait.len(), 1);
        });
        drop(held);
        let mut conn = next.await?;
        assert_eq!(conn.batch("SELECT 1").await?, 1);
        assert!(pool(|p| p.wait.is_empty()));
        Ok(())
    });
}

#[cfg(test)]
#[test]
fn a_thread_that_configured_the_pool_before_the_runtime_ends_cleanly() {
    // As an app's main does it: configure, run, keep an idle connection, shut down.
    std::thread::spawn(|| {
        configure(crate::test::database_url().leak(), 1);
        rt::run(async {
            let mut conn = get().await.unwrap();
            conn.batch("SELECT 1").await.unwrap();
            drop(conn);
            assert_eq!(pool(|p| p.free.len()), 1);
            // SAFETY: rt::run blocks SIGTERM on this thread and reads it from a signalfd.
            unsafe extern "C" { fn raise(signal: i32) -> i32; }
            unsafe { raise(15); }
        }).unwrap();
    }).join().unwrap();
}

#[cfg(test)]
pub(crate) mod tests;
