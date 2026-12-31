//! Run the app in the dev profile. Saving Rust, SQL, a migration or a plain page restarts it.
//! React apps also run Vite for hot reload. One Ctrl-C stops everything.
//!
//! inotify wakes the stat scan. The scan also runs every two seconds, or every 100 ms if watches
//! are unavailable. This added 7,120 bytes to the stripped Fedora release CLI (see
//! research/edit-time-2.md) and avoids the ten scans per second when idle.
pub(crate) mod link;
mod watch;

use crate::{Result, pg, project};
use std::{
    fs,
    os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

const TICK: Duration = Duration::from_millis(100);
const DEBOUNCE: Duration = Duration::from_millis(30);

pub(crate) static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Relaxed);
}

/// A child in a process group of its own, so that it and whatever it starts end together. The
/// terminal's Ctrl-C therefore reaches only this command, which ends them in order.
pub(crate) struct Group(Child);

impl Group {
    pub(crate) fn start(command: &mut Command) -> Result<Self> {
        // No stdin: a process outside the terminal's group is suspended if it reads from it.
        command.process_group(0).stdin(Stdio::null());
        // Should this command be killed outright, the kernel still ends its children.
        // SAFETY: between fork and exec the closure makes one system call and touches no memory.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            })
        };
        command.spawn().map(Self).map_err(|e| format!("cannot start {}: {e}", command.get_program().to_string_lossy()))
    }

    pub(crate) fn ended(&mut self) -> Option<std::process::ExitStatus> {
        self.0.try_wait().ok().flatten()
    }

    fn signal(&self, signal: libc::c_int) {
        let Ok(group) = libc::pid_t::try_from(self.0.id()) else { return };
        // SAFETY: killpg only sends a signal; a group that is already gone is an ignored error.
        unsafe { libc::killpg(group, signal) };
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGTERM);
        // The app drains for up to four seconds.
        let until = Instant::now() + Duration::from_secs(5);
        while self.ended().is_none() && Instant::now() < until {
            sleep(Duration::from_millis(10));
        }
        // Whatever is left of the group.
        self.signal(libc::SIGKILL);
        let _ = self.0.wait();
    }
}

/// Runs to completion unless stopped. True if it succeeded.
fn succeeds(command: &mut Command) -> Result<bool> {
    let mut child = Group::start(command)?;
    while !STOP.load(Relaxed) {
        if let Some(status) = child.ended() {
            return Ok(status.success());
        }
        sleep(Duration::from_millis(10));
    }
    Ok(false)
}

#[derive(PartialEq)]
struct Source {
    path: PathBuf,
    changed: SystemTime,
    length: u64,
}

