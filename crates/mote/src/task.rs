//! Tasks that wait for one another: a shared value to wait on, and what is built from it: cancellation, a semaphore
//! and tasks with a result. Everything here may be shared by loops and by threads of `rt::blocking`.
use crate::rt;
use std::{
    collections::VecDeque,
    future::{Future, poll_fn},
    pin::pin,
    sync::{Arc, Mutex, MutexGuard, atomic::{AtomicBool, Ordering::{Acquire, Release}}},
    task::{Context, Poll, Waker},
};

/// A value that tasks can wait on. A queue is `State<VecDeque<T>>`, a one-time answer `State<Option<T>>`.
#[derive(Default)]
pub struct State<T>(Mutex<Inner<T>>);
#[derive(Default)]
struct Inner<T> { value: T, next: u64, waiting: Vec<(u64, Waker)> }
impl<T> State<T> {
    pub const fn new(value: T) -> Self { Self(Mutex::new(Inner { value, next: 0, waiting: Vec::new() })) }
    fn lock(&self) -> MutexGuard<'_, Inner<T>> { self.0.lock().unwrap_or_else(|e| e.into_inner()) }
    /// Looks at the value and wakes nobody.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R { f(&self.lock().value) }
    /// Changes the value, after which everyone waiting looks again. `f` must not use this `State`.
    pub fn change<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let mut s = self.lock();
        let r = f(&mut s.value);
        let waiting = std::mem::take(&mut s.waiting);
        drop(s);
        for (_, w) in waiting { w.wake() }
        r
    }
    /// Waits until `f` returns something. `f` may take from the value when it does, and must leave it alone when it returns
    /// None. The others then look again. Nobody has a claim to be first: for turns use a [`Semaphore`].
    pub async fn wait<R>(&self, mut f: impl FnMut(&mut T) -> Option<R>) -> R {
        let mut entry = Entry(self, None);
        poll_fn(|cx| entry.poll(cx, &mut f)).await
    }
}
struct Entry<'a, T>(&'a State<T>, Option<u64>);
impl<T> Entry<'_, T> {
    fn poll<R>(&mut self, cx: &Context<'_>, f: &mut impl FnMut(&mut T) -> Option<R>) -> Poll<R> {
        let mut s = self.0.lock();
        if let Some(r) = f(&mut s.value) {
            let mut waiting = std::mem::take(&mut s.waiting);
            drop(s);
            let own = self.1.take();
            waiting.retain(|w| Some(w.0) != own);
            for (_, w) in waiting { w.wake() }
            return Poll::Ready(r);
        }
        let id = *self.1.get_or_insert_with(|| { s.next += 1; s.next });
        match s.waiting.iter_mut().find(|w| w.0 == id) {
            Some(w) if w.1.will_wake(cx.waker()) => {}
            Some(w) => w.1 = cx.waker().clone(),
            None => s.waiting.push((id, cx.waker().clone())),
        }
        Poll::Pending
    }
}
impl<T> Drop for Entry<'_, T> {
    fn drop(&mut self) { if let Some(id) = self.1 { self.0.lock().waiting.retain(|w| w.0 != id) } }
}

/// A request to stop, which cannot be taken back. Clones share it.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Stop>);
#[derive(Default)]
struct Stop { on: AtomicBool, state: State<()>, parent: Option<Cancel> }
impl Cancel {
    pub fn new() -> Self { Self::default() }
    /// Stops with this one, and can stop alone.
    pub fn child(&self) -> Self { Self(Arc::new(Stop { parent: Some(self.clone()), ..Stop::default() })) }
    pub fn cancel(&self) { self.0.state.change(|()| self.0.on.store(true, Release)) }
    /// Cheap enough to ask in the loop of a blocking thread.
    pub fn is_cancelled(&self) -> bool { self.0.on.load(Acquire) || self.0.parent.as_ref().is_some_and(Self::is_cancelled) }
    pub async fn cancelled(&self) {
        let mut waits = Vec::new();
        let mut at = Some(self);
        while let Some(c) = at { waits.push((c, Entry(&c.0.state, None))); at = c.0.parent.as_ref() }
        poll_fn(|cx| {
            for (c, entry) in &mut waits {
                if entry.poll(cx, &mut |()| c.0.on.load(Acquire).then_some(())).is_ready() { return Poll::Ready(()) }
            }
            Poll::Pending
        }).await
    }
    /// Runs `f` until this is cancelled, which drops it and returns None.
    pub async fn run<T>(&self, f: impl Future<Output = T>) -> Option<T> {
        match first(self.cancelled(), f).await { Either::A(()) => None, Either::B(r) => Some(r) }
    }
}

