//! `mote t`: the only way tests are run.
//!
//! It builds the test executables once, then runs every case as its own process under a hard 2 s
//! deadline, kills anything that overruns, prints the slowest cases and appends `target/t-times.tsv`.
//! The whole run stops at 60 s.
//!
//!   mote t                  every case
//!   mote t -p core rename   cargo arguments, then a name filter
//!   T_SLOW=1 mote t         qualification: 60 s per case, 600 s per run, also runs #[ignore] cases
//!
//! Never raise a deadline to make a slow test pass: shrink the test or move it to the slow tier.
//! In an app, `APP_DATABASE_URL` is taken from mote.toml when unset and also given as `DATABASE_URL`,
//! the database is created, and `mote_pg::test` is pointed at it.

use crate::{dev::link::Linker, pg, project};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CASE_DEADLINE: Duration = Duration::from_secs(2);
const RUN_DEADLINE: Duration = Duration::from_secs(60);
const SLOW_CASE_DEADLINE: Duration = Duration::from_secs(60);
const SLOW_RUN_DEADLINE: Duration = Duration::from_secs(600);
const BUILD_DEADLINE: Duration = Duration::from_secs(900);
const POLL: Duration = Duration::from_millis(2);

struct Exe {
    path: PathBuf,
    krate: String,
    /// The package directory: cargo starts tests there.
    dir: PathBuf,
}

struct Case {
    exe: PathBuf,
    krate: String,
    dir: PathBuf,
    name: String,
    serial: bool,
}

struct Outcome {
    krate: String,
    name: String,
    elapsed: Duration,
    status: &'static str, // ok | FAIL | TIMEOUT | NOT RUN
    log: PathBuf,
}

pub fn run(args: &[String]) -> u8 {
    let slow = env::var("T_SLOW").is_ok_and(|v| v == "1");
    let (cargo_args, filter) = split_args(args);
    let app = project::Project::find().ok();
    if let Some(Err(why)) = app.as_ref().map(|p| env::set_current_dir(&p.root)) {
        eprintln!("t: {why}");
        return 1;
    }
    let database = app.as_ref().and_then(|p| p.database_url().ok());
    // Better said once here than by every test that needs the server.
    if let Some(Err(why)) = database.as_deref().map(pg::ensure_database) {
        eprintln!("t: {why}");
    }
    let started = Instant::now();

    let exes = match build(&cargo_args, app.as_ref()) {
        Ok(exes) => exes,
        Err(code) => return code,
    };
    let built = started.elapsed();

    let mut cases = Vec::new();
    for exe in &exes {
        let names = match list(&exe.path, slow) {
            Ok(names) => names,
            Err(why) => {
                eprintln!("t: {why}");
                return 1;
            }
        };
        for name in names {
            if filter.as_deref().is_some_and(|f| !name.contains(f)) {
                continue;
            }
            let serial = name.split("::").any(|part| part.starts_with("serial_"));
            cases.push(Case { exe: exe.path.clone(), krate: exe.krate.clone(), dir: exe.dir.clone(), name, serial });
        }
    }
    if cases.is_empty() {
        eprintln!("t: no test cases matched");
        return 1;
    }

    let target = target_dir();
    let logs = target.join("t-logs");
    let _ = fs::remove_dir_all(&logs);
    if let Err(e) = fs::create_dir_all(&logs) {
        eprintln!("t: cannot create {}: {e}", logs.display());
        return 1;
    }

    let limits = Limits {
        run: Instant::now() + if slow { SLOW_RUN_DEADLINE } else { RUN_DEADLINE },
        case: if slow { SLOW_CASE_DEADLINE } else { CASE_DEADLINE },
        database,
        slow,
    };
    let (serial, parallel): (Vec<Case>, Vec<Case>) = cases.into_iter().partition(|c| c.serial);
    let workers = thread::available_parallelism().map_or(4, usize::from);
    let mut outcomes = run_batch(&parallel, workers, &logs, 0, &limits);
    outcomes.extend(run_batch(&serial, 1, &logs, parallel.len(), &limits));

    report(&outcomes, built, started.elapsed(), &target)
}