/// Watch Rust sources, queries, migrations and the plain page. Skip generated Rust and React assets.
/// `watch` gets every directory a change can show in.
fn sources(root: &Path, plain: bool, mut watch: impl FnMut(&Path)) -> Vec<Source> {
    watch(root);
    let mut found = Vec::new();
    let mut pending = vec![root.join("src"), root.join("migrations"), root.join("Cargo.toml"), root.join("build.rs")];
    let page = root.join("web/index.html");
    if plain {
        watch(&root.join("web"));
        pending.push(page.clone());
    }
    let generated = [root.join("src/db.rs"), root.join("src/ui.rs")];
    while let Some(path) = pending.pop() {
        let Ok(about) = fs::metadata(&path) else { continue };
        if about.is_dir() {
            watch(&path);
            let entries = fs::read_dir(&path).into_iter().flatten().flatten();
            pending.extend(entries.filter(|e| !e.file_name().as_encoded_bytes().starts_with(b".")).map(|e| e.path()));
        } else if (path == page || path.extension().is_some_and(|e| e == "rs" || e == "sql" || e == "toml")) && !generated.contains(&path) {
            found.push(Source { changed: about.modified().unwrap_or(SystemTime::UNIX_EPOCH), length: about.len(), path });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

// A pidfd goes readable when a child exits. A kernel without pidfds keeps the old polling cadence.
struct WatchedChild(Group, Option<OwnedFd>);

impl WatchedChild {
    fn start(command: &mut Command) -> Result<Self> {
        let group = Group::start(command)?;
        // SAFETY: pidfd_open takes the child PID and flags, and returns a new fd or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::c_long::from(group.0.id()), 0) };
        // SAFETY: only a successful call transfers a file descriptor.
        Ok(Self(group, (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })))
    }

    fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.1.as_ref().map(AsFd::as_fd)
    }

    fn ended(&mut self) -> Option<std::process::ExitStatus> {
        self.0.ended()
    }
}

fn sql(sources: &[Source]) -> impl Iterator<Item = &Source> {
    sources.iter().filter(|s| s.path.extension().is_some_and(|e| e == "sql"))
}

pub(crate) fn handle_signals() {
    let handler = stop as extern "C" fn(libc::c_int);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        // SAFETY: the handler only stores to an atomic, which is safe from a signal.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
}

pub fn run(vite_args: &[String]) -> Result {
    let project = project::Project::find()?;
    let root = project.root.clone();
    let database = project.database_url()?;
    let setting = |key| std::env::var(key).ok().filter(|v| !v.is_empty());
    let listen = match setting("APP_LISTEN") {
        Some(at) => at,
        None => {
            let port = setting("PORT").map_or(Ok(8080), |p| p.parse::<u16>()).map_err(|_| "PORT must be a port number")?;
            format!("127.0.0.1:{port}")
        }
    };
    pg::ensure_database(&database)?;
    let ui = root.join("ui");
    let has_ui = ui.join("package.json").is_file();
    if has_ui && !project::found("bun") {
        return Err("bun is not installed (https://bun.sh); the UI needs it".into());
    }

    handle_signals();

    if has_ui && !ui.join("node_modules").is_dir() && !succeeds(Command::new("bun").arg("install").current_dir(&ui))? {
        return Err("bun install failed".into());
    }

    let itself = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = project.name()?;
    let binary = project.target_dir().join("debug").join(name);
    let linker = link::Linker::find(&root);
    let generate = || succeeds(Command::new(&itself).arg("sql").current_dir(&root).env("APP_DATABASE_URL", &database));
    let build = || {
        let mut cargo = project.cargo();
        cargo.arg("build");
        if let Some(linker) = &linker {
            linker.configure(&mut cargo, &itself, name, false);
        }
        succeeds(&mut cargo)
    };
    let start = || WatchedChild::start(project::app_env(&mut Command::new(&binary), &database, &listen).current_dir(&root));

    let mut watch = watch::Watch::new();
    let mut built = watch.scan(&root, !has_ui);
    // Stays set until `mote sql` succeeds: a later Rust edit must not build against the old db.rs.
    let mut queries_stale = !generate()?;
    let mut app = if !queries_stale && build()? { Some(start()?) } else { None };
    let mut vite = if has_ui && !STOP.load(Relaxed) {
        let mut command = Command::new("bun");
        command.args(["run", "--silent", "dev", "--clearScreen", "false"]).args(vite_args).current_dir(&ui).env("APP_LISTEN", &listen);
        Some(WatchedChild::start(&mut command)?)
    } else {
        None
    };

    while !STOP.load(Relaxed) {
        let children = [app.as_ref(), vite.as_ref()];
        let interval = if children.into_iter().flatten().any(|child| child.fd().is_none()) { TICK } else { watch.interval() };
        watch.wait(interval, children.map(|child| child.and_then(WatchedChild::fd)));
        if STOP.load(Relaxed) {
            break;
        }
        if let Some(status) = vite.as_mut().and_then(WatchedChild::ended) {
            return Err(format!("Vite stopped ({status})"));
        }
        if let Some(status) = app.as_mut().and_then(WatchedChild::ended) {
            eprintln!("mote dev: the app stopped ({status}); it starts again after the next change");
            app = None;
        }
        let mut now = watch.scan(&root, !has_ui);
        if now == built {
            continue;
        }
        // Wait for a quiet window. Unrelated activity does not extend it.
        let mut until = Instant::now() + DEBOUNCE;
        while !STOP.load(Relaxed) {
            let left = until.saturating_duration_since(Instant::now());
            watch.wait(left, [None; 2]);
            let next = watch.scan(&root, !has_ui);
            if next != now {
                now = next;
                until = Instant::now() + DEBOUNCE;
            } else if Instant::now() >= until {
                break;
            }
        }
        if STOP.load(Relaxed) {
            break;
        }
        if now == built {
            continue;
        }
        queries_stale |= !sql(&now).eq(sql(&built));
        built = now;
        let started = Instant::now();
        if queries_stale {
            queries_stale = !generate()?;
        }
        // The app that runs stays until there is a new one to replace it.
        if queries_stale || !build()? {
            if !STOP.load(Relaxed) {
                eprintln!("mote dev: not built; waiting for a change");
            }
            continue;
        }
        drop(app.take());
        app = Some(start()?);
        eprintln!("mote dev: restarted in {} ms", started.elapsed().as_millis());
    }
    eprintln!("mote dev: stopping");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn watches_sources_and_not_what_mote_generates() {
        let root = std::env::temp_dir().join(format!("mote-dev-{}", std::process::id()));
        for file in ["src/sql/a.sql", "src/main.rs", "src/db.rs", "src/ui.rs", "src/.#main.rs", "src/notes.txt", "migrations/1.sql", "Cargo.toml", "ui/x.rs", "web/index.html", "web/assets/x.html"] {
            crate::project::write(&root.join(file), "x").unwrap();
        }
        let found = |plain| {
            super::sources(&root, plain, |_| {}).into_iter().map(|s| s.path.strip_prefix(&root).unwrap().to_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        let common = ["Cargo.toml", "migrations/1.sql", "src/main.rs", "src/sql/a.sql"];
        assert_eq!(found(false), common);
        assert_eq!(found(true), [common.as_slice(), &["web/index.html"]].concat());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
