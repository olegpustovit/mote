//! Durable, at-least-once jobs. Handlers should make side effects idempotent.
use crate::{Error, Listener, Param, Pg, State, bad};
use mote::rt;
use std::{future::{Future, poll_fn}, io, pin::Pin, sync::{Arc, Mutex, Weak}, task::{Context, Poll, Waker}, time::{Duration, Instant}};

const CHANNEL: &str = "mote_jobs";
/// How often an idle worker looks for work it was not told about, unless `check_every` says otherwise.
const CHECK: Duration = Duration::from_secs(60);

struct Sleeping { owner: usize, task: u32, wake: Waker }
#[derive(Default)]
struct Ring { pending: bool, sleeper: Option<Sleeping> }
thread_local!(static OWNER: u8 = const { 0 });
fn owner() -> usize { OWNER.with(|id| std::ptr::from_ref(id).addr()) }
// Wake takes LOCAL before a Ring. Registration only needs LOCAL, so the order cannot reverse.
static LOCAL: Mutex<Vec<(usize, Weak<Mutex<Ring>>)>> = Mutex::new(Vec::new());
pub(crate) fn ring_local() {
    let group = rt::group();
    LOCAL.lock().unwrap_or_else(|e| e.into_inner()).retain(|(id, bell)| {
        let Some(ring) = bell.upgrade() else { return false; };
        if *id == group { Bell(ring).ring(); }
        true
    });
}

/// Wakes the one task that waits for it, and remembers a ring nobody was waiting for.
#[derive(Clone, Default)]
pub(crate) struct Bell(Arc<Mutex<Ring>>);
impl Bell {
    fn register(&self) {
        LOCAL.lock().unwrap_or_else(|e| e.into_inner()).push((rt::group(), Arc::downgrade(&self.0)));
    }
    pub(crate) fn ring(&self) {
        let mut ring = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ring.pending = true;
        if let Some(sleeper) = &ring.sleeper {
            if sleeper.owner == owner() { rt::wake(sleeper.task); }
            else { sleeper.wake.wake_by_ref(); }
        }
    }
    fn poll(&self, cx: &Context<'_>) -> Poll<()> {
        let mut ring = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if std::mem::take(&mut ring.pending) { return Poll::Ready(()); }
        let task = rt::current();
        let owner = owner();
        if ring.sleeper.as_ref().is_none_or(|s| s.task != task || s.owner != owner) {
            ring.sleeper = Some(Sleeping { owner, task, wake: cx.waker().clone() });
        }
        Poll::Pending
    }
}
/// Include this SQL in an application migration. Each schema has one queue.
pub const SCHEMA: &str = "
    CREATE TABLE _mote_jobs (
        id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        payload jsonb NOT NULL,
        run_at timestamptz NOT NULL,
        attempts int NOT NULL DEFAULT 0,
        max_attempts int NOT NULL CHECK (max_attempts > 0),
        leased boolean NOT NULL DEFAULT false,
        failed_at timestamptz
    );
    CREATE INDEX _mote_jobs_ready ON _mote_jobs (run_at, id) WHERE failed_at IS NULL;
";

/// Adds a job and wakes workers on commit: this process's at once, listening ones elsewhere too,
/// the rest at their next check. run_at is PostgreSQL UTC microseconds since 2000, or None to run
/// now. max_attempts includes the initial attempt.
pub async fn enqueue(pg: &mut Pg, payload: &str, run_at: Option<i64>, max_attempts: i32) -> Result<i64, Error> {
    pg.ring = true;
    let mut id = Ok(None);
    pg.query("WITH job AS (
        INSERT INTO _mote_jobs (payload, run_at, max_attempts)
        VALUES ($1, coalesce($2::timestamptz, statement_timestamp()), $3) RETURNING id
    ) SELECT id, pg_catalog.pg_notify('mote_jobs', '') FROM job",
        &[Param::Jsonb(payload), run_at.map_or(Param::Null, Param::TimestampTz), Param::Int4(max_attempts)],
        |mut row| id = row.int8()).await?;
    id?.ok_or_else(|| bad("PostgreSQL returned no job ID").into())
}

