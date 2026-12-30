//! inotify wakes the stat scan. The event names and kinds do not decide what to rebuild.
use super::{Source, TICK, sources};
use std::{
    ffi::CString,
    io,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    path::Path,
    time::Duration,
};

const SAFETY_SCAN: Duration = Duration::from_secs(2);

pub(super) struct Watch(Option<Notify>);

impl Watch {
    pub(super) fn new() -> Self {
        // SAFETY: inotify_init1 takes only flags and returns a new file descriptor or -1.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        // SAFETY: only a successful call transfers an owned descriptor.
        Self((fd >= 0).then(|| Notify { fd: unsafe { OwnedFd::from_raw_fd(fd) }, dirs: Vec::new() }))
    }

    pub(super) fn scan(&mut self, root: &Path, plain: bool) -> Vec<Source> {
        let mut dirs = Vec::new();
        let mut failed = false;
        let found = sources(root, plain, |path| {
            if let Some(notify) = self.0.as_ref().filter(|_| !failed) {
                match notify.add(path) {
                    Ok(Some(wd)) => dirs.push(wd),
                    Ok(None) => (), // A directory can disappear between stat and add_watch.
                    Err(_) => failed = true,
                }
            }
        });
        if failed {
            self.0 = None;
        } else if let Some(notify) = self.0.as_mut() {
            dirs.sort_unstable();
            dirs.dedup();
            for &wd in &notify.dirs {
                if dirs.binary_search(&wd).is_err() {
                    // SAFETY: fd is live. A directory the kernel already removed gives EINVAL.
                    unsafe { libc::inotify_rm_watch(notify.fd.as_raw_fd(), wd) };
                }
            }
            notify.dirs = dirs;
        }
        found
    }

    pub(super) fn interval(&self) -> Duration {
        if self.0.is_some() { SAFETY_SCAN } else { TICK }
    }

    /// Wait for directory activity or either child to exit. The caller scans afterwards, including
    /// on a timeout or overflow. A child without a pidfd still gets the old 100 ms exit check.
    pub(super) fn wait(&mut self, timeout: Duration, children: [Option<BorrowedFd<'_>>; 2]) -> bool {
        let raw = |fd: Option<BorrowedFd<'_>>| fd.map_or(-1, |fd| fd.as_raw_fd());
        let notify_fd = self.0.as_ref().map_or(-1, |n| n.fd.as_raw_fd());
        let mut fds = [notify_fd, raw(children[0]), raw(children[1])].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        let ms = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
        // SAFETY: poll writes only to the initialized array, and all nonnegative fds are borrowed.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if ready > 0 && fds[0].revents != 0 && self.0.as_ref().is_some_and(|n| !n.drain()) {
            self.0 = None;
        }
        ready > 0
    }
}

struct Notify {
    fd: OwnedFd,
    dirs: Vec<i32>,
}

