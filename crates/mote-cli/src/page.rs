//! One Bun process per suite. The application supplies its fixture server.
use crate::{Result, dev, pg, project};
use mote_pg::test::Schema;
use std::{
    env, fs,
    net::TcpListener,
    path::Path,
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

fn limit(name: &str, default: usize) -> Result<usize> {
    let Ok(value) = env::var(name) else {
        return Ok(default);
    };
    value
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("{name} must be a positive integer"))
}

fn capacity(cores: usize, load: usize, available_mb: usize) -> usize {
    // Leave room for a renderer and a fixture server alongside each browser.
    (cores.saturating_sub(load) / 2)
        .min(available_mb.saturating_sub(512) / 768)
        .clamp(1, 4)
}

fn workers() -> usize {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let load = fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let load = load
        .split_whitespace()
        .next()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or_default()
        .ceil() as usize;
    let mem = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = mem
        .lines()
        .find_map(|l| {
            l.strip_prefix("MemAvailable:")?
                .split_whitespace()
                .next()?
                .parse::<usize>()
                .ok()
        })
        .unwrap_or(0);
    let bytes = |name| {
        fs::read_to_string(format!("/sys/fs/cgroup/memory.{name}"))
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()
    };
    let free = bytes("max")
        .zip(bytes("current"))
        .map_or(kb, |(max, used)| kb.min(max.saturating_sub(used) / 1024));
    capacity(cores, load, free / 1024)
}

pub fn run(args: &[String]) -> Result {
    if args.len() > 1 {
        return Err("usage: mote ui test [filter]".into());
    }
    let filter = args.first().map_or("", String::as_str);
    let app = project::Project::find()?;
    let ui = app.root.join("ui");
    let mut suites = Vec::new();
    for entry in fs::read_dir(ui.join("test")).map_err(|e| format!("ui/test: {e}"))? {
        let name = entry
            .map_err(|e| e.to_string())?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.ends_with(".mjs")
            && !matches!(name.as_str(), "lib.mjs" | "run-all.mjs")
            && !name.starts_with('_')
            && name.contains(filter)
        {
            suites.push(name);
        }
    }
    if suites.is_empty() {
        return Err("no page suites matched".into());
    }
    suites.sort();
    let count = suites.len().min(workers()).min(limit("MOTE_PAGE_JOBS", 4)?);
    let timeout = Duration::from_secs(limit("MOTE_PAGE_SECONDS", 180)? as u64);
    let logs = app
        .target_dir()
        .join(format!("page-{}", std::process::id()));
    fs::create_dir_all(app.target_dir()).map_err(|e| e.to_string())?;
    fs::create_dir(&logs).map_err(|e| e.to_string())?;
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let start = Instant::now();
    dev::handle_signals();
    thread::scope(|scope| {
        for _ in 0..count {
            scope.spawn(|| {
                while !dev::STOP.load(Relaxed) {
                    let Some(name) = suites.get(next.fetch_add(1, Relaxed)) else {
                        break;
                    };
                    let log = logs.join(name);
                    let now = Instant::now();
                    let result = case(&ui, name, &log, timeout);
                    let elapsed = now.elapsed().as_secs_f64();
                    match result {
                        Ok(()) => eprintln!("{elapsed:7.2}s {name}"),
                        Err(why) => {
                            failed.fetch_add(1, Relaxed);
                            eprintln!(
                                "{elapsed:7.2}s {name} FAIL {why}\n{}",
                                fs::read_to_string(&log).unwrap_or_default()
                            );
                        }
                    }
                }
            });
        }
    });
    let _ = fs::remove_dir_all(logs);
    eprintln!(
        "{} suites, {count} workers, {:.2}s total",
        suites.len(),
        start.elapsed().as_secs_f64()
    );
    if dev::STOP.load(Relaxed) {
        return Err("interrupted".into());
    }
    match failed.load(Relaxed) {
        0 => Ok(()),
        n => Err(format!("{n} failed")),
    }
}

fn case(ui: &Path, name: &str, log: &Path, timeout: Duration) -> Result {
    let file = fs::File::create(log).map_err(|e| e.to_string())?;
    let mut cmd = Command::new("bun");
    cmd.args(["-e", include_str!("../page/test.mjs")])
        .current_dir(ui)
        .env("MOTE_SUITE", ui.join("test").join(name))
        .stdout(file.try_clone().map_err(|e| e.to_string())?)
        .stderr(file);
    // In-memory fixtures need no database. Never inherit a development connection.
    cmd.env_remove("APP_DATABASE_URL")
        .env_remove("DATABASE_URL");
    let Ok(url) = env::var("MOTE_TEST_URL") else {
        return launch(cmd, timeout);
    };
    pg::database_of(&url)?;
    // mote's runtime is process-global. Serialize schema setup and teardown only.
    static DB: Mutex<()> = Mutex::new(());
    let guard = DB.lock().unwrap();
    let schema = pg::run(async move || Schema::create(&url).await.map_err(pg::say))?;
    drop(guard);
    cmd.env("MOTE_TEST_URL", schema.url())
        .env("APP_DATABASE_URL", schema.url())
        .env("DATABASE_URL", schema.url());
    let result = launch(cmd, timeout);
    let _guard = DB.lock().unwrap();
    pg::run(async move || schema.drop_schema().await.map_err(pg::say))?;
    result
}

fn launch(mut cmd: Command, timeout: Duration) -> Result {
    let port = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .and_then(|s| s.local_addr())
        .map_err(|e| e.to_string())?;
    cmd.env("PORT", port.port().to_string())
        .env("APP_LISTEN", port.to_string());
    let start = Instant::now();
    let mut group = dev::Group::start(&mut cmd)?;
    while !dev::STOP.load(Relaxed) {
        if let Some(status) = group.ended() {
            return if status.success() {
                Ok(())
            } else {
                Err(status.to_string())
            };
        }
        if start.elapsed() >= timeout {
            return Err("timeout".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("interrupted".into())
}

#[test]
fn page_capacity() {
    assert_eq!(capacity(16, 0, 32000), 4);
    assert_eq!(capacity(16, 12, 32000), 2);
    assert_eq!(capacity(16, 0, 2200), 2);
    assert_eq!(capacity(1, 3, 0), 1);
}