struct Limits {
    run: Instant,
    case: Duration,
    database: Option<String>,
    slow: bool,
}

/// Everything before a bare word is passed to cargo; the first bare word is the name filter.
fn split_args(args: &[String]) -> (Vec<String>, Option<String>) {
    let takes_value = ["-p", "--package", "--test", "--features", "--bin", "--exclude", "--profile", "--target", "--target-dir", "--config"];
    let mut cargo = Vec::new();
    let mut filter = None;
    let mut i = 0;
    while i < args.len() {
        let text = args[i].clone();
        if text.starts_with('-') {
            cargo.push(args[i].clone());
            if takes_value.contains(&text.as_str()) && i + 1 < args.len() {
                i += 1;
                cargo.push(args[i].clone());
            }
        } else if filter.is_none() {
            filter = Some(text);
        }
        i += 1;
    }
    (cargo, filter)
}

fn local_test_profile(args: &[String]) -> bool {
    !args.iter().any(|a| matches!(a.as_str(), "-r" | "--release" | "--profile" | "--config") || a.starts_with("--profile=") || a.starts_with("--config="))
}

fn build(cargo_args: &[String], app: Option<&project::Project>) -> Result<Vec<Exe>, u8> {
    let mut command = project::cargo();
    command.args(["test", "--no-run", "--message-format=json"]).args(cargo_args);
    if local_test_profile(cargo_args)
        && let Some(app) = app
        && let (Ok(name), Ok(mote)) = (app.name(), env::current_exe())
        && let Some(linker) = Linker::find(&app.root)
    {
        linker.configure(&mut command, &mote, name, true);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::inherit());
    let mut child = spawn_group(&mut command).map_err(|e| {
        eprintln!("t: cannot start cargo: {e}");
        1
    })?;
    let stdout = child.stdout.take();
    let reader = thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut out) = stdout {
            let _ = std::io::Read::read_to_string(&mut out, &mut text);
        }
        text
    });
    let Some(ok) = wait_until(&mut child, Instant::now() + BUILD_DEADLINE) else {
        eprintln!("t: build killed after {} s", BUILD_DEADLINE.as_secs());
        return Err(124);
    };
    let text = reader.join().unwrap_or_default();
    if !ok {
        return Err(101);
    }
    let mut exes = Vec::new();
    for line in text.lines().filter(|l| l.contains("\"reason\":\"compiler-artifact\"")) {
        let Some(path) = json_str(line, "\"executable\":") else { continue };
        if !built_as_test(line) {
            continue;
        }
        let target = line.find("\"target\":").map_or(line, |at| &line[at..]);
        let krate = json_str(target, "\"name\":").unwrap_or_default();
        let manifest = json_str(line, "\"manifest_path\":").map(PathBuf::from).unwrap_or_default();
        let dir = manifest.parent().map(Path::to_path_buf).unwrap_or_default();
        exes.push(Exe { path: PathBuf::from(path), krate, dir });
    }
    Ok(exes)
}

/// Whether this artifact is a test executable. A target's own `"test":true` only says it has tests: the
/// plain binary that integration tests start has it too, and running that would start the app.
fn built_as_test(line: &str) -> bool {
    let profile = line.find("\"profile\":").map(|at| &line[at..]);
    profile.and_then(|p| p.split('}').next()).is_some_and(|p| p.contains("\"test\":true"))
}

/// The string value that follows `key` in one line of cargo's JSON. Enough for paths and names.
fn json_str(line: &str, key: &str) -> Option<String> {
    let rest = &line[line.find(key)? + key.len()..];
    let rest = rest.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(value),
            '\\' => value.push(chars.next()?),
            c => value.push(c),
        }
    }
    None
}

