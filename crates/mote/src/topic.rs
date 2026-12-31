//! Process-wide latest-value broadcasts.
use crate::{http::Out, rt};
use std::{future::poll_fn, marker::PhantomData, sync::{Arc, Mutex}, task::Poll};

/// The latest update shared within the process. A slow receiver skips older updates.
pub struct Topic(Mutex<State>);
struct State { seq: u64, msg: Option<Arc<[u8]>>, waiters: Waiting }
struct Waiters { owner: usize, remote: Arc<Mutex<rt::Remote>>, tasks: Vec<u32>, active: usize }

impl Default for Topic { fn default() -> Self { Self::new() } }
impl Topic {
    pub const fn new() -> Self { Self(Mutex::new(State { seq: 0, msg: None, waiters: Waiting::new() })) }

    pub fn publish(&self, m: &[u8]) {
        let mut s = self.0.lock().unwrap();
        if s.msg.as_deref() != Some(m) { s.msg = Some(m.into()) }
        s.seq = s.seq.wrapping_add(1);
        s.waiters.wake();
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

    fn receive<'a>(&'a self, seen: &mut u64, sub: &mut Option<Subscription<'a, State>>) -> Poll<Arc<[u8]>> {
        poll_topic(&self.0, sub, |s| {
            if s.seq == *seen { return None }
            *seen = s.seq;
            s.msg.clone()
        })
    }
}

/// One bounded message history per process. Unlike a Topic, each reader sees every retained message.
/// Capacity is measured in entries and in caller-supplied cost (usually bytes). Use bounded messages.
pub struct Broadcast<T>(Mutex<Ring<T>>);
struct Ring<T> {
    seq: u64, slots: std::collections::VecDeque<(usize, Arc<T>)>, capacity: usize,
    cost: usize, budget: usize, waiters: Waiting,
}

/// The cursor had fallen out of the ring. It now points just before the oldest retained message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lagged { pub missed: u64 }

impl<T> Broadcast<T> {
    pub const fn new(capacity: std::num::NonZeroUsize, budget: usize) -> Self {
        Self(Mutex::new(Ring { seq: 0, slots: std::collections::VecDeque::new(), capacity: capacity.get(), cost: 0, budget, waiters: Waiting::new() }))
    }
    /// A cursor for future messages only. Keep a separate cursor for each reader.
    pub fn seq(&self) -> u64 { self.0.lock().unwrap().seq }

    /// Adds one message of the given cost. A message larger than the total budget is returned
    /// without changing the ring. Zero-cost messages still count toward entry capacity.
    pub fn publish(&self, value: T, cost: usize) -> Result<(), T> {
        let mut s = self.0.lock().unwrap();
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
        s.waiters.wake();
        // Do not call a value's destructor under the lock.
        drop(s);
        drop(gone);
        Ok(())
    }

    /// Reads the next retained message immediately, or reports lag. None means nothing is ready.
    pub fn try_next(&self, seen: &mut u64) -> Result<Option<Arc<T>>, Lagged> { self.0.lock().unwrap().read(seen).transpose() }

    /// Waits for the next message. None means the stream closed or the app is draining.
    pub async fn next(&self, seen: &mut u64, out: &Out) -> Option<Result<Arc<T>, Lagged>> {
        let mut sub = None;
        poll_fn(|_| {
            if rt::draining() || out.closed() { return Poll::Ready(None) }
            if let Poll::Ready(msg) = self.receive(seen, &mut sub) { return Poll::Ready(Some(msg)) }
            out.watch();
            Poll::Pending
        }).await
    }

