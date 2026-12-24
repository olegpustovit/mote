//! Durable, at-least-once jobs. Handlers should make side effects idempotent.
use crate::{Error, Listener, Param, Pg, State, bad};
use mote::rt;
use std::{future::{Future, poll_fn}, io, pin::Pin, task::Poll, time::{Duration, Instant}};

const CHANNEL: &str = "mote_jobs";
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

/// Claims jobs using one dedicated connection, which also subscribes to the queue's notifications.
pub struct Worker { listener: Listener, lease_secs: i32, timer: Option<Timer> }
impl Worker {
    /// lease should cover the longest expected handler. A lost worker's jobs retry after its lease.
    pub async fn connect(url: &str, lease: Duration) -> Result<Self, Error> {
        let lease_secs = i32::try_from(lease.as_secs()).ok().filter(|&n| n > 0)
            .ok_or_else(|| bad("job lease must be at least one second and fit in an int4"))?;
        Ok(Self { listener: Listener::connect(url, CHANNEL).await?, lease_secs, timer: None })
    }

    /// Waits for a due job or runtime shutdown. The idle safety check runs once per minute.
    /// Notifications trigger a check, and future jobs can set an earlier deadline.
    pub async fn next(&mut self) -> Result<Option<Job>, Error> {
        while !rt::draining() {
            let result = async {
                let pg = &mut self.listener.pg;
                if let Some(job) = claim(pg, self.lease_secs).await? { return Ok(Some(job)); }
                let wait = delay(pg).await?;
                let deadline = Instant::now() + wait;
                if self.timer.as_ref().is_none_or(|(at, _)| deadline < *at) {
                    self.timer = Some((deadline, Box::pin(rt::sleep(wait))));
                }
                let timer = &mut self.timer;
                let wait_result = {
                    let mut incoming = std::pin::pin!(self.listener.next());
                    poll_fn(|cx| {
                        if rt::draining() { return Poll::Ready(Ok(())); }
                        if timer.as_mut().unwrap().1.as_mut().poll(cx).is_ready() {
                            *timer = None;
                            return Poll::Ready(Ok(()));
                        }
                        incoming.as_mut().poll(cx).map(|result| result.map(drop))
                    }).await
                };
                if wait_result.is_err() { self.listener.pg.close(); }
                wait_result?;
                Ok::<_, Error>(None)
            }.await;
            match result {
                Ok(Some(job)) => return Ok(Some(job)),
                Ok(None) => {},
                Err(_) if rt::draining() => return Ok(None),
                Err(_) if self.listener.pg.state == State::Busy => {
                    if !self.listener.reconnect().await { return Ok(None); }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