/// Case names in one test executable. `#[ignore]` cases are the slow tier: listed only when `include_ignored`.
/// Listing is under the case deadline too: an executable that does not list is a failure, not a hang.
fn list(exe: &Path, include_ignored: bool) -> Result<Vec<String>, String> {
    let names = |extra: &[&str]| -> Result<Vec<String>, String> {
        let why = |what: &str| format!("listing the cases of {} {what}", exe.display());
        let mut command = Command::new(exe);
        command.args(["--list", "--format", "terse"]).args(extra).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = spawn_group(&mut command).map_err(|e| why(&e.to_string()))?;
        let mut pipe = child.stdout.take();
        let reader = thread::spawn(move || {
            let mut text = String::new();
            if let Some(out) = &mut pipe {
                let _ = std::io::Read::read_to_string(out, &mut text);
            }
            text
        });
        match wait_until(&mut child, Instant::now() + CASE_DEADLINE) {
            Some(true) => Ok(reader.join().unwrap_or_default().lines().filter_map(|l| l.strip_suffix(": test").map(str::to_owned)).collect()),
            Some(false) => Err(why("failed")),
            None => Err(why("timed out")),
        }
    };
    let all = names(&[])?;
    if include_ignored {
        return Ok(all);
    }
    let ignored = names(&["--ignored"])?;
    Ok(all.into_iter().filter(|name| !ignored.contains(name)).collect())
}

fn run_batch(cases: &[Case], workers: usize, logs: &Path, offset: usize, limits: &Limits) -> Vec<Outcome> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let outcomes = Mutex::new(Vec::with_capacity(cases.len()));
    thread::scope(|scope| {
        for _ in 0..workers.min(cases.len()) {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(case) = cases.get(index) else { break };
                let log = logs.join(format!("{}.log", offset + index));
                let outcome = if stop.load(Ordering::Relaxed) || Instant::now() >= limits.run {
                    stop.store(true, Ordering::Relaxed);
                    Outcome { krate: case.krate.clone(), name: case.name.clone(), elapsed: Duration::ZERO, status: "NOT RUN", log }
                } else {
                    run_case(case, log, limits)
                };
                outcomes.lock().unwrap_or_else(|p| p.into_inner()).push(outcome);
            });
        }
    });
    outcomes.into_inner().unwrap_or_else(|p| p.into_inner())
}

fn run_case(case: &Case, log: PathBuf, limits: &Limits) -> Outcome {
    let started = Instant::now();
    let outcome = |status| Outcome { krate: case.krate.clone(), name: case.name.clone(), elapsed: started.elapsed(), status, log: log.clone() };
    let Ok(file) = File::create(&log) else { return outcome("FAIL") };
    let Ok(file_err) = file.try_clone() else { return outcome("FAIL") };
    let mut command = Command::new(&case.exe);
    command.args(["--exact", &case.name, "--nocapture", "--test-threads=1"]);
    if limits.slow {
        command.arg("--include-ignored");
    }
    // What `cargo test` would give the case: its package directory as the working directory.
    if case.dir.is_dir() {
        command.current_dir(&case.dir).env("CARGO_MANIFEST_DIR", &case.dir);
    }
    if let Some(url) = &limits.database {
        command.env("APP_DATABASE_URL", url).env("DATABASE_URL", url);
        // Where `mote_pg::test` makes its schemas.
        if env::var_os("MOTE_TEST_URL").is_none() {
            command.env("MOTE_TEST_URL", url);
        }
    }
    command.stdin(Stdio::null()).stdout(file).stderr(file_err);
    let Ok(mut child) = spawn_group(&mut command) else { return outcome("FAIL") };
    let deadline = (started + limits.case).min(limits.run);
    match wait_until(&mut child, deadline) {
        Some(true) => outcome("ok"),
        Some(false) => outcome("FAIL"),
        None => {
            let timed_out = outcome("TIMEOUT");
            let url = env::var("MOTE_TEST_URL").ok().or_else(|| limits.database.clone());
            if let Some(url) = url {
                static REAP: Mutex<()> = Mutex::new(());
                let _guard = REAP.lock().unwrap_or_else(|e| e.into_inner());
                let pid = child.id();
                if let Err(e) = pg::run(async move || {
                    mote::rt::timeout(Duration::from_secs(2), mote_pg::test::reap_test_schemas(&url, pid))
                        .await.map_err(|e| e.to_string())?.map_err(pg::say)
                }) {
                    eprintln!("t: could not clean up timed-out test schemas: {e}");
                }
            }
            timed_out
        }
    }
}