/// Puts a failed job back in the queue, to run now, with `more` attempts. Attempts keep counting from
/// where they were, so the waits between them go on doubling. False when there is no failed job with
/// this id: it is waiting, running or done.
pub async fn retry(pg: &mut Pg, id: i64, more: i32) -> Result<bool, Error> {
    pg.ring = true;
    let count = pg.query("UPDATE _mote_jobs SET failed_at = NULL, max_attempts = attempts + $2,
        run_at = statement_timestamp() WHERE id = $1 AND failed_at IS NOT NULL AND $2 > 0
        RETURNING pg_catalog.pg_notify('mote_jobs', '')", &[Param::Int8(id), Param::Int4(more)], |_| {}).await?;
    Ok(count != 0)
}

/// The claimed job and its lease generation. A handler can finish only its own attempt.
#[derive(Debug)]
pub struct Job { pub id: i64, pub payload: String, attempt: i32, lease_secs: i32, confirmed_until: Instant }
impl Job {
    pub fn attempt(&self) -> i32 { self.attempt }

    /// Removes a completed job. Returns false if the lease expired or ownership changed.
    pub async fn complete(&self, pg: &mut Pg) -> Result<bool, Error> {
        let count = pg.query("DELETE FROM _mote_jobs WHERE id = $1 AND attempts = $2
            AND leased AND failed_at IS NULL AND run_at > statement_timestamp() RETURNING id", &self.key(), |_| {}).await?;
        Ok(count != 0)
    }

    /// Releases the job with exponential backoff, or leaves it marked failed at its attempt limit.
    /// Returns false if the lease expired or ownership changed.
    pub async fn fail(&self, pg: &mut Pg) -> Result<bool, Error> {
        let count = pg.query("UPDATE _mote_jobs SET leased = false,
            failed_at = CASE WHEN attempts >= max_attempts THEN statement_timestamp() END,
            run_at = statement_timestamp() + least(3600, 1 << least(attempts - 1, 12)) * interval '1 second'
            WHERE id = $1 AND attempts = $2 AND leased AND failed_at IS NULL AND run_at > statement_timestamp()
            RETURNING pg_catalog.pg_notify('mote_jobs', '')", &self.key(), |_| {}).await?;
        Ok(count != 0)
    }

    /// Runs a handler while this claim can be confirmed, borrowing renewal connections from the pool
    /// (call [crate::configure] first). The handler is paused while renewal is in flight or retried.
    /// If the claim is lost or cannot be confirmed in time, drops the handler and returns None.
    /// This does not complete or fail the job; settle it separately on Some. Side effects must
    /// still be idempotent. Do not retain a pooled connection while calling this method.
    pub async fn with_lease<T>(&self, handler: impl Future<Output = T>) -> Option<T> {
        self.keep_lease(handler, async || self.renew(&mut *crate::get().await?).await).await
    }

    async fn renew(&self, pg: &mut Pg) -> Result<bool, Error> {
        let count = pg.query("WITH claim AS MATERIALIZED (
            SELECT id, run_at FROM _mote_jobs WHERE id = $1 AND attempts = $2 AND leased AND failed_at IS NULL FOR UPDATE
        ) UPDATE _mote_jobs AS j SET run_at = clock_timestamp() + $3 * interval '1 second'
            FROM claim WHERE j.id = claim.id AND claim.run_at > clock_timestamp() RETURNING j.id",
            &[Param::Int8(self.id), Param::Int4(self.attempt), Param::Int4(self.lease_secs)], |_| {}).await?;
        Ok(count != 0)
    }

    async fn keep_lease<T>(&self, handler: impl Future<Output = T>, mut renew: impl AsyncFnMut() -> Result<bool, Error>) -> Option<T> {
        let lease = Duration::from_secs(self.lease_secs as u64);
        let interval = lease / 3;
        let mut deadline = self.confirmed_until;
        let mut handler = std::pin::pin!(handler);
        loop {
            let started = Instant::now();
            if started >= deadline { return None }
            let result = rt::timeout(interval.min(deadline - started), renew()).await;
            if Instant::now() >= deadline { return None }
            match result {
                Ok(Ok(true)) => deadline = started + lease,
                Ok(Ok(false)) => return None,
                Ok(Err(e)) if !passing(&e) => return None,
                Ok(Err(_)) | Err(_) => {
                    // A lost reply might have committed, but only an acknowledged renewal extends this deadline.
                    rt::sleep(Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now()))).await;
                    continue;
                }
            }
            let next = (started + interval).saturating_duration_since(Instant::now());
            if let Ok(value) = rt::timeout(next, handler.as_mut()).await {
                return (Instant::now() < deadline).then_some(value);
            }
        }
    }

    fn key(&self) -> [Param<'static>; 2] { [Param::Int8(self.id), Param::Int4(self.attempt)] }
}

async fn claim(pg: &mut Pg, lease_secs: i32) -> Result<Option<Job>, Error> {
    let mut job = Ok(None);
    let confirmed_until = Instant::now() + Duration::from_secs(lease_secs as u64);
    pg.query("WITH expired AS (
        UPDATE _mote_jobs SET leased = false, failed_at = statement_timestamp() WHERE id IN (
            SELECT id FROM _mote_jobs WHERE failed_at IS NULL AND attempts >= max_attempts
                AND run_at <= statement_timestamp() LIMIT 32 FOR UPDATE SKIP LOCKED
        )
    ), candidate AS (
        SELECT id FROM _mote_jobs WHERE failed_at IS NULL AND attempts < max_attempts
            AND run_at <= statement_timestamp() ORDER BY run_at, id LIMIT 1 FOR UPDATE SKIP LOCKED
    ) UPDATE _mote_jobs AS j SET leased = true, attempts = attempts + 1,
        run_at = statement_timestamp() + $1 * interval '1 second'
        FROM candidate WHERE j.id = candidate.id RETURNING j.id, j.payload, j.attempts",
        &[Param::Int4(lease_secs)], |mut row| {
            job = (|| {
                let id = row.int8()?.ok_or_else(|| bad("NULL job ID"))?;
                let payload = row.jsonb()?.ok_or_else(|| bad("NULL job payload"))?.to_owned();
                let attempt = row.int4()?.ok_or_else(|| bad("NULL job attempt"))?;
                Ok::<_, io::Error>(Some(Job { id, payload, attempt, lease_secs, confirmed_until }))
            })();
        }).await?;
    Ok(job?)
}

