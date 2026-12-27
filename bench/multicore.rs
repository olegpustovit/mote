//! A small server for exercising the runtime's process-wide limits with bench/limits.py.
use mote::{http::{self, Body, Ctx, Reply, Req}, memory, rt, upload};
use mote_auth::{Config, Provider};
use mote_pg as pg;
use std::{sync::{LazyLock, Mutex}, time::{Duration, Instant}};

static PROVIDER: LazyLock<Provider> = LazyLock::new(|| Provider::new(Config {
    issuer: std::env::var("APP_TEST_ISSUER").expect("test issuer"),
    redirect_uri: "https://app.example/auth/callback".into(),
    client_id: "mote-test".into(), client_secret: None,
}).expect("provider"));
static TRACE: LazyLock<bool> = LazyLock::new(|| std::env::var_os("APP_TRACE_LOOPS").is_some());
thread_local!(static TID: String = std::fs::read_link("/proc/thread-self").unwrap().file_name().unwrap().to_string_lossy().into_owned());
static ALLOWED: Mutex<usize> = Mutex::new(0);
static WAITING: Mutex<usize> = Mutex::new(0);

fn rate() -> u16 {
    let mut count = ALLOWED.lock().unwrap();
    if *count == 8 { return 429 }
    *count += 1;
    200
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    use std::io::Write;
    let mut status = 200;
    if *TRACE { TID.with(|tid| c.header("x-loop-tid", tid)); }
    match r.path {
        "/auth/login" => match PROVIDER.begin().await {
            Ok(begin) => {
                c.header("set-cookie", &begin.cookie);
                c.header("location", &begin.location);
                status = 302;
            }
            Err(e) => { eprintln!("{e}"); status = 500; }
        },
        "/auth/callback" => match PROVIDER.finish(r.query, r.header("cookie")).await {
            Ok(_) => status = 200,
            Err(_) => status = 403,
        },
        "/limit" => status = rate(),
        "/query" => {
            let query = async { pg::get().await?.query("select 1", &[], |_| {}).await };
            if query.await.is_err() { status = 500 }
        }
        "/pipeline" => {
            c.out.extend_from_slice(r.query.as_bytes());
            return Reply { status, ctype: "text/plain", extra: "", body: Body::Out };
        }
        "/waiting" => {
            write!(c.out, "{}", *WAITING.lock().unwrap()).unwrap();
            return Reply { status, ctype: "text/plain", extra: "", body: Body::Out };
        }
        "/drain" => {
            *WAITING.lock().unwrap() += 1;
            rt::sleep(Duration::from_secs(2)).await;
            *WAITING.lock().unwrap() -= 1;
        }
        "/slow" => {
            let out = c.stream_sized(13);
            let stream = async move {
                out.send(b"started\n").await?;
                let end = Instant::now() + Duration::from_millis(200);
                while Instant::now() < end { std::hint::spin_loop() }
                out.send(b"done\n").await
            };
            return Reply { status, ctype: "text/plain", extra: "", body: Body::Stream(Box::pin(stream)) };
        }
        "/busy" => {
            // Make the loop busy long enough to exercise growth under a batch of requests.
            let end = Instant::now() + Duration::from_millis(2);
            while Instant::now() < end { std::hint::spin_loop() }
        }
        "/upload" => loop {
            match c.upload.next().await {
                Ok(Some(_)) => {},
                Ok(None) => break,
                Err(e) => { status = upload::status(&e); break }
            }
        },
        _ => {},
    }
    write!(c.out, "{} {:?}", rt::running(), std::thread::current().id()).unwrap();
    Reply { status, ctype: "text/plain", extra: "", body: Body::Out }
}

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let at = args.next().expect("listen address");
    let uploads = args.next().as_deref() == Some("uploads");
    pg::loops(std::env::var("APP_LOOPS").ok().and_then(|n| n.parse().ok()).unwrap_or(1));
    memory::limit(2 << 20);
    if let Ok(url) = std::env::var("APP_DATABASE_URL") { pg::configure(url.leak(), 2) }
    let listener = std::net::TcpListener::bind(at)?;
    rt::run(async move {
        if uploads {
            let take = |r: &Req<'_>| if r.path == "/upload" { upload::Take::Stream(1 << 20) } else { upload::Take::Whole(1 << 20) };
            upload::serve_loops(listener, upload::Limits { at_once: 4, ..Default::default() }, take, &route).await.expect("serve uploads");
        } else {
            http::serve_loops(listener, http::Limits::default(), &route).await.expect("serve");
        }
    })
}
