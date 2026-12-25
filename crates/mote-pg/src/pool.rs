use crate::{Error, Pg, State};
use mote::rt;
use std::{cell::RefCell, collections::VecDeque, future::poll_fn, io, mem::ManuallyDrop, task::Poll, time::{Duration, Instant}};

struct Waiting { serial: u64, task: u32, deadline: Instant }

struct Pool {
    url: &'static str, max: usize, open: usize, free: Vec<(Pg, Instant)>,
    wait: VecDeque<Waiting>, serial: u64, reaping: bool, expiring: bool,
}
// Never destroyed. An app calls `configure` before `rt::run`, so a destructor here would run after the
// runtime's, and dropping an idle connection then aborts the process on its way out. The kernel closes
// the sockets instead.
thread_local!(static POOL: ManuallyDrop<RefCell<Pool>> = const { ManuallyDrop::new(RefCell::new(Pool {
    url: "", max: 2, open: 0, free: Vec::new(), wait: VecDeque::new(), serial: 0, reaping: false, expiring: false,
})) });
fn pool<R>(f: impl FnOnce(&mut Pool) -> R) -> R { POOL.with(|p| f(&mut p.borrow_mut())) }
pub struct Conn(Option<Pg>);
impl std::ops::Deref for Conn { type Target = Pg; fn deref(&self) -> &Pg { self.0.as_ref().unwrap() } }
impl std::ops::DerefMut for Conn { fn deref_mut(&mut self) -> &mut Pg { self.0.as_mut().unwrap() } }

/// Sets the per-thread pool URL and connection limit before its first use.
pub fn configure(url: &'static str, max: usize) { pool(|p| { p.url = url; p.max = max.max(1); }); }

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

/// Gets a connection. An abandoned operation or open transaction makes the slot reconnect.
pub async fn get() -> Result<Conn, Error> {
    let mut waiter = Waiter(None);
    let mut slot = poll_fn(|_| {
        if waiter.0.is_some_and(|(_, at)| Instant::now() >= at) {
            return Poll::Ready(Err(io::Error::from(io::ErrorKind::TimedOut)));
        }
        let conn = pool(|p| {
            let turn = match waiter.0 {
                Some((serial, _)) => p.wait.front().is_some_and(|w| w.serial == serial),
                None => p.wait.is_empty(),
            };
            if turn {
                while let Some((c, _)) = p.free.pop() {
                    if c.healthy() { return Some(Conn(Some(c))); }
                    p.open -= 1;
                }
                if p.open < p.max { p.open += 1; return Some(Conn(None)); }
            }
            if waiter.0.is_none() {
                p.serial = p.serial.wrapping_add(1);
                let deadline = Instant::now() + Duration::from_secs(10);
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
    if slot.0.is_none() { slot.0 = Some(Pg::connect(pool(|p| p.url)).await?); }
    Ok(slot)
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
            let reap = !p.free.is_empty() && !p.reaping;
            p.reaping |= reap;
            (p.wait.front().map(|w| w.task), reap)
        });
        if let Some(next) = next { rt::wake(next); }
        if reap {
            rt::spawn(async {
                loop {
                    rt::sleep(Duration::from_secs(5)).await;
                    let (again, next) = pool(|p| {
                        let before = p.free.len();
                        p.free.retain(|(_, since)| since.elapsed() < Duration::from_secs(5));
                        p.open -= before - p.free.len();
                        p.reaping = !p.free.is_empty();
                        (p.reaping, p.wait.front().map(|w| w.task))
                    });
                    if let Some(next) = next { rt::wake(next); }
                    if !again { return; }
                }
            });
        }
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
