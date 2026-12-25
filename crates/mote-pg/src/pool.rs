use crate::{Error, Pg, State, refused};
use mote::rt;
use std::{cell::RefCell, collections::VecDeque, future::poll_fn, io, mem::ManuallyDrop, task::Poll, time::{Duration, Instant}};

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
// Never destroyed. An app calls `configure` before `rt::run`, so a destructor here would run after the
// runtime's, and dropping an idle connection then aborts the process on its way out. The kernel closes
// the sockets instead.
thread_local!(static POOL: ManuallyDrop<RefCell<Pool>> = const { ManuallyDrop::new(RefCell::new(Pool {
    url: "", max: 2, min: 0, idle: Idle(Some(Duration::from_secs(IDLE_SECS))), open: 0, free: Vec::new(),
    wait: VecDeque::new(), serial: 0, reaping: false, expiring: false,
})) });
fn pool<R>(f: impl FnOnce(&mut Pool) -> R) -> R { POOL.with(|p| f(&mut p.borrow_mut())) }
/// A connection from the pool, used as a [`Pg`] and given back on drop.
pub struct Conn(Option<Pg>);
impl std::ops::Deref for Conn { type Target = Pg; fn deref(&self) -> &Pg { self.0.as_ref().unwrap() } }
impl std::ops::DerefMut for Conn { fn deref_mut(&mut self) -> &mut Pg { self.0.as_mut().unwrap() } }

/// Sets the per-thread pool URL and connection limit before its first use.
pub fn configure(url: &'static str, max: usize) { pool(|p| { p.url = url; p.max = max.max(1); }); }

/// Sets how long quiet connections stay open. Call it beside [`configure`].
pub fn set_idle(idle: Idle) { pool(|p| p.idle = idle); }

/// Keeps up to this many of the pool's connections open however long they are quiet, for an app whose
/// first request after a pause must be fast. They are opened as requests need them.
pub fn keep_open(min: usize) { pool(|p| p.min = min); }

#[cfg(feature = "listen")]
pub(crate) fn settings() -> (&'static str, Idle) { pool(|p| (p.url, p.idle)) }

struct Waiter(Option<(u64, Instant)>);
impl Drop for Waiter {
    fn drop(&mut self) {
        if let Some((serial, _)) = self.0 {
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
pub async fn get() -> Result<Conn, Error> {
    let deadline = Instant::now() + WAIT;
    let mut waiter = Waiter(None);
    let mut slot = poll_fn(|_| {
        if waiter.0.is_some() && Instant::now() >= deadline {
            return Poll::Ready(Err(io::Error::from(io::ErrorKind::TimedOut)));
        }
        let conn = pool(|p| {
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
        });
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
    let url = pool(|p| p.url);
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
        if let Some(pg) = pool(|p| take(p).inspect(|_| p.open -= 1)) { slot.0 = Some(pg); return Ok(()); }
    }
}
// Pool deadlines are ordered by arrival. One timer covers the whole queue, so requests
// that acquire a connection quickly cannot leave a timer per request in the runtime.
async fn expire_waiters() {
    loop {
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
        let Some(wait) = wait else { return; };
        rt::sleep(wait).await;
    }
}

#[cfg(any(test, feature = "test"))]
pub(crate) fn clear_idle() {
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
