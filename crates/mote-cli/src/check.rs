//! `mote check`: format, clippy, `sql --check`, tests, then the budgets in mote.toml.
//!
//! ```toml
//! read_path = "/api/items"  # a GET that reads the database
//! idle_memory_kb = 512      # memory the release binary has written and holds once quiet
//! allocs_per_read = 0       # heap allocations per request to read_path
//! binary_kb = 1200          # static release binary, UI included (new React starter)
//! rebuild_ms = 1000         # dev build after touching src/main.rs
//! ```
//!
//! A budget that is left out is not measured.
use crate::{Result, build, dev::link::Linker, pg, project, sql, test};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::{Duration, Instant},
};

const READS: u64 = 100;

pub fn run(args: &[String]) -> Result {
    let mut marks = vec!["--check".to_owned()];
    match args {
        [] => {}
        // For `mote sql`: which commit is deployed, so that its migrations are not held against it.
        [option, _] if option == "--previous" => marks.extend_from_slice(args),
        _ => return Err("usage: mote check [--previous <commit that is deployed>]".into()),
    }
    let project = project::Project::find()?;
    std::env::set_current_dir(&project.root).map_err(|e| e.to_string())?;
    let database = project.database_url()?;
    pg::ensure_database(&database)?;

    step("format");
    project::exec(project.cargo().args(["fmt", "--check"]))?;
    step("clippy");
    // The app's clippy.toml says what a large future is. Without one it is 16 KB.
    project::exec(project.cargo().args(["clippy", "-q", "--all-targets", "--", "-W", "clippy::large_futures", "-D", "warnings"]))?;
    step("sql");
    sql::run(&marks)?;
    step("tests");
    if test::run(&[]) != 0 {
        return Err("tests failed".into());
    }
    step("budgets");
    budgets(&project, &database)
}

fn step(name: &str) {
    eprintln!("== {name}");
}

struct Measure {
    name: &'static str,
    unit: &'static str,
    value: u64,
    limit: u64,
}

fn budgets(project: &project::Project, database: &str) -> Result {
    let idle = project.budget("idle_memory_kb")?;
    let allocs = project.budget("allocs_per_read")?;
    let binary = project.budget("binary_kb")?;
    let rebuild = project.budget("rebuild_ms")?;
    let read_path = project.get("read_path");
    let launch = project.check_launch()?;
    let mut measured = Vec::new();

    if idle.is_some() || binary.is_some() {
        let path = build::build(project, std::env::consts::ARCH, build::Toolchain::Either, build::Profile::Release, &[])?;
        if let Some(limit) = binary {
            let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
            measured.push(Measure { name: "binary_kb", unit: "KB", value: size.div_ceil(1024), limit });
        }
        if let Some(limit) = idle {
            let value = idle_memory(&path, &project.target_dir().join("mote-check.log"), database, read_path, limit, &launch)?;
            measured.push(Measure { name: "idle_memory_kb", unit: "KB", value, limit });
        }
    }
    if let Some(limit) = allocs {
        let path = read_path.ok_or("allocs_per_read needs read_path in mote.toml")?;
        let value = allocations(project, database, path, &launch)?;
        measured.push(Measure { name: "allocs_per_read", unit: "", value, limit });
    }
    if let Some(limit) = rebuild {
        measured.push(Measure { name: "rebuild_ms", unit: "ms", value: rebuild_time(project, database, &launch)?, limit });
    }

    let mut over = Vec::new();
    for m in &measured {
        let verdict = if m.value > m.limit { "OVER BUDGET" } else { "ok" };
        println!("{:<16} {:>6} {:<2}  budget {:>6}  {verdict}", m.name, m.value, m.unit, m.limit);
        if m.value > m.limit {
            over.push(format!("{} is {} {} and the budget is {}", m.name, m.value, m.unit, m.limit));
        }
    }
    if over.is_empty() { Ok(()) } else { Err(format!("over budget: {}", over.join("; "))) }
}

