//! Background work that is enqueued with the write that causes it, retried when it fails, and
//! heard of over the same listening connection as the app's live updates.
use mote::{
    json,
    log::{self, F},
    rt::{self, Topic},
};
use mote_pg::{self as pg, Error, Listener, Param, jobs};
use std::{rc::Rc, time::Duration};

/// In an app: `jobs::SCHEMA` copied into a migration, beside the app's own tables.
const TABLES: &str = "CREATE TABLE accounts (email text PRIMARY KEY)";

/// The account and its welcome mail commit together: either both happen or neither.
async fn sign_up(email: &str) -> Result<(), Error> {
    let mut db = pg::get().await?;
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO accounts (email) VALUES ($1)", &[Param::Text(email)], |_| {}).await?;
    let mut payload = Vec::new(); // jsonb
    json::str(&mut payload, email.as_bytes());
    let payload = String::from_utf8_lossy(&payload);
    // None: run now. 5: attempts in all.
    jobs::enqueue(&mut tx, &payload, None, 5).await?;
    tx.commit().await
}

/// Stands for the slow or unreliable part. A job can run twice, so this must be safe to repeat.
async fn send_welcome(payload: &str) -> Result<(), &'static str> {
    if payload.ends_with(".invalid\"") { Err("no such domain") } else { Ok(()) }
}

/// Runs one job and records how it went. Take a connection after the slow part, not before.
async fn handle(job: jobs::Job) -> Result<(), Error> {
    let sent = send_welcome(&job.payload).await;
    let mut db = pg::get().await?;
    match sent {
        Ok(()) => job.complete(&mut db).await?,
        Err(why) => {
            log::event("error", "job failed", &[("id", F::N(job.id)), ("error", F::S(why))]);
            // Runs again after 1, 2, 4, ... seconds; after the last attempt it stays, marked failed.
            job.fail(&mut db).await?
        }
    };
    Ok(())
}

/// The worker loop: one job at a time until the app stops.
async fn work(mut worker: jobs::Worker) -> Result<(), Error> {
    while let Some(job) = worker.next().await? {
        let _live = rt::live(); // shutdown waits (up to 4 s) for the job in hand
        if let Err(e) = handle(job).await {
            // The database was gone for a moment. The lease runs out, and then the job runs again.
            log::event("error", "job not settled", &[("error", F::S(&e.to_string()))]);
        }
    }
    Ok(())
}

/// In the app's `serve`: one connection listens both for live updates and for jobs.
async fn start(url: &str, heard: Rc<Topic>) -> Result<jobs::Worker, Error> {
    let mut listener = Listener::connect(url, "changes").await?;
    // The lease must outlast the slowest job: after it the job is handed out again.
    let worker = listener.worker(Duration::from_secs(60)).await?;
    // The worker hears of jobs only while the listener runs.
    rt::spawn(listener.run(heard));
    Ok(worker)
}
// The app then does: rt::spawn(async move { if let Err(e) = work(worker).await { /* log */ } })

async fn count(sql: &'static str) -> Result<i64, Error> {
    let mut n = 0;
    pg::get().await?.query(sql, &[], |mut row| n = row.int8().ok().flatten().unwrap_or_default()).await?;
    Ok(n)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        schema.connect().await?.batch(&format!("{}{TABLES}", jobs::SCHEMA)).await?;
        pg::configure(schema.url().to_owned().leak(), 2);
        let mut worker = start(schema.url(), Rc::default()).await?;

        sign_up("ada@example.org").await?;
        assert!(sign_up("ada@example.org").await.is_err()); // and no second job
        handle(worker.next().await?.unwrap()).await?;
        assert_eq!(count("SELECT count(*) FROM _mote_jobs").await?, 0);

        sign_up("bob@example.invalid").await?;
        handle(worker.next().await?.unwrap()).await?;
        assert_eq!(count("SELECT count(*) FROM _mote_jobs WHERE attempts = 1 AND run_at > now()").await?, 1);
        Ok(())
    });
    // `work` is `handle` in a loop that ends at shutdown.
    let _ = work;
}
