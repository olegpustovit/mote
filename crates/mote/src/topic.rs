//! Process-wide latest-value broadcasts.
use crate::{http::Out, rt};
use std::{future::poll_fn, marker::PhantomData, sync::{Arc, Mutex}, task::Poll};

/// The latest update shared within the process. A slow receiver skips older updates.
pub struct Topic(Mutex<State>);
struct State { seq: u64, msg: Option<Arc<[u8]>>, loops: Vec<Waiters> }
struct Waiters { owner: usize, remote: Arc<Mutex<rt::Remote>>, tasks: Vec<u32>, active: usize }

impl Default for Topic { fn default() -> Self { Self::new() } }
impl Topic {
    pub const fn new() -> Self { Self(Mutex::new(State { seq: 0, msg: None, loops: Vec::new() })) }

    pub fn publish(&self, m: &[u8]) {
        let mut s = self.0.lock().unwrap();
        if s.msg.as_deref() != Some(m) { s.msg = Some(m.into()) }
        s.seq = s.seq.wrapping_add(1);
        if s.loops.is_empty() { return }
        let owner = rt::loop_owner();
        // Lock order is Topic then Remote. Draining Remote only queues local tasks and never enters Topic.
        for w in &s.loops {
            let ids = w.tasks.iter().enumerate().filter_map(|(id, count)| (*count != 0).then_some(id as u32));
            if w.owner == owner { ids.for_each(rt::wake) }
            else { rt::wake_many(&w.remote, ids) }
        }
    }

    pub fn seq(&self) -> u64 { self.0.lock().unwrap().seq }

    /// The newest message after seen, or None when the client left or the app is stopping.
    pub async fn next(&self, seen: &mut u64, out: &Out) -> Option<Arc<[u8]>> {
        let mut sub = None;
        poll_fn(|_| {
            if rt::draining() || out.closed() { return Poll::Ready(None) }
            if let Poll::Ready(msg) = self.receive(seen, &mut sub) { return Poll::Ready(Some(msg)) }
            out.watch();
            Poll::Pending
        }).await
    }

    fn receive<'a>(&'a self, seen: &mut u64, sub: &mut Option<Subscription<'a>>) -> Poll<Arc<[u8]>> {
        let id = rt::current();
        if sub.as_ref().is_some_and(|sub| sub.id != id as usize) { *sub = None }
        let mut s = self.0.lock().unwrap();
        // A publisher cannot get between this check and the registration below.
        if s.seq != *seen && let Some(msg) = &s.msg { *seen = s.seq; return Poll::Ready(msg.clone()) }
        if sub.is_some() { return Poll::Pending }
        #[cfg(test)]
        tests::checked();
        let owner = rt::loop_owner();
        let at = s.loops.iter().position(|w| w.owner == owner).unwrap_or_else(|| {
            s.loops.push(Waiters { owner, remote: rt::loop_remote(), tasks: Vec::new(), active: 0 });
            s.loops.len() - 1
        });
        let id = id as usize;
        let w = &mut s.loops[at];
        if id >= w.tasks.len() { w.tasks.resize(id + 1, 0) }
        w.active += usize::from(w.tasks[id] == 0);
        w.tasks[id] += 1;
        *sub = Some(Subscription { topic: self, id, local: PhantomData });
        Poll::Pending
    }
}

struct Subscription<'a> { topic: &'a Topic, id: usize, local: PhantomData<*const ()> }
impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        let mut s = self.topic.0.lock().unwrap();
        let at = s.loops.iter().position(|w| w.owner == rt::loop_owner()).unwrap();
        let w = &mut s.loops[at];
        w.tasks[self.id] -= 1;
        if w.tasks[self.id] == 0 { w.active -= 1 }
        if w.active == 0 { s.loops.swap_remove(at); }
        if s.loops.is_empty() { s.loops = Vec::new(); }
    }
}

