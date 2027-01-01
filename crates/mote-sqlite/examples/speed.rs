//! Calls per second, memory and threads: cargo run --release -p mote-sqlite --example speed [folder]
use mote::rt;
use mote_sqlite::{Db, Error, Options, migrate, rusqlite::Connection};
use std::{cell::Cell, fs, path::PathBuf, rc::Rc, time::{Duration, Instant}};

fn say(what: &str) {
    let dirty: String = fs::read_to_string("/proc/self/smaps_rollup").unwrap().lines().filter(|l| l.starts_with("Private_Dirty")).map(|l| l[14..].trim().to_owned()).collect();
    println!("{what:<28} dirty {dirty}, {} threads", fs::read_dir("/proc/self/task").unwrap().count());
}
fn one(c: &mut Connection, id: i64) -> Result<String, Error> { Ok(c.prepare_cached("SELECT title FROM t WHERE id = ?1")?.query_row([id], |r| r.get(0))?) }
fn put(c: &mut Connection, n: i64) -> Result<(), Error> { c.prepare_cached("UPDATE t SET n = n + 1 WHERE id = ?1")?.execute([n])?; Ok(()) }

async fn measure(what: &str, clients: usize, db: &Db, write: bool) {
    let (done, left) = (Rc::new(Cell::new(0u64)), Rc::new(Cell::new(clients)));
    let (start, end) = (Instant::now(), Duration::from_secs(2));
    for client in 0..clients {
        let (db, done, left) = (db.clone(), done.clone(), left.clone());
        rt::spawn(async move {
            let mut n = client as i64;
            while start.elapsed() < end {
                n = n * 31 % 9973 + 1;
                if write { db.write(move |c| put(c, n)).await.unwrap() } else { db.read(move |c| one(c, n)).await.map(drop).unwrap() }
                done.set(done.get() + 1);
            }
            left.set(left.get() - 1);
        });
    }
    while left.get() > 0 { rt::sleep(Duration::from_millis(5)).await }
    let each = start.elapsed().as_secs_f64() * 1e6 / done.get() as f64;
    println!("{what:<28} {:>7.0} a second, {each:.1} us each", 1e6 / each);
}

fn main() {
    let dir = std::env::args().nth(1).map_or_else(std::env::temp_dir, PathBuf::from).join(format!("mote-sqlite-speed-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.db");
    say("started");
    rt::run(async move {
        let db = Db::open(&file, Options::default(), |c| {
            migrate(c, &[(1, "CREATE TABLE t(id INTEGER PRIMARY KEY, n INTEGER NOT NULL, title TEXT NOT NULL) STRICT;
                WITH RECURSIVE k(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM k WHERE n < 10000) INSERT INTO t SELECT n, 0, 'title number ' || n FROM k")]).map(drop)
        }).unwrap();
        say("open");
        let start = Instant::now();
        for n in 1..=20_000 { db.read(move |c| one(c, n % 9973 + 1)).await.unwrap(); }
        println!("{:<28} {:.1} us", "one read at a time", start.elapsed().as_secs_f64() * 1e6 / 20_000.0);
        let start = Instant::now();
        for _ in 0..200 { db.read(|c| Ok::<i64, Error>(c.prepare_cached("SELECT count(*) FROM t WHERE title LIKE '%99%'")?.query_row([], |r| r.get(0))?)).await.unwrap(); }
        println!("{:<28} {:.0} us", "scan of 10,000 rows", start.elapsed().as_secs_f64() * 1e6 / 200.0);
        measure("32 readers", 32, &db, false).await;
        measure("1 writer", 1, &db, true).await;
        measure("32 writers", 32, &db, true).await;
        say("after load");
        rt::sleep(Duration::from_secs(6)).await;
        say("6 s idle");
        rt::stop();
    }).unwrap();
    fs::remove_dir_all(dir).unwrap();
}
