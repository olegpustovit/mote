//! Tasks that wait for one another: a shared value to wait on, and what is built from it: cancellation, a semaphore
//! and tasks with a result. Everything here may be shared by loops and by threads of `rt::blocking`.
use crate::rt;
use std::{
    collections::VecDeque,
    future::{Future, poll_fn},
    pin::Pin,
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
    pub fn run<T>(&self, f: impl Future<Output = T>) -> impl Future<Output = Option<T>> {
        Then(First(self.cancelled(), f), |r| match r { Either::A(()) => None, Either::B(r) => Some(r) })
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
    rt::spawn(Then(First(async move { asked.cancelled().await }, f), move |r| {
        let r = match r { Either::A(()) => Err(Lost::Aborted), Either::B(r) => Ok(r) };
        done.0.change(|slot| *slot = Some(r));
    }));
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
pub fn first<A: Future, B: Future>(a: A, b: B) -> impl Future<Output = Either<A::Output, B::Output>> { First(a, b) }
/// Runs two futures together in this task and returns both results.
pub fn both<A: Future, B: Future>(a: A, b: B) -> impl Future<Output = (A::Output, B::Output)> { Both(Half::Runs(a), Half::Runs(b)) }

// Written out, because an async fn keeps a future that it is given twice: as its argument and where it pins it. Nested, that
// doubles at each level.
struct First<A, B>(A, B);
impl<A: Future, B: Future> Future for First<A, B> {
    type Output = Either<A::Output, B::Output>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: the two fields are pinned as the whole is. They are never moved, and First has no Drop.
        let (a, b) = unsafe { let s = self.get_unchecked_mut(); (Pin::new_unchecked(&mut s.0), Pin::new_unchecked(&mut s.1)) };
        if let Poll::Ready(r) = a.poll(cx) { return Poll::Ready(Either::A(r)) }
        b.poll(cx).map(Either::B)
    }
}
enum Half<F: Future> { Runs(F), Is(F::Output), Gone }
impl<F: Future> Half<F> {
    /// True once there is a result.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> bool {
        // SAFETY: the future in Runs is pinned as the whole is. Pin::set drops it in place.
        let Self::Runs(f) = (unsafe { self.as_mut().get_unchecked_mut() }) else { return true };
        // SAFETY: as above.
        let Poll::Ready(r) = (unsafe { Pin::new_unchecked(f) }).poll(cx) else { return false };
        self.set(Self::Is(r));
        true
    }
    fn take(self: Pin<&mut Self>) -> Option<F::Output> {
        // SAFETY: a future in Runs stays where it is. Only a result moves, which was never pinned.
        let s = unsafe { self.get_unchecked_mut() };
        if !matches!(s, Self::Is(_)) { return None }
        match std::mem::replace(s, Self::Gone) { Self::Is(r) => Some(r), _ => None }
    }
}
struct Both<A: Future, B: Future>(Half<A>, Half<B>);
impl<A: Future, B: Future> Future for Both<A, B> {
    type Output = (A::Output, B::Output);
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: as in First.
        let (mut a, mut b) = unsafe { let s = self.get_unchecked_mut(); (Pin::new_unchecked(&mut s.0), Pin::new_unchecked(&mut s.1)) };
        let done = a.as_mut().poll(cx) & b.as_mut().poll(cx);
        if !done { return Poll::Pending }
        Poll::Ready(a.take().zip(b.take()).expect("polled after it was done"))
    }
}
/// A future with its result changed.
struct Then<F, M>(F, M);
impl<T, F: Future, M: Fn(F::Output) -> T> Future for Then<F, M> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        // SAFETY: the future is pinned as the whole is and never moved. The function is not pinned.
        let (f, map) = unsafe { let s = self.get_unchecked_mut(); (Pin::new_unchecked(&mut s.0), &s.1) };
        f.poll(cx).map(map)
    }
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
    fn nesting_adds_little_to_the_size_of_a_future() {
        let big = || async { let b = [1u8; 4096]; rt::sleep(Duration::ZERO).await; std::hint::black_box(&b); };
        let (one, stop) = (size_of_val(&big()), Cancel::new());
        let nested = stop.run(first(first(big(), std::future::ready(())), std::future::ready(())));
        assert!(size_of_val(&nested) < one + 300, "{} {one}", size_of_val(&nested));
        let limited = rt::timeout(Duration::ZERO, big());
        assert!(size_of_val(&limited) < one + 100, "{} {one}", size_of_val(&limited));
        assert!(size_of_val(&both(big(), big())) < 2 * one + 50);
    }

    #[test]
    fn both_keeps_an_early_result_and_drops_its_future() {
        block_on(async || {
            let held = Rc::new(());
            let inside = held.clone();
            let mut two = Box::pin(both(async move { drop(inside); 1 }, async { rt::sleep(Duration::from_millis(2)).await; "two" }));
            assert!(std::future::poll_fn(|cx| Poll::Ready(two.as_mut().poll(cx).is_pending())).await);
            assert_eq!(Rc::strong_count(&held), 1);
            assert_eq!(two.await, (1, "two"));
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