impl Notify {
    fn add(&self, path: &Path) -> io::Result<Option<i32>> {
        // The close of an open writer wakes us even when successive writes can be coalesced.
        const MASK: u32 = libc::IN_CLOSE_WRITE
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_ATTRIB
            | libc::IN_MOVE_SELF
            | libc::IN_DELETE_SELF
            | libc::IN_ONLYDIR;
        let path = CString::new(path.as_os_str().as_encoded_bytes())?;
        // SAFETY: fd is live and path points to a NUL-terminated string for the duration of the call.
        let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), path.as_ptr(), MASK) };
        if wd >= 0 {
            return Ok(Some(wd));
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTDIR) => Ok(None),
            _ => Err(err), // Includes ENOSPC when the inotify watch quota is exhausted.
        }
    }

    fn drain(&self) -> bool {
        // One bounded read is enough to wake a full scan, even for IN_Q_OVERFLOW. If more is
        // queued, poll wakes again. Reading even under continuous writes cannot delay the scan.
        let mut buf = [0u8; 8192];
        // SAFETY: fd is live and the buffer is writable for exactly buf.len() bytes.
        let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        n > 0 || (n < 0 && matches!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

    struct Tree(PathBuf);

    impl Tree {
        fn new(case: &str) -> Self {
            let root = std::env::temp_dir().join(format!("mote-watch-{}-{case}", std::process::id()));
            fs::create_dir_all(root.join("src")).unwrap();
            Self(root)
        }

        fn write(&self, path: &str, text: &str) {
            crate::project::write(&self.0.join(path), text).unwrap();
        }

        fn changed(&self, watch: &mut Watch) -> Vec<Source> {
            assert!(watch.wait(Duration::ZERO, [None; 2]));
            watch.scan(&self.0, false)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn rename_over_save() {
        let tree = Tree::new("rename");
        tree.write("src/main.rs", "old");
        tree.write("src/.new", "replacement");
        let mut watch = Watch::new();
        assert_eq!(watch.scan(&tree.0, false)[0].length, 3);
        fs::rename(tree.0.join("src/.new"), tree.0.join("src/main.rs")).unwrap();
        assert_eq!(tree.changed(&mut watch)[0].length, 11);
    }

    #[test]
    fn watches_a_new_directory_and_its_replacement() {
        let tree = Tree::new("dirs");
        let mut watch = Watch::new();
        assert!(watch.scan(&tree.0, false).is_empty());
        tree.write("src/new/main.rs", "1");
        assert_eq!(tree.changed(&mut watch).len(), 1);
        tree.write("src/new/main.rs", "22");
        assert_eq!(tree.changed(&mut watch)[0].length, 2);
        // Move the old directory out, replace it at the same path, then edit the replacement.
        fs::rename(tree.0.join("src/new"), tree.0.join("outside")).unwrap();
        tree.write("src/new/main.rs", "333");
        assert_eq!(tree.changed(&mut watch)[0].length, 3);
        while watch.wait(Duration::ZERO, [None; 2]) {}
        tree.write("outside/main.rs", "no longer watched");
        assert!(!watch.wait(Duration::ZERO, [None; 2]));
        fs::remove_dir_all(tree.0.join("src/new")).unwrap();
        assert!(tree.changed(&mut watch).is_empty());
        tree.write("src/new/main.rs", "4444");
        assert_eq!(tree.changed(&mut watch)[0].length, 4);
        tree.write("src/new/main.rs", "55555");
        assert_eq!(tree.changed(&mut watch)[0].length, 5);
    }

    #[test]
    fn one_scan_sees_the_last_of_a_burst() {
        let tree = Tree::new("burst");
        let mut watch = Watch::new();
        assert!(watch.scan(&tree.0, false).is_empty());
        for n in 1..=16 {
            tree.write("src/main.rs", &"x".repeat(n));
        }
        assert_eq!(tree.changed(&mut watch)[0].length, 16);
        assert!(!watch.wait(Duration::ZERO, [None; 2]));
    }

    #[test]
    fn scans_sources_even_if_the_change_is_lost_to_overflow() {
        let tree = Tree::new("overflow");
        tree.write("src/a.txt", "");
        tree.write("src/b.txt", "");
        let mut watch = Watch::new();
        assert!(watch.scan(&tree.0, false).is_empty());
        let capacity: usize = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap().trim().parse().unwrap();
        if capacity > 65_536 {
            return; // Avoid doing unbounded work for a host-specific sysctl.
        }
        let a = tree.0.join("src/a.txt");
        let b = tree.0.join("src/b.txt");
        for i in 0..=capacity {
            // Alternate filenames so that Linux cannot coalesce consecutive equal events.
            fs::set_permissions(if i % 2 == 0 { &a } else { &b }, fs::Permissions::from_mode(0o600)).unwrap();
        }
        tree.write("src/main.rs", "created after overflow");
        assert_eq!(tree.changed(&mut watch).len(), 1);
    }

    #[test]
    fn falls_back_if_notification_or_watch_installation_fails() {
        let tree = Tree::new("fallback");
        let mut unavailable = Watch(None);
        // A non-inotify fd makes add_watch fail without using up the host's watch quota.
        let fd = fs::File::open("/dev/null").unwrap().into();
        let mut no_watches = Watch(Some(Notify { fd, dirs: Vec::new() }));
        for watch in [&mut unavailable, &mut no_watches] {
            assert!(watch.scan(&tree.0, false).is_empty());
            assert_eq!(watch.interval(), TICK);
            tree.write("src/main.rs", "seen by periodic scan");
            assert!(!watch.wait(Duration::ZERO, [None; 2]));
            assert_eq!(watch.scan(&tree.0, false).len(), 1);
            fs::remove_file(tree.0.join("src/main.rs")).unwrap();
        }
    }
}
