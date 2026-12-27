use crate::{Error, OwnedTransaction, Pg, State, refused};
use mote::rt;
use std::{cell::{Cell, RefCell}, collections::VecDeque, future::poll_fn, io, mem::ManuallyDrop, sync::OnceLock, task::{Poll, Waker}, time::{Duration, Instant}};

struct Waiting { serial: u64, task: u32, deadline: Instant }

/// How long [`get`] waits for a connection: for one to come free, or for the server to take one.
const WAIT: Duration = Duration::from_secs(10);
/// Seconds a connection with nothing to do stays open unless the app says otherwise.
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

struct Pool {
    url: &'static str, max: usize, min: usize, idle: Idle, open: usize,
    /// Oldest first.
    free: Vec<(Pg, Instant)>,
    wait: VecDeque<Waiting>, serial: u64, reaping: bool, expiring: bool,
}
// Keep the ordinary pool alive for the process. The shared backend registers an end hook
// so its loops release sockets before the runtime driver is removed.
thread_local!(static POOL: ManuallyDrop<RefCell<Pool>> = const { ManuallyDrop::new(RefCell::new(Pool {
    url: "", max: 2, min: 0, idle: Idle(Some(Duration::from_secs(IDLE_SECS))), open: 0, free: Vec::new(),
    wait: VecDeque::new(), serial: 0, reaping: false, expiring: false,
})) });
fn pool<R>(f: impl FnOnce(&mut Pool) -> R) -> R { POOL.with(|p| f(&mut p.borrow_mut())) }

mod shared;
pub use shared::loops;
#[cfg(test)]
pub(crate) use shared::tests;

