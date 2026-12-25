//! What a new PostgreSQL connection costs.
//!
//!     connect_cost URL time            latency of a query on a kept and on a new connection
//!     connect_cost URL hold N KIND     keeps N connections open and prints their server PIDs;
//!                                      KIND is listen, once or busy
use mote::rt;
use mote_pg::{Error, Param, Pg};
use std::time::{Duration, Instant};

const SQL: &str = "SELECT id, title FROM connect_cost WHERE id <= $1 ORDER BY id DESC LIMIT 20";
const KEPT: usize = 4000;
const NEW: usize = 500;

async fn query(db: &mut Pg) -> Result<(), Error> {
    let mut bytes = 0;
    db.query(SQL, &[Param::Int8(1000)], |mut row| {
        let _ = row.int8();
        bytes += row.col().map_or(0, <[u8]>::len);
    })
    .await?;
    assert!(bytes > 0, "no rows");
    Ok(())
}

/// Percentiles in microseconds.
fn line(label: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |p: usize| times[(times.len() - 1) * p / 100].as_secs_f64() * 1e6;
    println!("{label:<34} n={:<5} p50 {:>8.0} us   p90 {:>8.0} us   p99 {:>8.0} us", times.len(), at(50), at(90), at(99));
}

async fn time(url: &str) -> Result<(), Error> {
    let mut db = Pg::connect(url).await?;
    db.batch(
        "CREATE TABLE IF NOT EXISTS connect_cost (id bigint PRIMARY KEY, title text NOT NULL);
         INSERT INTO connect_cost SELECT i, 'item number ' || i FROM generate_series(1, 1000) i ON CONFLICT DO NOTHING",
    )
    .await?;
    query(&mut db).await?;
    let mut kept = Vec::with_capacity(KEPT);
    for _ in 0..KEPT {
        let at = Instant::now();
        query(&mut db).await?;
        kept.push(at.elapsed());
    }
    let (mut whole, mut connect, mut first) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..NEW {
        let at = Instant::now();
        let mut new = Pg::connect(url).await?;
        let connected = at.elapsed();
        query(&mut new).await?;
        whole.push(at.elapsed());
        connect.push(connected);
        first.push(at.elapsed() - connected);
        drop(new);
        // The server's process exits meanwhile, as it would between a person's requests.
        rt::sleep(Duration::from_millis(5)).await;
    }
    line("query on a kept connection", kept);
    line("new connection and query", whole);
    line("  of which connect and SCRAM", connect);
    line("  of which first prepare and query", first);
    Ok(())
}

async fn hold(url: &str, count: usize, kind: &str) -> Result<(), Error> {
    let mut kept = Vec::new();
    let mut pids = Vec::new();
    for _ in 0..count {
        let mut db = Pg::connect(url).await?;
        let mut pid = 0;
        db.query("SELECT pg_catalog.pg_backend_pid()", &[], |mut row| pid = row.int4().ok().flatten().unwrap_or(0)).await?;
        match kind {
            "listen" => {
                db.batch("LISTEN changes").await?;
            }
            "once" => query(&mut db).await?,
            _ => {
                for _ in 0..200 {
                    query(&mut db).await?;
                }
            }
        }
        pids.push(pid.to_string());
        kept.push(db);
    }
    println!("{}", pids.join(" "));
    // Until killed.
    rt::sleep(Duration::from_secs(600)).await;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    rt::run(async move {
        let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [url, "time"] => time(url).await,
            [url, "hold", count, kind] => hold(url, count.parse().expect("a number"), kind).await,
            _ => {
                eprintln!("usage: connect_cost URL time | URL hold N listen|once|busy");
                std::process::exit(2);
            }
        };
        if let Err(e) = done {
            eprintln!("connect_cost: {e}");
            std::process::exit(1);
        }
        std::process::exit(0);
    })
    .expect("start the runtime");
}