/// Until the next job is due, or the next check, whichever is sooner. A job leased by a process
/// that died is due when its lease ends.
async fn delay(pg: &mut Pg, every: Duration) -> Result<Duration, Error> {
    let mut millis = Ok(None);
    let most = every.as_millis().min(i64::MAX as u128) as i64;
    // Clipped on the server: run_at may be infinite.
    pg.query("SELECT ceil(1000 * extract(epoch FROM greatest(statement_timestamp(),
        least(min(run_at), statement_timestamp() + $1 * interval '1 millisecond')) - statement_timestamp()))::bigint
        FROM _mote_jobs WHERE failed_at IS NULL", &[Param::Int8(most)], |mut row| millis = row.int8()).await?;
    // Something due already is being claimed by another worker: do not spin on it.
    Ok(millis?.map_or(every, |ms| Duration::from_millis(ms.max(100) as u64)).min(every))
}

type Timer = (Instant, Pin<Box<dyn Future<Output = ()>>>);

/// How a worker reaches the database and hears of new jobs.
enum Source {
    /// A connection of its own, which also listens.
    Own(Listener),
    /// Queries go over the pool; this process's commits ring, and so may a shared listener.
    Pool(Bell),
}

/// Claims jobs one at a time.
pub struct Worker { source: Source, lease_secs: i32, every: Duration, registered: bool, timer: Option<Timer> }

fn seconds(lease: Duration) -> Result<i32, Error> {
    i32::try_from(lease.as_secs()).ok().filter(|&n| n > 0)
        .ok_or_else(|| bad("job lease must be at least one second and fit in an int4").into())
}

impl Listener {
    /// A worker that shares this connection, for an app that already listens for something else:
    /// one listening connection instead of two. Its queries use the pool (`configure` first), and it
    /// hears of other processes' jobs while this listener's `run` or `next` is being polled. One per listener.
    pub async fn worker(&mut self, lease: Duration) -> Result<Worker, Error> {
        let lease_secs = seconds(lease)?;
        let bell = Bell::default();
        self.add_bell(CHANNEL, bell.clone()).await?;
        Ok(Worker { source: Source::Pool(bell), lease_secs, every: CHECK, registered: false, timer: None })
    }
}

impl Worker {
    /// A worker that keeps no connection: it borrows one from the pool (`configure` first) when it
    /// looks for work. It hears at once of jobs this process commits, wakes when the next delayed job
    /// is due, and finds jobs committed or abandoned by other processes at its next check, so those
    /// wait at most [`check_every`](Self::check_every), 60 s unless changed.
    /// lease should cover the longest expected handler. A lost worker's jobs retry after its lease.
    pub fn new(lease: Duration) -> Result<Self, Error> {
        let lease_secs = seconds(lease)?;
        let bell = Bell::default();
        Ok(Self { source: Source::Pool(bell), lease_secs, every: CHECK, registered: false, timer: None })
    }