/// Serves some traffic, then watches until the process is as small as its budget or 12 s have passed
/// (spare buffers go after one quiet second, database connections after five to ten).
///
/// Counts the anonymous pages: stacks, heap and written data. Private_Dirty would add every page of the
/// binary that has not reached a disk, which on a RAM disk such as /tmp is all of it, about 800 KB.
fn idle_memory(binary: &Path, log: &Path, database: &str, read_path: Option<&str>, limit: u64, launch: &project::CheckLaunch<'_>) -> Result<u64> {
    let server = Server::start(binary, database, log, launch)?;
    let mut client = server.connect()?;
    for path in ["/healthz", "/", read_path.unwrap_or("/healthz")] {
        for _ in 0..20 {
            client.get(path)?;
        }
    }
    drop(client);
    let started = Instant::now();
    let rollup = format!("/proc/{}/smaps_rollup", server.child.id());
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let text = project::read(Path::new(&rollup))?;
        let line = text.lines().find_map(|l| l.strip_prefix("Anonymous:"));
        let kb: u64 = line.and_then(|l| l.trim().strip_suffix(" kB")).and_then(|v| v.trim().parse().ok()).ok_or("cannot read smaps_rollup")?;
        let elapsed = started.elapsed();
        if (kb <= limit && elapsed >= Duration::from_secs(2)) || elapsed >= Duration::from_secs(12) {
            return Ok(kb);
        }
    }
}

/// Needs the app's `count` feature: a counting allocator and `GET /debug/allocs`. A debug build never
/// allocates less than a release build, and has its own target directory so nothing else rebuilds.
fn allocations(project: &project::Project, database: &str, read_path: &str, launch: &project::CheckLaunch<'_>) -> Result<u64> {
    let target = project.target_dir().join("mote-count");
    project::exec(project.cargo().args(["build", "-q", "--features", "count", "--target-dir"]).arg(&target))?;
    let server = Server::start(&target.join("debug").join(project.name()?), database, &target.join("app.log"), launch)?;
    let mut client = server.connect()?;
    sample_allocations(|path| client.get(path), read_path, std::thread::sleep)
}

fn sample_allocations(mut get: impl FnMut(&str) -> Result<String>, read_path: &str, settle: impl FnOnce(Duration)) -> Result<u64> {
    for _ in 0..200 {
        get(read_path)?;
    }
    // Let startup jobs and idle runtime bookkeeping finish before sampling the process-wide counter.
    settle(Duration::from_millis(100));
    let count = |get: &mut dyn FnMut(&str) -> Result<String>| -> Result<u64> {
        get("/debug/allocs")?.trim().parse().map_err(|_| "GET /debug/allocs did not return a number".into())
    };
    // Asking costs allocations too: measure that and take it off.
    count(&mut get)?;
    let (a, b) = (count(&mut get)?, count(&mut get)?);
    for _ in 0..READS {
        get(read_path)?;
    }
    let c = count(&mut get)?;
    // Rounded up: one allocation in the whole run must not read as zero.
    Ok((c - b).saturating_sub(b - a).div_ceil(READS))
}