/// At most so many at a time, in the order they asked.
pub struct Semaphore(State<Turns>);
struct Turns { free: usize, next: u64, queue: VecDeque<u64> }
impl Semaphore {
    pub const fn new(free: usize) -> Self { Self(State::new(Turns { free, next: 0, queue: VecDeque::new() })) }
    /// The permit returns when it is dropped. Holds the `Arc`, so it may move to another task or thread.
    pub async fn acquire(self: &Arc<Self>) -> Permit {
        let id = self.0.change_quietly(|t| { t.next += 1; t.queue.push_back(t.next); t.next });
        let turn = Turn(self, id);
        self.0.wait(|t| (t.free > 0 && t.queue.front() == Some(&id)).then(|| { t.free -= 1; t.queue.pop_front(); })).await;
        std::mem::forget(turn);
        Permit(self.clone())
    }
    /// None when all are taken or others wait.
    pub fn try_acquire(self: &Arc<Self>) -> Option<Permit> {
        self.0.change_quietly(|t| (t.free > 0 && t.queue.is_empty()).then(|| t.free -= 1)).map(|()| Permit(self.clone()))
    }
    pub fn free(&self) -> usize { self.0.read(|t| t.free) }
}
impl<T> State<T> { fn change_quietly<R>(&self, f: impl FnOnce(&mut T) -> R) -> R { f(&mut self.lock().value) } }
/// Gives up a place in the queue when the wait is dropped.
struct Turn<'a>(&'a Semaphore, u64);
impl Drop for Turn<'_> { fn drop(&mut self) { self.0.0.change(|t| t.queue.retain(|id| *id != self.1)) } }
pub struct Permit(Arc<Semaphore>);
impl Drop for Permit { fn drop(&mut self) { self.0.0.change(|t| t.free += 1) } }

/// Why a task has no result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost { Aborted, Panicked }
impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(match self { Self::Aborted => "task aborted", Self::Panicked => "task panicked" }) }
}
impl std::error::Error for Lost {}
/// A task with a result. Dropping this leaves the task running.
pub struct Join<T>(Arc<State<Option<Result<T, Lost>>>>, Cancel);
/// Runs `f` as a task of its own on this loop. Like `rt::spawn` it gives no promise about shutdown.
pub fn spawn<T: 'static>(f: impl Future<Output = T> + 'static) -> Join<T> {
    let (slot, stop) = (Arc::new(State::new(None)), Cancel::new());
    let (done, asked) = (Done(slot.clone()), stop.clone());
    rt::spawn(async move {
        let r = asked.run(f).await.ok_or(Lost::Aborted);
        done.0.change(|slot| *slot = Some(r));
    });
    Join(slot, stop)
}
struct Done<T>(Arc<State<Option<Result<T, Lost>>>>);
impl<T> Drop for Done<T> {
    // A panic unwinds through here without a result.
    fn drop(&mut self) { self.0.change(|slot| { slot.get_or_insert(Err(Lost::Panicked)); }) }
}
impl<T> Join<T> {
    /// Drops the task's future at its next turn. It has ended when `join` returns.
    pub fn abort(&self) { self.1.cancel() }
    pub fn is_finished(&self) -> bool { self.0.read(Option::is_some) }
    pub async fn join(self) -> Result<T, Lost> { self.0.wait(Option::take).await }
}

