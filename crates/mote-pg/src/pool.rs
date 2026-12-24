use crate::{Error, Pg, State};
use mote::rt;
use std::{cell::RefCell, collections::VecDeque, future::poll_fn, io, task::Poll, time::{Duration, Instant}};

struct Pool {
    url: &'static str, max: usize, open: usize, free: Vec<(Pg, Instant)>,
    wait: VecDeque<(u64, u32)>, serial: u64, reaping: bool,
}
thread_local!(static POOL: RefCell<Pool> = const { RefCell::new(Pool {
    url: "", max: 2, open: 0, free: Vec::new(), wait: VecDeque::new(), serial: 0, reaping: false,
}) });
pub struct Conn(Option<Pg>);
impl std::ops::Deref for Conn { type Target = Pg; fn deref(&self) -> &Pg { self.0.as_ref().unwrap() } }
impl std::ops::DerefMut for Conn { fn deref_mut(&mut self) -> &mut Pg { self.0.as_mut().unwrap() } }

/// Sets the per-thread pool URL and connection limit before its first use.
pub fn configure(url: &'static str, max: usize) { POOL.with_borrow_mut(|p| { p.url = url; p.max = max.max(1); }); }

struct Waiter(Option<u64>);
impl Drop for Waiter {
    fn drop(&mut self) {
        if let Some(serial) = self.0 {
            let next = POOL.with_borrow_mut(|p| {
                let i = p.wait.iter().position(|w| w.0 == serial)?;
                p.wait.remove(i);
                if i == 0 { p.wait.front().map(|w| w.1) } else { None }
            });
            if let Some(next) = next { rt::wake(next); }
        }
    }
}

/// Gets a connection. An abandoned operation or open transaction makes the slot reconnect.
pub async fn get() -> Result<Conn, Error> {
    let mut waiter = Waiter(None);
    let mut deadline = std::pin::pin!(rt::sleep(Duration::from_secs(10)));
    let mut slot = poll_fn(|cx| {
        let conn = POOL.with_borrow_mut(|p| {
            let turn = match waiter.0 { Some(n) => p.wait.front().is_some_and(|w| w.0 == n), None => p.wait.is_empty() };
            if turn {
                while let Some((c, _)) = p.free.pop() {
                    if c.healthy() { return Some(Conn(Some(c))); }
                    p.open -= 1;
                }
                if p.open < p.max { p.open += 1; return Some(Conn(None)); }
            }
            if waiter.0.is_none() {
                p.serial = p.serial.wrapping_add(1);
                p.wait.push_back((p.serial, rt::current()));
                waiter.0 = Some(p.serial);
            }
            None
        });
        if let Some(conn) = conn { return Poll::Ready(Ok(conn)); }
        if deadline.as_mut().poll(cx).is_ready() { return Poll::Ready(Err(io::Error::from(io::ErrorKind::TimedOut))); }
        Poll::Pending
    }).await?;
    drop(waiter);
    if slot.0.is_none() { slot.0 = Some(Pg::connect(POOL.with_borrow(|p| p.url)).await?); }
    Ok(slot)
}
impl Drop for Conn {
    fn drop(&mut self) {
        let connection = self.0.take();
        let (next, reap) = POOL.with_borrow_mut(|p| {
            if let Some(c) = connection.filter(|c| c.state == State::Idle) {
                p.free.push((c, Instant::now()));
            } else { p.open -= 1; }
            let reap = !p.free.is_empty() && !p.reaping;
            p.reaping |= reap;
            (p.wait.front().map(|w| w.1), reap)
        });
        if let Some(next) = next { rt::wake(next); }
        if reap {
            rt::spawn(async {
                loop {
                    rt::sleep(Duration::from_secs(5)).await;
                    let (again, next) = POOL.with_borrow_mut(|p| {
                        let before = p.free.len();
                        p.free.retain(|(_, since)| since.elapsed() < Duration::from_secs(5));
                        p.open -= before - p.free.len();
                        p.reaping = !p.free.is_empty();
                        (p.reaping, p.wait.front().map(|w| w.1))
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
    POOL.with_borrow_mut(|p| {
        p.open -= p.free.len();
        p.free.clear();
    });
}
