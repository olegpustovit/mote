//! Durable, at-least-once jobs. Handlers should make side effects idempotent.
use crate::{Error, Listener, Param, Pg, State, bad};
use mote::rt;
use std::{cell::Cell, future::{Future, poll_fn}, io, pin::Pin, rc::Rc, task::Poll, time::{Duration, Instant}};

const CHANNEL: &str = "mote_jobs";

/// Wakes the one task that waits for it, and remembers a ring nobody was waiting for.
#[derive(Clone, Default)]
pub(crate) struct Bell(Rc<(Cell<bool>, Cell<Option<u32>>)>);
impl Bell {
    pub(crate) fn ring(&self) {
        self.0.0.set(true);
        if let Some(task) = self.0.1.take() { rt::wake(task); }
    }
    fn poll(&self) -> Poll<()> {
        if self.0.0.replace(false) { return Poll::Ready(()); }
        self.0.1.set(Some(rt::current()));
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

/// Adds a job and wakes workers on commit. run_at is PostgreSQL UTC microseconds since 2000,
/// or None to run now. max_attempts includes the initial attempt.
pub async fn enqueue(pg: &mut Pg, payload: &str, run_at: Option<i64>, max_attempts: i32) -> Result<i64, Error> {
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
    let count = pg.query("UPDATE _mote_jobs SET failed_at = NULL, max_attempts = attempts + $2,
        run_at = statement_timestamp() WHERE id = $1 AND failed_at IS NOT NULL AND $2 > 0
        RETURNING pg_catalog.pg_notify('mote_jobs', '')", &[Param::Int8(id), Param::Int4(more)], |_| {}).await?;
    Ok(count != 0)
}

/// The claimed job and its lease generation. A handler can finish only its own attempt.
#[derive(Debug)]
pub struct Job { pub id: i64, pub payload: String, attempt: i32 }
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

    fn key(&self) -> [Param<'static>; 2] { [Param::Int8(self.id), Param::Int4(self.attempt)] }
}

async fn claim(pg: &mut Pg, lease_secs: i32) -> Result<Option<Job>, Error> {
    let mut job = Ok(None);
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
                Ok::<_, io::Error>(Some(Job { id, payload, attempt }))
            })();
        }).await?;
    Ok(job?)
}

async fn delay(pg: &mut Pg) -> Result<Duration, Error> {
    let mut seconds = Ok(None);
    pg.query("SELECT ceil(extract(epoch FROM greatest(statement_timestamp() + interval '1 second',
        least(min(run_at), statement_timestamp() + interval '60 seconds')) - statement_timestamp()))::bigint
        FROM _mote_jobs WHERE failed_at IS NULL", &[], |mut row| seconds = row.int8()).await?;
    Ok(Duration::from_secs(seconds?.unwrap_or(60) as u64))
}

type Timer = (Instant, Pin<Box<dyn Future<Output = ()>>>);

/// How a worker reaches the database and hears of new jobs.
enum Source {
    /// A connection of its own, which also listens.
    Own(Listener),
    /// Another task's listener rings; queries go over the pool.
    Shared(Bell),
}

/// Claims jobs one at a time.
pub struct Worker { source: Source, lease_secs: i32, timer: Option<Timer> }

fn seconds(lease: Duration) -> Result<i32, Error> {
    i32::try_from(lease.as_secs()).ok().filter(|&n| n > 0)
        .ok_or_else(|| bad("job lease must be at least one second and fit in an int4").into())
}

impl Listener {
    /// A worker that shares this connection, for an app that already listens for something else:
    /// one listening connection instead of two. Its queries use the pool (`configure` first), and it
    /// hears of jobs only while this listener's `run` or `next` is being polled. One per listener.
    pub async fn worker(&mut self, lease: Duration) -> Result<Worker, Error> {
        let lease_secs = seconds(lease)?;
        let bell = Bell::default();
        self.add_bell(CHANNEL, bell.clone()).await?;
        Ok(Worker { source: Source::Shared(bell), lease_secs, timer: None })
    }
}

impl Worker {
    /// A worker with one dedicated connection, which also subscribes to the queue's notifications.
    /// lease should cover the longest expected handler. A lost worker's jobs retry after its lease.
    pub async fn connect(url: &str, lease: Duration) -> Result<Self, Error> {
        let lease_secs = seconds(lease)?;
        Ok(Self { source: Source::Own(Listener::connect(url, CHANNEL).await?), lease_secs, timer: None })
    }

    /// Waits for a due job, or returns None at runtime shutdown. The idle safety check runs once
    /// per minute. Notifications trigger a check, and future jobs can set an earlier deadline.
    /// What passes by itself is retried: a lost connection, a lock held too long, a server that is full.
    /// Other errors are returned.
    pub async fn next(&mut self) -> Result<Option<Job>, Error> {
        let mut retry = Duration::from_millis(100);
        while !rt::draining() {
            let checked = match &mut self.source {
                Source::Own(listener) => check(&mut listener.pg, self.lease_secs).await,
                Source::Shared(_) => match crate::get().await {
                    Ok(mut pg) => check(&mut pg, self.lease_secs).await,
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
            Source::Shared(bell) => {
                poll_fn(|cx| if due(cx) { Poll::Ready(()) } else { bell.poll() }).await;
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
async fn check(pg: &mut Pg, lease_secs: i32) -> Result<Result<Job, Duration>, Error> {
    match claim(pg, lease_secs).await? {
        Some(job) => Ok(Ok(job)),
        None => Ok(Err(delay(pg).await?)),
    }
}

#[cfg(test)]
mod tests;