/// One bounded message history per process. Unlike a Topic, each reader sees every retained message.
/// Capacity is measured in entries and in caller-supplied cost (usually bytes). Use bounded messages.
pub struct Broadcast<T> { ring: Mutex<Ring<T>>, wake: Topic }
struct Ring<T> {
    seq: u64, slots: std::collections::VecDeque<(usize, Arc<T>)>, capacity: usize,
    cost: usize, budget: usize,
}

/// The cursor had fallen out of the ring. It now points just before the oldest retained message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lagged { pub missed: u64 }

impl<T> Broadcast<T> {
    pub const fn new(capacity: std::num::NonZeroUsize, budget: usize) -> Self {
        Self { ring: Mutex::new(Ring { seq: 0, slots: std::collections::VecDeque::new(), capacity: capacity.get(), cost: 0, budget }), wake: Topic::new() }
    }
    /// A cursor for future messages only. Keep a separate cursor for each reader.
    pub fn seq(&self) -> u64 { self.ring.lock().unwrap().seq }

    /// Adds one message of the given cost. A message larger than the total budget is returned
    /// without changing the ring. Zero-cost messages still count toward entry capacity.
    pub fn publish(&self, value: T, cost: usize) -> Result<(), T> {
        let mut s = self.ring.lock().unwrap();
        let Some(remaining) = s.budget.checked_sub(cost) else { return Err(value) };
        let mut gone = Vec::new();
        while s.slots.len() == s.capacity || s.cost > remaining {
            let (n, old) = s.slots.pop_front().unwrap();
            s.cost -= n;
            gone.push(old);
        }
        s.slots.push_back((cost, Arc::new(value)));
        s.cost += cost;
        s.seq = s.seq.wrapping_add(1);
        // Do not call a value's destructor under the lock.
        drop(s);
        self.wake.publish(b"");
        drop(gone);
        Ok(())
    }

    /// Reads the next retained message immediately, or reports lag. None means nothing is ready.
    pub fn try_next(&self, seen: &mut u64) -> Result<Option<Arc<T>>, Lagged> { self.ring.lock().unwrap().read(seen).transpose() }

    /// Waits for the next message. None means the stream closed or the app is draining.
    pub async fn next(&self, seen: &mut u64, out: &Out) -> Option<Result<Arc<T>, Lagged>> {
        let mut wake = self.wake.seq();
        loop {
            if rt::draining() || out.closed() { return None }
            match self.try_next(seen) {
                Ok(None) => { self.wake.next(&mut wake, out).await?; }
                Ok(Some(item)) => return Some(Ok(item)),
                Err(lag) => return Some(Err(lag)),
            }
        }
    }
}

