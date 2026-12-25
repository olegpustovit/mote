//! A signed webhook that is taken once, delivered by a job, and shown to the user with its state.
use mote::{
    client, conf,
    http::{Body, Ctx, Reply, Req},
    json::{self, Val},
    log::{self, F},
    rt,
};
use mote_pg::{self as pg, Error, Param, jobs};
use std::{sync::OnceLock, time::Duration};

const MIGRATIONS: &[(i64, &str)] = &[
    (1, jobs::SCHEMA), // copied into the app's own migration files, this is the text to copy
    (2, "CREATE TABLE events (
            id text PRIMARY KEY,
            body bytea NOT NULL,
            job bigint UNIQUE,
            attempts int NOT NULL DEFAULT 0,
            error text,
            received_at timestamptz NOT NULL DEFAULT now())"),
];
/// Automatic attempts, the first one included: the waits between them are 1, 2, 4 and 8 seconds.
const ATTEMPTS: i32 = 5;

struct Hooks {
    /// Shared with the sender.
    secret: conf::Secret,
    /// Where events are delivered: `host:port`.
    host: &'static str,
    port: u16,
}
static HOOKS: OnceLock<Hooks> = OnceLock::new();

fn text(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(body.as_bytes()) }
}

fn internal(e: Error) -> Reply {
    log::event("error", "request failed", &[("error", F::S(&e.to_string()))]);
    text(500, "something went wrong")
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match (r.method, r.path) {
        ("POST", "/hooks/events") => receive(r).await,
        // These two are for the signed-in user: check the session and `same_origin` first.
        ("GET", "/api/events") => list(c).await,
        ("POST", path) => match path.strip_prefix("/api/events/").and_then(|p| p.strip_suffix("/retry")) {
            Some(id) => retry(id).await,
            None => text(404, "not found"),
        },
        _ => text(404, "not found"),
    }
}

/// `x-signature: sha256=<hex of HMAC-SHA-256(secret, body)>`, over the bytes exactly as they came.
fn signed(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(given) = header.and_then(|h| h.strip_prefix("sha256=")) else { return false };
    let expected: String = pg::hmac_sha256(secret.as_bytes(), body).iter().map(|b| format!("{b:02x}")).collect();
    // Every byte is compared, so the time taken does not say where a forgery went wrong.
    given.len() == expected.len() && std::hint::black_box(given.bytes().zip(expected.bytes()).fold(0, |d, (a, b)| d | (a ^ b))) == 0
}

/// The sender's ID, from the signed body: one in a header could be changed by whoever saw a delivery.
fn event_id(body: &[u8]) -> Option<String> {
    let mut id = None;
    json::object(body, |key, value| match (key, value) {
        ("id", Val::Str(s)) if id.is_none() => {
            id = Some(s.into_owned());
            true
        }
        ("id", _) => false,
        _ => true,
    })?;
    id.filter(|id| !id.is_empty() && id.len() <= 200 && !id.contains('\0'))
}

async fn receive(r: &Req<'_>) -> Reply {
    let hooks = HOOKS.get().expect("set at startup");
    if !signed(hooks.secret.expose(), r.body, r.header("x-signature")) {
        return text(401, "bad signature");
    }
    let Some(id) = event_id(r.body) else { return text(400, "no event id") };
    match store(&id, r.body).await {
        Ok(()) => text(202, "accepted"), // only after the commit
        Err(e) => internal(e),
    }
}

/// The event and its delivery commit together, once for each ID. A sender that repeats itself gets
/// 202 again and nothing happens twice.
async fn store(id: &str, body: &[u8]) -> Result<(), Error> {
    let mut db = pg::get().await?;
    let mut tx = db.transaction().await?;
    let sql = "INSERT INTO events (id, body) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING RETURNING id";
    if tx.query(sql, &[Param::Text(id), Param::Bytea(body)], |_| {}).await? == 1 {
        let mut payload = b"{\"event\":".to_vec(); // jsonb, for whoever reads the queue
        json::str(&mut payload, id.as_bytes());
        payload.push(b'}');
        let job = jobs::enqueue(&mut tx, &String::from_utf8_lossy(&payload), None, ATTEMPTS).await?;
        tx.query("UPDATE events SET job = $2 WHERE id = $1", &[Param::Text(id), Param::Int8(job)], |_| {}).await?;
    }
    tx.commit().await
}

