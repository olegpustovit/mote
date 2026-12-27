//! A few threads for calls that wait for a disk. They start on demand and end after a quiet while.
use std::{cell::Cell, collections::VecDeque, future::poll_fn, io, panic::{AssertUnwindSafe, catch_unwind}, sync::{Arc, Condvar, Mutex, MutexGuard}, task::{Context, Poll, Waker}, thread, time::Duration};

/// The room it wants in its buffer comes last. Without that buffer no thread takes it.
type Job = (Arc<Task<dyn Part>>, Buf, usize);
struct State { jobs: VecDeque<Job>, lent: usize, /** Kept as long as there are threads. With musl a new one is a new mapping. */ spare: Vec<Vec<u8>>, threads: usize, idle: usize }
pub(crate) struct Pool { state: Mutex<State>, bell: Condvar }

const THREADS: usize = 4;
/// Buffers lent at a time. However many jobs wait for a slow disk, those the threads do not come to next have none.
/// All loops of the process share them, so a loop that is blocked holds those of its finished reads until it goes on.
const BUFS: usize = 32;
const QUIET: Duration = Duration::from_secs(5);
/// Separate, so that downloads do not wait behind a queue of fsyncs.
pub(crate) static WRITE: Pool = Pool::new();
pub(crate) static READ: Pool = Pool::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

impl Pool {
    const fn new() -> Self { Pool { state: Mutex::new(State { jobs: VecDeque::new(), lent: 0, spare: Vec::new(), threads: 0, idle: 0 }), bell: Condvar::new() } }

    fn submit(&'static self, task: Arc<Task<dyn Part>>, room: usize, first: bool) -> io::Result<()> {
        let mut job = (task, Buf(self, Vec::new(), false), room);
        let mut s = lock(&self.state);
        if job.2 > 0 && s.lent < BUFS { s.lent += 1; job.1.1 = s.spare.pop().unwrap_or_else(|| Vec::with_capacity(job.2)) }
        if first { s.jobs.push_front(job) } else { s.jobs.push_back(job) }
        if first || s.idle >= s.jobs.len() { self.bell.notify_one() }
        if s.idle < s.jobs.len() && s.threads < THREADS {
            match thread::Builder::new().name("disk".into()).stack_size(256 << 10).spawn(move || self.work()) {
                Ok(_) => s.threads += 1,
                // The threads there are will come to it. Without any, nothing would.
                Err(e) if s.threads == 0 => { let job = s.jobs.pop_back(); drop(s); drop(job); return Err(e) }
                Err(_) => {}
            }
        }
        Ok(())
    }

    /// Wakes a thread for each job that can begin, also for those which only waited for the ones before them.
    fn ring(&self, s: &State) { for _ in s.jobs.iter().take_while(|j| j.1.1.capacity() >= j.2).take(s.idle) { self.bell.notify_one() } }

    fn work(&self) {
        let mut s = lock(&self.state);
        loop {
            while let Some((task, mut buf, _)) = s.jobs.pop_front_if(|j| j.1.1.capacity() >= j.2) {
                drop(s);
                task.go(&mut buf);
                drop((task, buf));
                s = lock(&self.state);
            }
            s.idle += 1;
            let (woken, quiet) = self.bell.wait_timeout(s, QUIET).unwrap_or_else(|e| e.into_inner());
            s = woken;
            s.idle -= 1;
            if quiet.timed_out() && s.jobs.is_empty() {
                s.threads -= 1;
                if s.threads == 0 {
                    (s.jobs, s.spare) = (VecDeque::new(), Vec::new());
                    // The loop has done this already, when its last request was over. It runs on this thread with the pool
                    // locked, and takes the allocator's locks: an allocation elsewhere may wait for it.
                    #[cfg(all(target_env = "gnu", not(miri)))]
                    // SAFETY: a plain call that only gives free memory back.
                    unsafe { libc::malloc_trim(0); }
                }
                return;
            }
        }
    }