impl<T> Ring<T> {
    fn read(&self, seen: &mut u64) -> Option<Result<Arc<T>, Lagged>> {
        let behind = self.seq.wrapping_sub(*seen);
        if behind == 0 { return None }
        let have = self.slots.len() as u64;
        if behind > have {
            *seen = self.seq.wrapping_sub(have);
            return Some(Err(Lagged { missed: behind - have }));
        }
        *seen = seen.wrapping_add(1);
        Some(Ok(self.slots[(have - behind) as usize].1.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::{block_on, settle};
    use std::{cell::{Cell, RefCell}, future::Future, pin::pin, rc::Rc, sync::{Barrier, TryLockError, mpsc}, thread};

    type Hook = RefCell<Option<Box<dyn FnOnce()>>>;
    thread_local!(static CHECKED: Hook = const { RefCell::new(None) });
    pub(super) fn checked() {
        if let Some(f) = CHECKED.with_borrow_mut(Option::take) { f() }
    }

    #[test]
    fn broadcast_cursors_are_independent_and_report_eviction_and_wraparound() {
        let ring = Broadcast::new(3.try_into().unwrap(), 10);
        ring.ring.lock().unwrap().seq = u64::MAX - 1;
        let mut slow = ring.seq();
        let mut fast = slow;
        assert_eq!(ring.publish("too big", 11), Err("too big"));
        for (msg, cost) in [("one", 3), ("two", 3), ("three", 3), ("four", 7)] {
            ring.publish(msg, cost).unwrap();
            assert_eq!(ring.try_next(&mut fast).unwrap().as_deref(), Some(&msg));
        }
        assert_eq!(ring.try_next(&mut slow), Err(Lagged { missed: 2 }));
        assert_eq!(ring.try_next(&mut slow).unwrap().as_deref(), Some(&"three"));
        assert_eq!(ring.try_next(&mut slow).unwrap().as_deref(), Some(&"four"));
        assert!(ring.try_next(&mut slow).unwrap().is_none());
        for d in ["a", "b", "c", "d"] { ring.publish(d, 0).unwrap(); }
        assert_eq!(ring.try_next(&mut slow), Err(Lagged { missed: 1 }));
        assert_eq!(ring.try_next(&mut slow).unwrap().as_deref(), Some(&"b"));
    }

    #[test]
    fn broadcast_wakes_for_a_burst_and_unregisters_cancelled_readers() {
        block_on(|| async {
            use std::os::unix::net::UnixStream;
            let (_peer, socket) = UnixStream::pair().unwrap();
            let io = rt::Io::new(socket.into()).unwrap();
            let c = crate::http::Ctx::new(io.fd(), true);
            let out = c.stream();
            rt::open_stream(io.fd(), c.stream.get());
            let ring = Rc::new(Broadcast::new(4.try_into().unwrap(), 4));
            let mut cursor = ring.seq();
            {
                let mut next = pin!(ring.next(&mut cursor, &out));
                poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
            }
            assert!(ring.wake.0.lock().unwrap().loops.is_empty());
            let publisher = ring.clone();
            rt::spawn(async move { for frame in 0..4 { publisher.publish(frame, 1).unwrap(); } });
            for want in 0..4 { assert_eq!(*ring.next(&mut cursor, &out).await.unwrap().unwrap(), want); }
            assert!(ring.wake.0.lock().unwrap().loops.is_empty());
        });
    }

    #[test]
    fn publisher_cannot_pass_between_check_and_registration() {
        static TOPIC: Topic = Topic::new();
        let turn = Arc::new(Barrier::new(2));
        let reader = {
            let turn = turn.clone();
            thread::spawn(move || block_on(move || async move {
                CHECKED.with_borrow_mut(|hook| *hook = Some(Box::new(move || { turn.wait(); turn.wait(); })));
                let (mut seen, mut sub) = (0, None);
                assert_eq!(&*poll_fn(|_| TOPIC.receive(&mut seen, &mut sub)).await, b"change");
            }))
        };
        turn.wait();
        let held = matches!(TOPIC.0.try_lock(), Err(TryLockError::WouldBlock));
        turn.wait();
        block_on(|| async { TOPIC.publish(b"change") });
        reader.join().unwrap();
        assert!(held);
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires socket disconnect readiness")]
    fn disconnected_client_unsubscribes_while_another_loop_publishes() {
        use std::os::unix::net::UnixStream;
        static TOPIC: Topic = Topic::new();
        let (client, socket) = UnixStream::pair().unwrap();
        let turn = Arc::new(Barrier::new(2));
        let reader = {
            let turn = turn.clone();
            thread::spawn(move || block_on(move || async move {
                let io = rt::Io::new(socket.into()).unwrap();
                let ctx = crate::http::Ctx::new(io.fd(), true);
                let out = ctx.stream();
                rt::open_stream(io.fd(), ctx.stream.get());
                let mut seen = 0;
                let gone = {
                    let mut read = pin!(TOPIC.next(&mut seen, &out));
                    poll_fn(|cx| { assert!(read.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
                    turn.wait();
                    read.await.is_none()
                };
                if !gone { while TOPIC.next(&mut seen, &out).await.is_some() {} }
            }))
        };
        block_on(move || async move {
            turn.wait();
            drop(client);
            for i in 0..100 { TOPIC.publish(&[i]); }
        });
        reader.join().unwrap();
        assert!(TOPIC.0.lock().unwrap().loops.is_empty());
    }

    #[test]
    fn ended_loop_has_no_waiters_to_wake() {
        static TOPIC: Topic = Topic::new();
        let (report, remote) = mpsc::channel();
        block_on(move || async move {
            rt::spawn(async {
                let (mut seen, mut sub) = (0, None);
                poll_fn(|_| TOPIC.receive(&mut seen, &mut sub)).await;
            });
            settle().await;
            report.send(TOPIC.0.lock().unwrap().loops[0].remote.clone()).unwrap();
        });
        let remote = remote.recv().unwrap();
        block_on(|| async { TOPIC.publish(b"after shutdown") });
        assert!(TOPIC.0.lock().unwrap().loops.is_empty());
        assert_eq!(remote.lock().unwrap().rings, 0);
    }

    #[test]
    fn one_eventfd_write_for_a_thousand_waiters() {
        static TOPIC: Topic = Topic::new();
        let turn = Arc::new(Barrier::new(2));
        let waiters = if cfg!(miri) { 16 } else { 1000 };
        let reader = {
            let turn = turn.clone();
            thread::spawn(move || block_on(move || async move {
                let done = Rc::new(Cell::new(0));
                for _ in 0..waiters {
                    let done = done.clone();
                    rt::spawn(async move {
                        let (mut seen, mut sub) = (0, None);
                        assert_eq!(&*poll_fn(|_| TOPIC.receive(&mut seen, &mut sub)).await, b"latest");
                        done.set(done.get() + 1);
                    });
                }
                settle().await;
                turn.wait(); turn.wait();
                while done.get() < waiters { settle().await; }
            }))
        };
        block_on(move || async move {
            turn.wait();
            let (len, remote) = {
                let state = TOPIC.0.lock().unwrap();
                (state.loops[0].active, state.loops[0].remote.clone())
            };
            TOPIC.publish(b"older"); TOPIC.publish(b"latest");
            let rings = remote.lock().unwrap().rings;
            turn.wait();
            assert_eq!(len, waiters);
            assert_eq!(rings, 1);
        });
        reader.join().unwrap();
        assert!(TOPIC.0.lock().unwrap().loops.is_empty());
    }

    #[test]
    fn keeps_other_subscriptions_on_the_same_task() {
        block_on(|| async {
            let topic = Topic::new();
            let (mut first, mut second) = (None, None);
            let mut seen = 0;
            assert!(topic.receive(&mut seen, &mut first).is_pending());
            assert!(topic.receive(&mut seen, &mut second).is_pending());
            drop(first);
            assert_eq!(topic.0.lock().unwrap().loops[0].tasks.get(rt::current() as usize), Some(&1));
            drop(second);
            assert!(topic.0.lock().unwrap().loops.is_empty());
        });
    }

    fn exchange(loops: usize, topic: &'static Topic) {
        let turn = Arc::new(Barrier::new(loops));
        let workers: Vec<_> = (0..loops).map(|id| {
            let turn = turn.clone();
            thread::spawn(move || block_on(move || async move {
                let mut seen = topic.seq();
                for n in 0..if cfg!(miri) { 4 } else { 100 } {
                    let mut sub = None;
                    let mut read = pin!(poll_fn(|_| topic.receive(&mut seen, &mut sub)));
                    poll_fn(|cx| {
                        assert!(read.as_mut().poll(cx).is_pending());
                        Poll::Ready(())
                    }).await;
                    if n % 2 == 0 {
                        // The reader has yielded on every loop by the time this task publishes.
                        let turn = turn.clone();
                        rt::spawn(async move {
                            turn.wait();
                            if n % loops == id { topic.publish(&[n as u8]) }
                        });
                    } else {
                        // Also race the publish with the next poll.
                        turn.wait();
                        if n % loops == id { topic.publish(&[n as u8]) }
                    }
                    assert_eq!(&*read.await, &[n as u8]);
                    drop(sub);
                    turn.wait();
                }
            }))
        }).collect();
        for worker in workers { worker.join().unwrap(); }
        assert!(topic.0.lock().unwrap().loops.is_empty());
    }

    #[test]
    fn two_loops_share_updates() { static TOPIC: Topic = Topic::new(); exchange(2, &TOPIC); }

    #[test]
    fn four_loops_share_updates() { static TOPIC: Topic = Topic::new(); exchange(4, &TOPIC); }
}