pub enum Either<A, B> { A(A), B(B) }
/// The first of two to finish, `a` if both have. The other is dropped.
pub async fn first<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> Either<A, B> {
    let (mut a, mut b) = (pin!(a), pin!(b));
    poll_fn(|cx| {
        if let Poll::Ready(r) = a.as_mut().poll(cx) { return Poll::Ready(Either::A(r)) }
        b.as_mut().poll(cx).map(Either::B)
    }).await
}
/// Runs two futures together in this task and returns both results.
pub async fn both<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B) {
    let (mut a, mut b, mut x, mut y) = (pin!(a), pin!(b), None, None);
    poll_fn(|cx| {
        if x.is_none() && let Poll::Ready(r) = a.as_mut().poll(cx) { x = Some(r) }
        if y.is_none() && let Poll::Ready(r) = b.as_mut().poll(cx) { y = Some(r) }
        if x.is_some() && y.is_some() { Poll::Ready(x.take().zip(y.take()).unwrap()) } else { Poll::Pending }
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::{block_on, settle};
    use std::{cell::RefCell, rc::Rc, time::Duration};

    #[test]
    fn a_queue_passes_everything_between_a_thread_and_a_task_with_bounded_room() {
        block_on(async || {
            let q = Arc::new(State::new(VecDeque::new()));
            let (from, done) = (q.clone(), Arc::new(State::new(false)));
            let end = done.clone();
            rt::spawn(async move {
                for n in 0..100 { q.wait(|q| (q.len() < 2).then(|| q.push_back(n))).await }
                end.change(|d| *d = true);
            });
            for n in 0..100 { assert_eq!(from.wait(VecDeque::pop_front).await, n) }
            done.wait(|d| d.then_some(())).await;
            let other = from.clone();
            let sent = rt::blocking(move || other.change(|q| q.push_back(7)));
            let (got, sent) = both(from.wait(VecDeque::pop_front), sent).await;
            assert_eq!(got, 7);
            sent.unwrap();
            assert!(from.lock().waiting.is_empty());
        });
    }

    #[test]
    fn a_dropped_wait_leaves_no_entry() {
        block_on(async || {
            let s = State::new(());
            assert!(rt::timeout(Duration::from_millis(1), s.wait(|()| None::<()>)).await.is_err());
            assert!(s.lock().waiting.is_empty());
        });
    }

    #[test]
    fn cancelling_a_parent_stops_children_and_not_the_other_way_round() {
        block_on(async || {
            let parent = Cancel::new();
            let (a, b) = (parent.child(), parent.child().child());
            a.cancel();
            assert!(a.is_cancelled() && !parent.is_cancelled() && !b.is_cancelled());
            a.cancelled().await;
            assert_eq!(b.run(async { 1 }).await, Some(1));
            let (stop, waiting) = (parent.clone(), b.clone());
            let j = spawn(async move { waiting.cancelled().await });
            stop.cancel();
            j.join().await.unwrap();
            assert_eq!(b.run(std::future::pending::<()>()).await, None);
        });
    }

    #[test]
    fn permits_go_round_in_order_and_survive_dropped_waits() {
        block_on(async || {
            let s = Arc::new(Semaphore::new(1));
            let held = s.acquire().await;
            assert!(s.try_acquire().is_none());
            let order = Rc::new(RefCell::new(Vec::new()));
            let tasks: Vec<_> = (0..4).map(|n| {
                let (s, order) = (s.clone(), order.clone());
                spawn(async move { let p = s.acquire().await; order.borrow_mut().push(n); rt::sleep(Duration::from_millis(1)).await; drop(p) })
            }).collect();
            settle().await;
            // The first in the queue leaves it: the second must get the turn.
            tasks[0].abort();
            settle().await;
            drop(held);
            for (n, t) in tasks.into_iter().enumerate() { assert_eq!(t.join().await, if n == 0 { Err(Lost::Aborted) } else { Ok(()) }) }
            assert_eq!(*order.borrow(), [1, 2, 3]);
            assert_eq!(s.free(), 1);
            assert!(s.try_acquire().is_some());
        });
    }

    #[test]
    fn a_task_returns_its_result_or_why_there_is_none() {
        block_on(async || {
            assert_eq!(spawn(async { 5 }).join().await, Ok(5));
            assert_eq!(spawn(async { if true { panic!("expected by the test") } }).join().await, Err(Lost::Panicked));
            let (guard, weak) = { let a = Arc::new(()); let w = Arc::downgrade(&a); (a, w) };
            let j = spawn(async move { let _guard = guard; std::future::pending::<()>().await });
            settle().await;
            assert!(!j.is_finished());
            j.abort();
            assert_eq!(j.join().await, Err(Lost::Aborted));
            assert!(weak.upgrade().is_none(), "the future is gone once join returns");
        });
    }

    #[test]
    fn first_prefers_the_left() {
        block_on(async || {
            assert!(matches!(first(async {}, async {}).await, Either::A(())));
            assert!(matches!(first(std::future::pending::<()>(), async { 2 }).await, Either::B(2)));
        });
    }
}
