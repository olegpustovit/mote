//! What a transaction costs one statement at a time and piped: the median of N in microseconds.
//! `round_trips URL [N]`. Reads only, so that the disk does not count.
use mote::rt;
use mote_pg::{Error, Param, Pg};
use std::time::Instant;

const SQL: [&str; 8] = ["SELECT 1 + $1", "SELECT 2 + $1", "SELECT 3 + $1", "SELECT 4 + $1", "SELECT 5 + $1", "SELECT 6 + $1", "SELECT 7 + $1", "SELECT 8 + $1"];
async fn one(pg: &mut Pg, n: usize) -> Result<(), Error> {
    let mut tx = pg.transaction().await?;
    for sql in &SQL[..n] { tx.query(sql, &[Param::Int4(1)], |_| {}).await?; }
    tx.commit().await
}
async fn piped(pg: &mut Pg, n: usize) -> Result<(), Error> {
    let mut tx = pg.transaction().await?;
    let mut p = tx.pipe()?;
    for sql in &SQL[..n / 2] { p.query(sql, &[Param::Int4(1)])?; }
    p.run(|_, _| {}).await?;
    tx.commit_with(|p| { for sql in &SQL[n / 2..n] { p.query(sql, &[Param::Int4(1)])?; } Ok(()) }).await
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let times: usize = args.get(2).map_or(5000, |n| n.parse().expect("a number"));
    rt::run(async move {
        let mut pg = Pg::connect(&args[1]).await.unwrap();
        for n in [1, 2, 8] {
            for way in [false, true] {
                if way && n == 1 { continue }
                let mut all = Vec::with_capacity(times);
                for _ in 0..times {
                    let t = Instant::now();
                    if way { piped(&mut pg, n).await.unwrap() } else { one(&mut pg, n).await.unwrap() }
                    all.push(t.elapsed().as_nanos() as u64 / 100);
                }
                all.sort_unstable();
                println!("{n} statements {}: {}.{} us", if way { "piped" } else { "one by one" }, all[times / 2] / 10, all[times / 2] % 10);
            }
        }
        std::process::exit(0)
    }).unwrap();
}