/// The best of three, so a busy machine does not fail the check.
fn rebuild_time(project: &project::Project, database: &str, launch: &project::CheckLaunch<'_>) -> Result<u64> {
    let linker = Linker::find(&project.root).zip(std::env::current_exe().ok());
    let name = project.name()?;
    let build = |fast| {
        let mut cargo = project.cargo();
        cargo.args(["build", "-q"]);
        if fast && let Some((linker, mote)) = &linker { linker.configure(&mut cargo, mote, name, false); }
        project::exec(&mut cargo)
    };
    build(false)?;
    let source = project.root.join("src/main.rs");
    let (mut stock, mut fast) = (u64::MAX, u64::MAX);
    for i in 0..3 {
        let mut pair = [(false, &mut stock), (true, &mut fast)];
        if linker.is_some() && i % 2 == 1 { pair.reverse(); }
        for (fast, best) in pair {
            if fast && linker.is_none() { continue }
            let touched = std::fs::File::options().write(true).open(&source).and_then(|f| f.set_modified(std::time::SystemTime::now()));
            touched.map_err(|e| format!("{}: {e}", source.display()))?;
            let started = Instant::now();
            build(fast)?;
            *best = (*best).min(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        }
    }
    let best = if linker.is_some() {
        println!("dev rebuild: stock {stock} ms; lld (with fallback) {fast} ms");
        fast
    } else { stock };
    if !launch.is_empty() {
        // Check the rebuilt binary with the same options, outside the rebuild timer.
        let target = project.target_dir();
        let server = Server::start(&target.join("debug").join(project.name()?), database, &target.join("mote-rebuild.log"), launch)?;
        server.connect()?.get("/healthz")?;
    }
    Ok(best)
}

struct Server {
    child: Child,
    at: SocketAddr,
    log: PathBuf,
}

impl Server {
    fn start(binary: &Path, database: &str, log: &Path, launch: &project::CheckLaunch<'_>) -> Result<Self> {
        let file = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
        let at = mote::test::address();
        let child = launch.command(binary, database, at)
            .stdout(Stdio::null())
            .stderr(file)
            .spawn()
            .map_err(|e| format!("{}: {e}", binary.display()))?;
        Ok(Self { child, at, log: log.to_owned() })
    }

    fn connect(&self) -> Result<Client> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match TcpStream::connect(self.at) {
                Ok(stream) => {
                    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
                    return Ok(Client { stream });
                }
                Err(e) if Instant::now() >= until => return Err(format!("the app did not start listening ({e}): see {}", self.log.display())),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A keep-alive connection that reads replies with a content-length.
struct Client {
    stream: TcpStream,
}

impl Client {
    fn get(&mut self, path: &str) -> Result<String> {
        let lost = |e: std::io::Error| format!("GET {path}: {e}");
        let request = format!("GET {path} HTTP/1.1\r\nhost: localhost\r\naccept-encoding: br\r\n\r\n");
        self.stream.write_all(request.as_bytes()).map_err(lost)?;
        let (mut reply, mut chunk) = (Vec::new(), [0; 4096]);
        loop {
            let n = self.stream.read(&mut chunk).map_err(lost)?;
            if n == 0 {
                return Err(format!("GET {path}: the app closed the connection"));
            }
            reply.extend_from_slice(&chunk[..n]);
            let Some(end) = reply.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
            let head = String::from_utf8_lossy(&reply[..end]).to_ascii_lowercase();
            let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok());
            let length = length.ok_or_else(|| format!("GET {path}: no content-length"))?;
            if reply.len() < end + 4 + length {
                continue;
            }
            let body = String::from_utf8_lossy(&reply[end + 4..]).into_owned();
            return if head.split(' ').nth(1) == Some("200") { Ok(body) } else { Err(format!("GET {path}: {}", head.lines().next().unwrap_or(""))) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn probe(startup_after_warmup: bool, allocating_read: bool) -> u64 {
        let reads = Cell::new(0);
        let samples = Cell::new(0);
        let allocs = Cell::new(0);
        let settled = Cell::new(false);
        let result = sample_allocations(|path| {
            if path == "/debug/allocs" {
                samples.set(samples.get() + 1);
                allocs.set(allocs.get() + 2); // The counter endpoint allocates, too.
                return Ok(allocs.get().to_string());
            }
            assert_eq!(path, "/items");
            reads.set(reads.get() + 1);
            if allocating_read && reads.get() == 201 { allocs.set(allocs.get() + 1); }
            if startup_after_warmup && reads.get() == 201 && !settled.get() {
                allocs.set(allocs.get() + 4);
            }
            Ok(String::new())
        }, "/items", |wait| {
            assert_eq!((reads.get(), samples.get()), (200, 0));
            assert_eq!(wait, Duration::from_millis(100));
            if startup_after_warmup { allocs.set(allocs.get() + 4); }
            settled.set(true);
        }).unwrap();
        assert_eq!((reads.get(), samples.get()), (300, 4));
        result
    }

    #[test]
    fn late_startup_job_does_not_count_as_read_allocations() {
        assert_eq!(probe(true, false), 0);
    }

    #[test]
    fn one_read_allocation_still_exceeds_a_zero_budget() {
        assert_eq!(probe(true, true), 1);
    }
}