#[derive(Clone, Copy)]
struct Settings { url: &'static str, max: usize, min: usize, idle: Idle }
#[derive(Clone, Copy)]
enum Setting { Database(&'static str, usize), Idle(Idle), Min(usize) }
impl Settings {
    fn set(&mut self, setting: Setting) {
        match setting {
            Setting::Database(url, max) => { self.url = url; self.max = max; }
            Setting::Idle(idle) => self.idle = idle,
            Setting::Min(min) => self.min = min,
        }
    }
}
impl Pool {
    fn settings(&self) -> Settings { Settings { url: self.url, max: self.max, min: self.min, idle: self.idle } }
    fn configure(&mut self, s: Settings) { self.url = s.url; self.max = s.max; self.min = s.min; self.idle = s.idle; }
}

// Only loops() names this table. The usual one-loop build can discard the shared pool.
struct Backend {
    enter: fn() -> bool, shrink: fn(), end: fn(),
    poll: fn(&mut Waiter, Instant, &Waker) -> Option<Conn>, cancel: fn(u64), put: fn(Option<Pg>),
    settings: fn(Option<Setting>) -> Settings, retry: fn() -> Option<Pg>,
    reap: fn(&Waker) -> Poll<Option<Duration>>,
    #[cfg(any(test, feature = "test"))]
    clear: fn(),
}
static SHARED: OnceLock<&'static Backend> = OnceLock::new();
#[derive(Clone, Copy)]
enum Route { New, Local, Group(&'static Backend) }
thread_local!(static ROUTE: Cell<Route> = const { Cell::new(Route::New) });

fn backend() -> Option<&'static Backend> {
    match ROUTE.get() {
        Route::Local => None,
        route => resolve(route),
    }
}
#[cold]
fn resolve(route: Route) -> Option<&'static Backend> {
    match route {
        Route::Local => None,
        Route::Group(api) if rt::running() > 1 => Some(api),
        Route::Group(api) => {
            (api.shrink)();
            ROUTE.set(Route::Local);
            None
        }
        Route::New => match rt::running() {
            0 => None,
            1 => {
                // The opting-in thread is already on the local route. A different group's
                // opt-in can publish SHARED, but cannot prepare this group for growth.
                if rt::loop_limit() > 1 { missing_pg_loops(); }
                ROUTE.set(Route::Local);
                None
            }
            _ => {
                let api = SHARED.get().copied().filter(|api| (api.enter)()).unwrap_or_else(||
                    missing_pg_loops());
                ROUTE.set(Route::Group(api));
                Some(api)
            }
        },
    }
}
#[cold]
fn missing_pg_loops() -> ! { panic!("call mote_pg::loops before rt::run to share the PostgreSQL pool"); }
fn end() {
    if let Route::Group(api) = ROUTE.replace(Route::New) { (api.end)(); }
    pool(|p| {
        p.free = Vec::new();
        p.wait = VecDeque::new();
        p.open = 0;
        p.reaping = false;
        p.expiring = false;
    });
}

/// A connection from the pool, used as a [`Pg`] and given back on drop.
pub struct Conn(Option<Pg>);
impl Conn {
    /// Opens a transaction that owns this pooled connection. BEGIN waits for the first statement.
    pub fn into_transaction(mut self) -> Result<OwnedTransaction, Error> {
        self.start_transaction()?;
        Ok(OwnedTransaction { pg: self })
    }
}
impl std::ops::Deref for Conn { type Target = Pg; fn deref(&self) -> &Pg { self.0.as_ref().unwrap() } }
impl std::ops::DerefMut for Conn { fn deref_mut(&mut self) -> &mut Pg { self.0.as_mut().unwrap() } }

/// Sets the pool URL and connection limit for the runtime group. Call before first use.
pub fn configure(url: &'static str, max: usize) { set(Setting::Database(url, max.max(1))); }

/// Sets how long quiet connections stay open. Call it beside [configure].
pub fn set_idle(idle: Idle) { set(Setting::Idle(idle)); }

/// Keeps up to this many connections open however long they are quiet. They open on demand.
pub fn keep_open(min: usize) { set(Setting::Min(min)); }

fn set(setting: Setting) {
    if let Some(api) = backend() { (api.settings)(Some(setting)); }
    else { pool(|p| { let mut s = p.settings(); s.set(setting); p.configure(s); }); }
}
fn configuration() -> Settings {
    if let Some(api) = backend() { (api.settings)(None) } else { pool(|p| p.settings()) }
}
#[cfg(feature = "listen")]
pub(crate) fn settings() -> (&'static str, Idle) { let s = configuration(); (s.url, s.idle) }

struct Waiter(Option<(u64, Instant)>);
impl Drop for Waiter {
    fn drop(&mut self) {
        if let Some((serial, _)) = self.0 {
            if let Some(api) = backend() { (api.cancel)(serial); return; }
            let next = pool(|p| {
                let i = p.wait.iter().position(|w| w.serial == serial)?;
                p.wait.remove(i);
                if i == 0 { p.wait.front().map(|w| w.task) } else { None }
            });
            if let Some(next) = next { rt::wake(next); }
        }
    }
}

/// Gets a connection, opening one if the pool has room. It waits for one to come free, and tries
/// again while the server refuses (restarting, or too many clients), 10 s at most in all.
/// An abandoned operation or open transaction makes the slot reconnect.
pub fn get() -> impl std::future::Future<Output = Result<Conn, Error>> { get_for(WAIT) }

async fn get_for(wait: Duration) -> Result<Conn, Error> {
    let deadline = Instant::now() + wait;
    let mut waiter = Waiter(None);
    let mut slot = poll_fn(|cx| {
        if waiter.0.is_some() && Instant::now() >= deadline {
            return Poll::Ready(Err(io::Error::from(io::ErrorKind::TimedOut)));
        }
        let conn = if let Some(api) = backend() { (api.poll)(&mut waiter, deadline, cx.waker()) } else { pool(|p| {
            let turn = match waiter.0 {
                Some((serial, _)) => p.wait.front().is_some_and(|w| w.serial == serial),
                None => p.wait.is_empty(),
            };
            if turn {
                if let Some(c) = take(p) { return Some(Conn(Some(c))); }
                if p.open < p.max { p.open += 1; return Some(Conn(None)); }
            }
            if waiter.0.is_none() {
                p.serial = p.serial.wrapping_add(1);
                p.wait.push_back(Waiting { serial: p.serial, task: rt::current(), deadline });
                waiter.0 = Some((p.serial, deadline));
                if !p.expiring {
                    p.expiring = true;
                    rt::spawn(expire_waiters());
                }
            }
            None
        }) };
        match conn { Some(conn) => Poll::Ready(Ok(conn)), None => Poll::Pending }
    }).await?;
    drop(waiter);
    if slot.0.is_none() { open(&mut slot, deadline).await?; }
    Ok(slot)
}
/// The newest free connection that still works.
fn take(p: &mut Pool) -> Option<Pg> {
    while let Some((c, _)) = p.free.pop() {
        if c.healthy() { return Some(c); }
        p.open -= 1;
    }
    None
}
/// Fills a slot that has been counted as open. Dropping the slot, as a cancelled caller does, frees it.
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
        // One may have come back meanwhile: take it, and give up the slot held for a new one.
        let pg = if let Some(api) = backend() { (api.retry)() } else { pool(|p| take(p).inspect(|_| p.open -= 1)) };
        if let Some(pg) = pg { slot.0 = Some(pg); return Ok(()); }
    }
}
// Pool deadlines are ordered by arrival. One timer covers the whole queue, so requests
// that acquire a connection quickly cannot leave a timer per request in the runtime.
async fn expire_waiters() {
    loop {
        if backend().is_some() {
            pool(|p| p.expiring = false);
            return;
        }
        let until = pool(|p| {
            let now = Instant::now();
            let mut expired = false;
            while p.wait.front().is_some_and(|w| w.deadline <= now) {
                rt::wake(p.wait.pop_front().unwrap().task);
                expired = true;
            }
            if expired && (!p.free.is_empty() || p.open < p.max) && let Some(next) = p.wait.front() {
                rt::wake(next.task);
            }
            p.expiring = !p.wait.is_empty();
            p.wait.front().map(|w| w.deadline)
        });
        let Some(until) = until else { return; };
        rt::sleep(until.saturating_duration_since(Instant::now())).await;
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let connection = self.0.take();
        if let Some(api) = backend() { (api.put)(connection); return; }
        let (next, reap) = pool(|p| {
            if let Some(c) = connection.filter(|c| c.state == State::Idle) {
                p.free.push((c, Instant::now()));
            } else { p.open -= 1; }
            let reap = !p.reaping && p.idle.0.is_some() && p.open > p.min && !p.free.is_empty();
            p.reaping |= reap;
            (p.wait.front().map(|w| w.task), reap)
        });
        if let Some(next) = next { rt::wake(next); }
        if reap { rt::spawn(reap_idle()); }
    }
}
/// Closes connections that have been quiet for long enough, then ends until there is one again.
async fn reap_idle() {
    loop {
        let wait = poll_fn(|cx| {
            if let Some(api) = backend() { return (api.reap)(cx.waker()); }
            let (wait, next) = pool(|p| {
                let mut wait = None;
                if let Some(idle) = p.idle.0 {
                    while p.open > p.min && let Some((_, since)) = p.free.first() {
                        let left = idle.saturating_sub(since.elapsed());
                        if !left.is_zero() { wait = Some(left); break; }
                        p.free.remove(0);
                        p.open -= 1;
                    }
                }
                p.reaping = wait.is_some();
                if p.free.is_empty() { p.free = Vec::new(); }
                (wait, p.wait.front().map(|w| w.task))
            });
            if let Some(next) = next { rt::wake(next); }
            Poll::Ready(wait)
        }).await;
        let Some(wait) = wait else { return; };
        rt::sleep(wait).await;
    }
}

#[cfg(any(test, feature = "test"))]
pub(crate) fn clear_idle() {
    if let Some(api) = backend() { (api.clear)(); return; }
    pool(|p| {
        p.open -= p.free.len();
        p.free.clear();
    });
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
            assert!(p.expiring);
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