    fn receive<'a>(&'a self, seen: &mut u64, sub: &mut Option<Subscription<'a, Ring<T>>>) -> Poll<Result<Arc<T>, Lagged>> {
        poll_topic(&self.0, sub, |s| s.read(seen))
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

struct Waiting(Vec<Waiters>);
impl Waiting {
    const fn new() -> Self { Self(Vec::new()) }
    fn wake(&self) {
        if self.0.is_empty() { return }
        let owner = rt::loop_owner();
        // Lock order is channel then Remote. Draining Remote only queues local tasks.
        for w in &self.0 {
            let ids = w.tasks.iter().enumerate().filter_map(|(id, count)| (*count != 0).then_some(id as u32));
            if w.owner == owner { ids.for_each(rt::wake) }
            else { rt::wake_many(&w.remote, ids) }
        }
    }
    fn add(&mut self, id: usize) {
        let owner = rt::loop_owner();
        let at = self.0.iter().position(|w| w.owner == owner).unwrap_or_else(|| {
            self.0.push(Waiters { owner, remote: rt::loop_remote(), tasks: Vec::new(), active: 0 });
            self.0.len() - 1
        });
        let w = &mut self.0[at];
        if id >= w.tasks.len() { w.tasks.resize(id + 1, 0) }
        w.active += usize::from(w.tasks[id] == 0);
        w.tasks[id] += 1;
    }
    fn remove(&mut self, id: usize) {
        let at = self.0.iter().position(|w| w.owner == rt::loop_owner()).unwrap();
        let w = &mut self.0[at];
        w.tasks[id] -= 1;
        if w.tasks[id] == 0 { w.active -= 1 }
        if w.active == 0 { self.0.swap_remove(at); }
        if self.0.is_empty() { self.0 = Vec::new(); }
    }
}
trait HasWaiters { fn waiting(&mut self) -> &mut Waiting; }
impl HasWaiters for State { fn waiting(&mut self) -> &mut Waiting { &mut self.waiters } }
impl<T> HasWaiters for Ring<T> { fn waiting(&mut self) -> &mut Waiting { &mut self.waiters } }

fn poll_topic<'a, S: HasWaiters, T>(shared: &'a Mutex<S>, sub: &mut Option<Subscription<'a, S>>, read: impl FnOnce(&S) -> Option<T>) -> Poll<T> {
    let id = rt::current() as usize;
    if sub.as_ref().is_some_and(|sub| sub.id != id) { *sub = None }
    let mut s = shared.lock().unwrap();
    if let Some(value) = read(&s) { return Poll::Ready(value) }
    if sub.is_some() { return Poll::Pending }
    // A publisher cannot get between the read and the registration.
    #[cfg(test)]
    tests::checked();
    s.waiting().add(id);
    *sub = Some(Subscription { shared, id, local: PhantomData });
    Poll::Pending
}

struct Subscription<'a, S: HasWaiters> { shared: &'a Mutex<S>, id: usize, local: PhantomData<*const ()> }
impl<S: HasWaiters> Drop for Subscription<'_, S> {
    fn drop(&mut self) { self.shared.lock().unwrap().waiting().remove(self.id); }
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
        ring.0.lock().unwrap().seq = u64::MAX - 1;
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
            let ring = Rc::new(Broadcast::new(4.try_into().unwrap(), 4));
            let mut cursor = ring.seq();
            let mut cancelled = None;
            assert!(ring.receive(&mut cursor, &mut cancelled).is_pending());
            drop(cancelled);
            assert!(ring.0.lock().unwrap().waiters.0.is_empty());
            let publisher = ring.clone();
            rt::spawn(async move { for frame in 0..4 { publisher.publish(frame, 1).unwrap(); } });
            for want in 0..4 {
                let mut sub = None;
                assert_eq!(*poll_fn(|_| ring.receive(&mut cursor, &mut sub)).await.unwrap(), want);
            }
            assert!(ring.0.lock().unwrap().waiters.0.is_empty());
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
        assert!(TOPIC.0.lock().unwrap().waiters.0.is_empty());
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
            report.send(TOPIC.0.lock().unwrap().waiters.0[0].remote.clone()).unwrap();
        });
        let remote = remote.recv().unwrap();
        block_on(|| async { TOPIC.publish(b"after shutdown") });
        assert!(TOPIC.0.lock().unwrap().waiters.0.is_empty());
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
                (state.waiters.0[0].active, state.waiters.0[0].remote.clone())
            };
            TOPIC.publish(b"older"); TOPIC.publish(b"latest");
            let rings = remote.lock().unwrap().rings;
            turn.wait();
            assert_eq!(len, waiters);
            assert_eq!(rings, 1);
        });
        reader.join().unwrap();
        assert!(TOPIC.0.lock().unwrap().waiters.0.is_empty());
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
            assert_eq!(topic.0.lock().unwrap().waiters.0[0].tasks.get(rt::current() as usize), Some(&1));
            drop(second);
            assert!(topic.0.lock().unwrap().waiters.0.is_empty());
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
        assert!(topic.0.lock().unwrap().waiters.0.is_empty());
    }

    #[test]
    fn two_loops_share_updates() { static TOPIC: Topic = Topic::new(); exchange(2, &TOPIC); }

    #[test]
    fn four_loops_share_updates() { static TOPIC: Topic = Topic::new(); exchange(4, &TOPIC); }
}
