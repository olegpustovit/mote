//! Threads that exist while there is work, with a connection each.
use crate::{Error, Options};
use mote::task::{Permit, Semaphore, State};
use rusqlite::Connection;
use std::{collections::VecDeque, panic::{AssertUnwindSafe, catch_unwind}, sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError}, thread, time::Duration};

type Job = Box<dyn FnOnce(Result<&mut Connection, Error>) + Send>;
type Open = Box<dyn FnMut() -> Result<Connection, Error> + Send>;

struct Queue {
    jobs: VecDeque<(Job, Permit)>,
    threads: usize,
    waiting: usize,
    /// The writer's connection while it has no thread.
    kept: Option<Connection>,
    closed: bool,
}
struct Shared { queue: Mutex<Queue>, more: Condvar, open: Mutex<Open>, most: usize, idle: Duration, /** The connection outlives its thread. */ keep: bool }
impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> { self.queue.lock().unwrap_or_else(PoisonError::into_inner) }
}

pub(crate) struct Pool { shared: Arc<Shared>, room: Arc<Semaphore> }
impl Drop for Pool {
    // What is in the queue is still done.
    fn drop(&mut self) { self.shared.queue().closed = true; self.shared.more.notify_all(); }
}

struct Answer<T, E: From<Error>>(Arc<State<Option<Result<T, E>>>>);
impl<T, E: From<Error>> Drop for Answer<T, E> {
    fn drop(&mut self) { self.0.change(|r| { r.get_or_insert_with(|| Err(Error::Panicked.into())); }); }
}

impl Pool {
    pub(crate) fn new(most: usize, o: Options, first: Option<Connection>, open: Open) -> Arc<Self> {
        let keep = first.is_some();
        let queue = Queue { jobs: VecDeque::new(), threads: 0, waiting: 0, kept: first, closed: false };
        let shared = Shared { keep, queue: Mutex::new(queue), more: Condvar::new(), open: Mutex::new(open), most, idle: o.idle };
        Arc::new(Self { shared: Arc::new(shared), room: Arc::new(Semaphore::new(o.queue.max(1))) })
    }

    pub(crate) async fn call<T: Send + 'static, E: From<Error> + Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> Result<T, E> + Send + 'static) -> Result<T, E> {
        let permit = self.room.acquire().await;
        let state = Arc::new(State::new(None));
        let answer = Answer(state.clone());
        self.add(Box::new(move |c| {
            let result = match c { Ok(c) => finished(f(c), c), Err(e) => Err(e.into()) };
            answer.0.change(|r| *r = Some(result));
        }), permit)?;
        state.wait(Option::take).await
    }

    fn add(&self, job: Job, permit: Permit) -> Result<(), Error> {
        let mut q = self.shared.queue();
        q.jobs.push_back((job, permit));
        // Counted together, because a thread that was woken is still waiting until it has the lock.
        if q.jobs.len() <= q.waiting {
            self.shared.more.notify_one();
        } else if q.threads < self.shared.most {
            let shared = self.shared.clone();
            match thread::Builder::new().name("sqlite".into()).spawn(move || work(&shared)) {
                Ok(_) => q.threads += 1,
                Err(e) if q.threads == 0 => { let job = q.jobs.pop_back(); drop(q); drop(job); return Err(Error::Thread(e)) }
                // A thread there is will come to it.
                Err(_) => {}
            }
        }
        Ok(())
    }
}

/// The next operation must not find itself in the transaction of this one, or its work is lost with it.
fn finished<T, E: From<Error>>(result: Result<T, E>, c: &Connection) -> Result<T, E> {
    if c.is_autocommit() { return result }
    let _ = c.execute_batch("ROLLBACK");
    result.and(Err(Error::Unfinished.into()))
}

fn work(shared: &Shared) {
    let mut connection = shared.queue().kept.take();
    while let Some((job, _permit)) = next(shared, &mut connection) {
        if connection.is_none() {
            let opened = (shared.open.lock().unwrap_or_else(PoisonError::into_inner))();
            match opened { Ok(c) => connection = Some(c), Err(e) => { job(Err(e)); continue } }
        }
        let Some(c) = &mut connection else { continue };
        // What a panic leaves behind is unknown. Closing the connection rolls back.
        if catch_unwind(AssertUnwindSafe(|| job(Ok(c)))).is_err() { connection = None }
    }
}

/// Waits for a job. None ends the thread: nothing came for a while, or the database is gone.
fn next(shared: &Shared, connection: &mut Option<Connection>) -> Option<(Job, Permit)> {
    let mut q = shared.queue();
    let mut rested = false;
    loop {
        if let Some(job) = q.jobs.pop_front() { return Some(job) }
        if q.closed || rested {
            q.threads -= 1;
            if !q.closed { q.kept = connection.take() }
            return None;
        }
        q.waiting += 1;
        let (guard, wait) = shared.more.wait_timeout(q, shared.idle).unwrap_or_else(PoisonError::into_inner);
        q = guard;
        q.waiting -= 1;
        if wait.timed_out() && q.jobs.is_empty() {
            // Not under the lock, which the loop takes too. A job that comes meanwhile starts a thread, or is found next.
            drop(q);
            if shared.keep { if let Some(c) = connection { c.flush_prepared_statement_cache(); let _ = c.execute_batch("PRAGMA shrink_memory"); } } else { *connection = None }
            q = shared.queue();
            rested = true;
        }
    }
}