    /// Runs `f` on one of the threads. Given up before its turn it never runs, and given up later its result is dropped
    /// on a thread too, because closing or deleting a large file takes time as well.
    pub(crate) fn run<T: Send + 'static>(&'static self, f: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = io::Result<T>> { self.lend(0, |_| f()) }
    /// The same with a buffer of `room` bytes, the same number for all work of one pool. It comes from the caller's thread, and `f` may take it out.
    pub(crate) async fn lend<T: Send + 'static>(&'static self, room: usize, f: impl FnOnce(&mut Buf) -> T + Send + 'static) -> io::Result<T> {
        let task = Arc::new(Task { step: Mutex::new(Step::Waiting(None)), part: Mutex::new(Stage::Work(f)) });
        let ask = Ask(self, task.clone());
        self.submit(task.clone(), room, false)?;
        let done = poll_fn(|cx| ask.poll(cx)).await;
        let stage = std::mem::replace(&mut *lock(&task.part), Stage::Empty);
        match stage { Stage::Result(v) if done => Ok(v), _ => Err(io::Error::other("work on a file panicked")) }
    }
    /// Drops `v` on a thread, or here if there can be none.
    pub(crate) fn dispose(&'static self, v: impl Send + 'static) {
        let part = Mutex::new(Stage::<fn(&mut Buf) -> _, _>::Result(v));
        let _ = self.submit(Arc::new(Task { step: Mutex::new(Step::Waiting(None)), part }), 0, false);
    }
    #[cfg(test)]
    pub(crate) fn idle(&self) -> usize { lock(&self.state).idle }
    /// Jobs for the threads, jobs waiting for a buffer, and buffers lent.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize, usize) { let s = lock(&self.state); let wait = s.jobs.iter().filter(|j| j.1.1.capacity() < j.2).count(); (s.jobs.len() - wait, wait, s.lent) }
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
            let part = Mutex::new(Stage::Work(move |_: &mut Buf| { let _ = here.send(()); let _ = held.recv(); }));
            self.submit(Arc::new(Task { step: Mutex::new(Step::Waiting(None)), part }), 0, false).unwrap();
            hold
        }).collect();
        for _ in 0..THREADS { all.recv().unwrap(); }
        Threads(held, one)
    }
}

/// A lent buffer, or nothing. When it is dropped, on any thread, the next job that waits for one has it. With `true` at
/// the end, only for a task of a loop, the threads hear of it when the loop has done what was ready: once for all buffers.
pub(crate) struct Buf(&'static Pool, pub Vec<u8>, pub bool);
impl Buf { pub(crate) fn take(&mut self) -> Buf { Buf(self.0, std::mem::take(&mut self.1), false) } }
thread_local!(static LATER: Cell<bool> = const { Cell::new(false) });
struct Later(&'static Pool);
impl Drop for Later { fn drop(&mut self) { LATER.set(false); self.0.ring(&lock(&self.0.state)) } }
impl Drop for Buf {
    fn drop(&mut self) {
        if self.1.capacity() == 0 { return }
        let mut buf = std::mem::take(&mut self.1);
        let mut s = lock(&self.0.state);
        buf.clear();
        // At most BUFS have theirs, and those are the first, so this does not look far.
        let Some(job) = s.jobs.iter_mut().find(|j| j.1.1.capacity() < j.2) else {
            s.lent -= 1;
            if s.threads > 0 { s.spare.push(buf) }
            return
        };
        job.1.1 = buf;
        if !self.2 { return self.0.ring(&s) }
        let idle = s.idle > 0;
        drop(s);
        if idle && !LATER.replace(true) { let later = Later(self.0); mote::rt::spawn(async move { drop(later) }) }
    }
}

/// Work on its way to a thread and its result back. Only the part knows the types, so all else is there once.
struct Task<P: ?Sized> { step: Mutex<Step>, part: P }
enum Step { Waiting(Option<Waker>), Done, Failed, /** Nobody waits, and a thread drops what is left. */ Over }
enum Stage<F, T> { Work(F), Result(T), Empty }
trait Part: Send + Sync { fn run(&self, buf: &mut Buf); fn clear(&self); }
impl<T: Send, F: FnOnce(&mut Buf) -> T + Send> Part for Mutex<Stage<F, T>> {
    fn run(&self, buf: &mut Buf) {
        let stage = std::mem::replace(&mut *lock(self), Stage::Empty);
        // What is only there to be dropped ends here.
        if let Stage::Work(f) = stage { let v = f(buf); *lock(self) = Stage::Result(v) }
    }
    fn clear(&self) { let _stage = std::mem::replace(&mut *lock(self), Stage::Empty); }
}
impl Task<dyn Part> {
    fn go(&self, buf: &mut Buf) {
        let over = matches!(*lock(&self.step), Step::Over);
        let done = !over && catch_unwind(AssertUnwindSafe(|| self.part.run(buf))).is_ok();
        let mut s = lock(&self.step);
        if matches!(*s, Step::Over) { drop(s); return self.part.clear() }
        if let Step::Waiting(Some(waker)) = std::mem::replace(&mut *s, if done { Step::Done } else { Step::Failed }) { drop(s); waker.wake() }
    }
}
/// The side that waits.
struct Ask(&'static Pool, Arc<Task<dyn Part>>);
impl Ask {
    fn poll(&self, cx: &mut Context<'_>) -> Poll<bool> {
        let mut s = lock(&self.1.step);
        if let Step::Waiting(w) = &mut *s {
            if w.as_ref().is_none_or(|w| !w.will_wake(cx.waker())) { *w = Some(cx.waker().clone()) }
            return Poll::Pending;
        }
        Poll::Ready(matches!(std::mem::replace(&mut *s, Step::Over), Step::Done))
    }
}
impl Drop for Ask {
    fn drop(&mut self) {
        let was = std::mem::replace(&mut *lock(&self.1.step), Step::Over);
        // Before all others, because it may have the buffer that they wait for.
        if matches!(was, Step::Done) { let _ = self.0.submit(self.1.clone(), 0, true); }
    }
}

#[cfg(test)]
mod tests;
