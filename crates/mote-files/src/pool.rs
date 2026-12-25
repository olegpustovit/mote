//! A few threads for calls that wait for a disk. They start on demand and end after a quiet while.
use std::{collections::VecDeque, io, panic::{AssertUnwindSafe, catch_unwind}, pin::Pin, sync::{Arc, Condvar, Mutex, MutexGuard}, task::{Context, Poll, Waker}, thread, time::Duration};

type Job = Box<dyn FnOnce() + Send>;
struct State { jobs: VecDeque<Job>, threads: usize, idle: usize }
pub(crate) struct Pool { state: Mutex<State>, bell: Condvar }

const THREADS: usize = 4;
const QUIET: Duration = Duration::from_secs(5);
/// Separate, so that downloads do not wait behind a queue of fsyncs.
pub(crate) static WRITE: Pool = Pool::new();
pub(crate) static READ: Pool = Pool::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

impl Pool {
    const fn new() -> Self { Pool { state: Mutex::new(State { jobs: VecDeque::new(), threads: 0, idle: 0 }), bell: Condvar::new() } }

    fn submit(&'static self, job: Job) -> io::Result<()> {
        let mut s = lock(&self.state);
        s.jobs.push_back(job);
        if s.idle >= s.jobs.len() { self.bell.notify_one(); return Ok(()) }
        if s.threads < THREADS {
            match thread::Builder::new().name("disk".into()).stack_size(256 << 10).spawn(move || self.work()) {
                Ok(_) => s.threads += 1,
                // The threads there are will come to it. Without any, nothing would.
                Err(e) if s.threads == 0 => { let job = s.jobs.pop_back(); drop(s); drop(job); return Err(e) }
                Err(_) => {}
            }
        }
        Ok(())
    }

    fn work(&self) {
        let mut s = lock(&self.state);
        loop {
            while let Some(job) = s.jobs.pop_front() {
                drop(s);
                job();
                s = lock(&self.state);
            }
            s.idle += 1;
            let (woken, quiet) = self.bell.wait_timeout(s, QUIET).unwrap_or_else(|e| e.into_inner());
            s = woken;
            s.idle -= 1;
            if quiet.timed_out() && s.jobs.is_empty() {
                s.threads -= 1;
                if s.threads == 0 { s.jobs = VecDeque::new() }
                return;
            }
        }
    }

    /// Runs `f` on one of the threads. Given up before its turn it never runs, and given up later its result is dropped
    /// on a thread too, because closing or deleting a large file takes time as well.
    pub(crate) async fn run<T: Send + 'static>(&'static self, f: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
        let slot = Arc::new(Mutex::new(Slot::Waiting(None)));
        let theirs = slot.clone();
        let ask = Ask { pool: self, slot };
        self.submit(Box::new(move || {
            if matches!(*lock(&theirs), Slot::Over) { return }
            let result = catch_unwind(AssertUnwindSafe(f));
            let result = match result { Ok(v) => Slot::Done(v), Err(_) => Slot::Failed };
            let mut s = lock(&theirs);
            if matches!(*s, Slot::Over) { drop(s); drop(result); return }
            if let Slot::Waiting(Some(waker)) = std::mem::replace(&mut *s, result) { drop(s); waker.wake() }
        }))?;
        ask.await
    }
    /// Drops `v` on a thread, or here if there can be none.
    pub(crate) fn dispose(&'static self, v: impl Send + 'static) { let _ = self.submit(Box::new(move || drop(v))); }
    /// Waits for all work so far and then keeps every thread until the result is dropped, so that a test decides what
    /// happens first. Another call waits until then.
    #[cfg(test)]
    pub(crate) fn occupy(&'static self) -> impl Drop + use<> {
        static ONE: Mutex<()> = Mutex::new(());
        struct Threads(Vec<std::sync::mpsc::Sender<()>>, #[allow(dead_code)] MutexGuard<'static, ()>);
        let one = lock(&ONE);
        impl Drop for Threads { fn drop(&mut self) { self.0.clear() } }
        let (here, all) = std::sync::mpsc::channel();
        let held = (0..THREADS).map(|_| {
            let (hold, held) = std::sync::mpsc::channel();
            let here = here.clone();
            self.submit(Box::new(move || { let _ = here.send(()); let _ = held.recv(); })).unwrap();
            hold
        }).collect();
        for _ in 0..THREADS { all.recv().unwrap(); }
        Threads(held, one)
    }
}

enum Slot<T> { Waiting(Option<Waker>), Done(T), Failed, Over }
struct Ask<T: Send + 'static> { pool: &'static Pool, slot: Arc<Mutex<Slot<T>>> }
impl<T: Send + 'static> Future for Ask<T> {
    type Output = io::Result<T>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut s = lock(&self.slot);
        if let Slot::Waiting(w) = &mut *s {
            if w.as_ref().is_none_or(|w| !w.will_wake(cx.waker())) { *w = Some(cx.waker().clone()) }
            return Poll::Pending;
        }
        match std::mem::replace(&mut *s, Slot::Over) {
            Slot::Done(v) => Poll::Ready(Ok(v)),
            _ => Poll::Ready(Err(io::Error::other("work on a file panicked"))),
        }
    }
}
impl<T: Send + 'static> Drop for Ask<T> {
    fn drop(&mut self) {
        let was = std::mem::replace(&mut *lock(&self.slot), Slot::Over);
        if let Slot::Done(v) = was { self.pool.dispose(v) }
    }
}

#[cfg(test)]
mod tests;