    /// Sets how often an idle worker looks for work it was not told about.
    pub fn check_every(mut self, every: Duration) -> Self {
        self.every = every.max(Duration::from_millis(100));
        self
    }

    /// A worker with one dedicated connection, which stays open and hears at once of jobs committed
    /// by any process. For a process that only works jobs, or when 60 s is too long to wait.
    pub async fn connect(url: &str, lease: Duration) -> Result<Self, Error> {
        let lease_secs = seconds(lease)?;
        Ok(Self { source: Source::Own(Listener::connect(url, CHANNEL).await?), lease_secs, every: CHECK, registered: false, timer: None })
    }

    /// Waits for a due job, or returns None at runtime shutdown.
    /// What passes by itself is retried: a lost connection, a lock held too long, a server that is full.
    /// Other errors are returned.
    pub async fn next(&mut self) -> Result<Option<Job>, Error> {
        if !self.registered && let Source::Pool(bell) = &self.source {
            bell.register();
            self.registered = true;
        }
        let mut retry = Duration::from_millis(100);
        while !rt::draining() {
            let checked = match &mut self.source {
                Source::Own(listener) => check(&mut listener.pg, self.lease_secs, self.every).await,
                Source::Pool(_) => match crate::get().await {
                    Ok(mut pg) => check(&mut pg, self.lease_secs, self.every).await,
                    Err(e) => Err(e),
                },
            };
            let done = match checked {
                Ok(Ok(job)) => return Ok(Some(job)),
                Ok(Err(wait)) => {
                    retry = Duration::from_millis(100);
                    self.wait(wait).await
                }
                Err(e) => Err(e),
            };
            match (done, &mut self.source) {
                (Ok(()), _) => {}
                (Err(_), _) if rt::draining() => break,
                (Err(_), Source::Own(listener)) if listener.pg.state == State::Busy => {
                    if !listener.reconnect().await { break; }
                }
                // The pool opens a new connection next time.
                (Err(e), _) if passing(&e) => {
                    rt::sleep(retry).await;
                    retry = (retry * 2).min(Duration::from_secs(60));
                }
                (Err(e), _) => return Err(e),
            }
        }
        Ok(None)
    }

    /// Until the next notification, deadline or shutdown.
    async fn wait(&mut self, wait: Duration) -> Result<(), Error> {
        let deadline = Instant::now() + wait;
        if self.timer.as_ref().is_none_or(|(at, _)| deadline < *at) {
            self.timer = Some((deadline, Box::pin(rt::sleep(wait))));
        }
        let timer = &mut self.timer;
        let mut due = |cx: &mut std::task::Context<'_>| {
            if rt::draining() { return true; }
            let due = timer.as_mut().unwrap().1.as_mut().poll(cx).is_ready();
            if due { *timer = None; }
            due
        };
        match &mut self.source {
            Source::Pool(bell) => {
                poll_fn(|cx| if due(cx) { Poll::Ready(()) } else { bell.poll(cx) }).await;
                Ok(())
            }
            Source::Own(listener) => {
                let result = {
                    let mut incoming = std::pin::pin!(listener.next());
                    poll_fn(|cx| {
                        if due(cx) { return Poll::Ready(Ok(())); }
                        incoming.as_mut().poll(cx).map(|result| result.map(drop))
                    }).await
                };
                if result.is_err() { listener.pg.close(); }
                result
            }
        }
    }
}

/// Errors that time or a new connection can cure: the server is stopping, a statement took too long (classes 57
/// and 55), it is out of resources (53), or this transaction lost against another (40).
fn passing(e: &Error) -> bool {
    matches!(e, Error::Io(_)) || e.sqlstate().is_some_and(|code| ["40", "53", "55", "57"].iter().any(|class| code.starts_with(class)))
}

/// A job, or how long until one could be due.
async fn check(pg: &mut Pg, lease_secs: i32, every: Duration) -> Result<Result<Job, Duration>, Error> {
    match claim(pg, lease_secs).await? {
        Some(job) => Ok(Ok(job)),
        None => Ok(Err(delay(pg, every).await?)),
    }
}

#[cfg(test)]
mod tests;