fn spawn_group(command: &mut Command) -> std::io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn()
}

/// Waits for the child. `None` means the deadline passed and the child's whole process group was killed.
fn wait_until(child: &mut Child, deadline: Instant) -> Option<bool> {
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status.success());
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            let _ = Command::new("/bin/kill").args(["-KILL", "--", &format!("-{}", child.id())]).stderr(Stdio::null()).status();
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(POLL);
    }
}

fn report(outcomes: &[Outcome], built: Duration, wall: Duration, target: &Path) -> u8 {
    let bad: Vec<&Outcome> = outcomes.iter().filter(|o| o.status != "ok").collect();
    for outcome in &bad {
        eprintln!("\n---- {}::{} {} after {:.3}s", outcome.krate, outcome.name, outcome.status, outcome.elapsed.as_secs_f64());
        if let Ok(text) = fs::read_to_string(&outcome.log) {
            eprint!("{text}");
        }
    }
    let mut slowest: Vec<&Outcome> = outcomes.iter().collect();
    slowest.sort_by_key(|outcome| std::cmp::Reverse(outcome.elapsed));
    eprintln!(
        "\nt: {} cases, {} failed; build {:.2}s, total {:.2}s",
        outcomes.len(),
        bad.len(),
        built.as_secs_f64(),
        wall.as_secs_f64()
    );
    for outcome in slowest.iter().take(5) {
        eprintln!("t: slowest {:>7.3}s {}::{} {}", outcome.elapsed.as_secs_f64(), outcome.krate, outcome.name, outcome.status);
    }
    let rows: Vec<String> = outcomes
        .iter()
        .map(|o| format!("{}\t{}\t{}\t{:.3}\t{}", unix_now(), o.krate, o.name, o.elapsed.as_secs_f64(), o.status))
        .collect();
    append(&target.join("t-times.tsv"), &rows);
    if bad.is_empty() { 0 } else { 1 }
}

fn target_dir() -> PathBuf {
    env::var_os("CARGO_TARGET_DIR").map_or_else(|| PathBuf::from("target"), PathBuf::from)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn append(path: &Path, rows: &[String]) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        for row in rows {
            let _ = writeln!(file, "{row}");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn splits_cargo_arguments_from_the_filter() {
        let args: Vec<String> = ["-p", "core", "rename", "--features", "x"].map(String::from).into();
        let (cargo, filter) = super::split_args(&args);
        assert_eq!(cargo, ["-p", "core", "--features", "x"]);
        assert_eq!(filter.as_deref(), Some("rename"));
    }

    #[test]
    fn runs_test_executables_only() {
        let bin = r#"{"target":{"name":"app","test":true},"profile":{"opt_level":"0","test":false},"executable":"/x/app"}"#;
        assert!(!super::built_as_test(bin));
        assert!(super::built_as_test(&bin.replace("\"test\":false", "\"test\":true")));
    }

    #[test]
    fn reads_a_string_out_of_cargo_json() {
        let line = r#"{"executable":"/a\\b","x":1}"#;
        assert_eq!(super::json_str(line, "\"executable\":").as_deref(), Some(r"/a\b"));
    }
}