/// Sends the stored bytes on, unchanged. A job can run twice: the receiver gets the ID to notice.
async fn deliver(body: &[u8]) -> Result<(), String> {
    let hooks = HOOKS.get().expect("set at startup");
    let mut request = format!(
        "POST /events HTTP/1.1\r\nhost: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        hooks.host,
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    let call = async { client::send(client::dial(hooks.host, hooks.port).await?, &request).await };
    // Well below the lease of the job, or a slow receiver would get it twice.
    match rt::timeout(Duration::from_secs(60), call).await.flatten() {
        Ok(response) if (200..300).contains(&response.status) => Ok(()),
        Ok(response) => Err(format!("the receiver answered {}", response.status)),
        Err(e) => Err(format!("the receiver was not reached: {e}")),
    }
}

/// One attempt: deliver, write down how it went, then settle the job.
async fn handle(job: jobs::Job) -> Result<(), Error> {
    let mut body = Vec::new();
    let sql = "SELECT body FROM events WHERE job = $1";
    pg::get().await?.query(sql, &[Param::Int8(job.id)], |mut row| body = row.bytea().ok().flatten().unwrap_or_default().to_vec()).await?;
    let outcome = deliver(&body).await; // no database connection is held meanwhile
    let mut db = pg::get().await?;
    let why = outcome.as_ref().err().map_or(Param::Null, |why| Param::Text(why));
    db.query("UPDATE events SET attempts = $2, error = $3 WHERE job = $1", &[Param::Int8(job.id), Param::Int4(job.attempt()), why], |_| {}).await?;
    match outcome {
        Ok(()) => job.complete(&mut db).await?, // the job's row is deleted
        Err(_) => job.fail(&mut db).await?,     // it runs again, or stays as failed
    };
    Ok(())
}

/// Spawn once at startup, with `jobs::Worker::connect(database_url, Duration::from_secs(300))`.
/// The lease must outlast the slowest attempt.
async fn work(mut worker: jobs::Worker) -> Result<(), Error> {
    while let Some(job) = worker.next().await? {
        let _live = rt::live(); // shutdown waits for the attempt in hand
        if let Err(e) = handle(job).await {
            // The database was gone for a moment. The lease runs out, and then the job runs again.
            log::event("error", "job not settled", &[("error", F::S(&e.to_string()))]);
        }
    }
    Ok(())
}

/// The state of every event, read from the queue itself: a worker that died shows as it is.
const LIST: &str = "SELECT e.id,
    CASE WHEN j.id IS NULL THEN 'delivered' WHEN j.failed_at IS NOT NULL THEN 'failed'
         WHEN j.leased THEN 'sending' WHEN j.attempts > 0 THEN 'retrying' ELSE 'waiting' END,
    coalesce(j.attempts, e.attempts), e.error
    FROM events e LEFT JOIN _mote_jobs j ON j.id = e.job ORDER BY e.received_at DESC, e.id LIMIT 50";

async fn list(c: &mut Ctx) -> Reply {
    let out = &mut c.out;
    out.push(b'[');
    let found = async {
        pg::get()
            .await?
            .query(LIST, &[], |mut row| {
                let (Ok(Some(id)), Ok(Some(state)), Ok(Some(attempts)), Ok(error)) = (row.text(), row.text(), row.int4(), row.text()) else { return };
                if out.len() > 1 {
                    out.push(b',');
                }
                out.extend_from_slice(b"{\"id\":");
                json::str(out, id.as_bytes());
                out.extend_from_slice(b",\"state\":");
                json::str(out, state.as_bytes());
                out.extend_from_slice(b",\"attempts\":");
                json::num(out, attempts.into(), 1);
                out.extend_from_slice(b",\"error\":");
                match error {
                    Some(error) => json::str(out, error.as_bytes()),
                    None => out.extend_from_slice(b"null"),
                }
                out.push(b'}');
            })
            .await
    }
    .await;
    out.push(b']');
    match found {
        Ok(_) => Reply { status: 200, ctype: "application/json", extra: "", body: Body::Out },
        Err(e) => internal(e),
    }
}

/// One more attempt for a delivery that failed for good.
async fn retry(id: &str) -> Reply {
    let again = async {
        let mut db = pg::get().await?;
        let mut job = None;
        db.query("SELECT job FROM events WHERE id = $1", &[Param::Text(id)], |mut row| job = row.int8().ok().flatten()).await?;
        match job {
            Some(job) => jobs::retry(&mut db, job, 1).await,
            None => Ok(false),
        }
    }
    .await;
    match again {
        Ok(true) => text(202, "queued"),
        Ok(false) => text(409, "not a failed delivery"),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use mote::{
        client::Wire,
        http,
        rt::Io,
    };
    use std::cell::Cell;

    thread_local!(static RECEIVER_UP: Cell<bool> = Cell::default());

    async fn receiver(r: &Req<'_>, _: &mut Ctx) -> Reply {
        assert_eq!(r.body, BODY.as_bytes(), "the bytes arrive as they were sent");
        if RECEIVER_UP.get() { text(200, "") } else { text(503, "") }
    }

    const BODY: &str = r#"{"id":"evt_1",  "amount": 5}"#;

    async fn connect(port: u16) -> Io {
        loop {
            match client::dial("127.0.0.1", port).await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                io => return io.unwrap(),
            }
        }
    }

    /// The status and the whole reply.
    async fn send(port: u16, line: &str, headers: &str, body: &str) -> (u16, String) {
        let mut io = connect(port).await;
        let request = format!("{line} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n{headers}\r\n{body}", body.len());
        Wire::write(&mut io, request.as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        while io.read(&mut reply, 2).await.unwrap() > 0 {}
        let reply = String::from_utf8(reply).unwrap();
        (reply[9..12].parse().unwrap(), reply)
    }

    async fn run_at_once(sql: &'static str) -> bool {
        let mut yes = false;
        pg::get().await.unwrap().query(sql, &[], |mut row| yes = row.bool().unwrap() == Some(true)).await.unwrap();
        yes
    }

    #[test]
    fn example() {
        pg::test::run(async |schema| {
            let free = || std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port());
            let (port, receiver_port) = (free()?, free()?);
            let env = [("APP_HOOK_SECRET", "shared".to_owned())];
            let secret = conf::load_from("APP_", &|name| env.iter().find(|e| e.0 == name).map(|e| e.1.clone().into()), |env| env.secret("HOOK_SECRET")).unwrap();
            let _ = HOOKS.set(Hooks { secret, host: "127.0.0.1", port: receiver_port });
            pg::configure(schema.url().to_owned().leak(), 2);
            pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
            let mut worker = jobs::Worker::connect(schema.url(), Duration::from_secs(300)).await?;
            let serve: &'static str = format!("127.0.0.1:{port}").leak();
            rt::spawn(async move { http::serve(serve, &route).await.unwrap() });
            let serve: &'static str = format!("127.0.0.1:{receiver_port}").leak();
            rt::spawn(async move { http::serve(serve, &receiver).await.unwrap() });

            let signature: String = pg::hmac_sha256(b"shared", BODY.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
            let signature = format!("x-signature: sha256={signature}\r\n");
            assert_eq!(send(port, "POST /hooks/events", "", BODY).await.0, 401);
            assert_eq!(send(port, "POST /hooks/events", &signature, &BODY.replace('5', "500")).await.0, 401);
            for _ in 0..2 {
                assert_eq!(send(port, "POST /hooks/events", &signature, BODY).await.0, 202);
            }

            // The receiver is down: the first retry comes after about a second.
            handle(worker.next().await?.unwrap()).await?;
            assert!(run_at_once("SELECT run_at > now() AND run_at <= now() + interval '1 second' FROM _mote_jobs").await);
            let (_, events) = send(port, "GET /api/events", "", "").await;
            assert!(events.ends_with(r#"[{"id":"evt_1","state":"retrying","attempts":1,"error":"the receiver answered 503"}]"#), "{events}");
            assert_eq!(send(port, "POST /api/events/evt_1/retry", "", "").await.0, 409, "it has not failed for good");

            // Skip the waits of the other attempts.
            for _ in 1..ATTEMPTS {
                run_at_once("UPDATE _mote_jobs SET run_at = now() RETURNING true").await;
                handle(worker.next().await?.unwrap()).await?;
            }
            assert!(send(port, "GET /api/events", "", "").await.1.contains(r#""state":"failed","attempts":5"#));

            RECEIVER_UP.set(true);
            assert_eq!(send(port, "POST /api/events/evt_1/retry", "", "").await.0, 202);
            handle(worker.next().await?.unwrap()).await?;
            assert!(send(port, "GET /api/events", "", "").await.1.ends_with(r#"[{"id":"evt_1","state":"delivered","attempts":6,"error":null}]"#));
            Ok(())
        });
        let _ = work; // `handle` in a loop that ends at shutdown
    }
}
