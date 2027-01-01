//! Child processes that the loop can wait for. Their standard streams are sockets, so `Io` reads and writes them.
use crate::{rt::{self, Io}, sys, task::both};
use std::{io, os::{fd::{FromRawFd, OwnedFd}, unix::{net::UnixStream, process::CommandExt}}, process::{self, Command, ExitStatus, Stdio}};

/// What the app keeps of a child's streams.
#[derive(Clone, Copy, Default)]
pub struct Pipes { pub stdin: bool, pub stdout: bool, pub stderr: bool }

/// A running child. Dropping it kills the process and collects it, so nothing is left behind.
pub struct Child { child: process::Child, exit: Io, done: Option<ExitStatus>, pub stdin: Option<Io>, pub stdout: Option<Io>, pub stderr: Option<Io> }

fn pair(child: impl FnOnce(Stdio)) -> io::Result<Io> {
    let (ours, theirs) = UnixStream::pair()?;
    ours.set_nonblocking(true)?;
    child(Stdio::from(OwnedFd::from(theirs)));
    Io::new(ours.into())
}

/// Starts `c`. Streams not chosen in `pipes` stay as `c` has them: inherited, unless it says otherwise.
///
/// The child sees a socket, not a pipe. A program that opens `/dev/stdout` by name cannot do so.
pub fn spawn(mut c: Command, pipes: Pipes) -> io::Result<Child> {
    let stdin = pipes.stdin.then(|| pair(|s| { c.stdin(s); })).transpose()?;
    let stdout = pipes.stdout.then(|| pair(|s| { c.stdout(s); })).transpose()?;
    let stderr = pipes.stderr.then(|| pair(|s| { c.stderr(s); })).transpose()?;
    // The loop blocks SIGTERM and SIGINT to read them itself, and a child would inherit that and ignore both.
    // SAFETY: between fork and exec only two calls that are safe in a signal handler are made, on a set of the child's own.
    unsafe { c.pre_exec(|| {
        let mut none: sys::sigset_t = std::mem::zeroed();
        sys::sigemptyset(&mut none);
        if sys::sigprocmask(sys::SIG_SETMASK, &none, std::ptr::null_mut()) < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }); }
    let mut child = c.spawn()?;
    // Our copies of the child's ends go with the command, or its streams would never end.
    drop(c);
    let exit = watch(child.id()).inspect_err(|_| { let _ = child.kill(); let _ = child.wait(); })?;
    Ok(Child { child, exit, done: None, stdin, stdout, stderr })
}

fn watch(pid: u32) -> io::Result<Io> {
    // SAFETY: no pointers. The child is not collected yet, so the number is still its own.
    let fd = unsafe { sys::syscall(sys::SYS_PIDFD_OPEN, pid as i64, sys::SOCK_NONBLOCK as i64) };
    if fd < 0 { return Err(io::Error::last_os_error()) }
    // SAFETY: pidfd_open returned a new descriptor that nobody else owns. It is close-on-exec.
    Io::new(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

impl Child {
    pub fn id(&self) -> u32 { self.child.id() }
    /// Closes the child's input and waits for its end, without a time limit: put `rt::timeout` around it. Read its output
    /// first or meanwhile, because a child that cannot write does not end.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.stdin = None;
        let fd = self.exit.fd();
        rt::ready_when(fd, || if self.check()?.is_some() { Ok(0) } else { Err(io::ErrorKind::WouldBlock.into()) }).await?;
        self.done.ok_or_else(|| io::Error::other("no exit status"))
    }
    fn check(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.done.is_none() { self.done = self.child.try_wait()? }
        Ok(self.done)
    }
    /// Ends the process at once. `wait` still returns its status.
    pub fn kill(&mut self) -> io::Result<()> { if self.check()?.is_some() { Ok(()) } else { self.child.kill() } }
}
impl Drop for Child {
    fn drop(&mut self) {
        if matches!(self.check(), Ok(Some(_))) { return }
        let _ = self.child.kill();
        // After SIGKILL this is short, except for a process stuck in the kernel.
        let _ = self.child.wait();
    }
}

/// Runs a command to its end with `input`, and returns its status, output and errors. More than `most` bytes of either is
/// an error of kind `FileTooLarge`. Dropping the future, as `rt::timeout` does, kills the process.
pub async fn output(c: Command, input: &[u8], most: usize) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = spawn(c, Pipes { stdin: true, stdout: true, stderr: true })?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let feed = async {
        // A child may end without reading everything. Its status says whether that was a failure.
        if let Some(io) = stdin { let _ = rt::write_in(io.fd(), input, &[], 0).await; }
        Ok(())
    };
    let ((fed, read), failed) = both(both(feed, all(stdout, &mut out, most)), all(stderr, &mut err, most)).await;
    fed.and(read).and(failed)?;
    Ok((child.wait().await?, out, err))
}
async fn all(io: Option<Io>, b: &mut Vec<u8>, most: usize) -> io::Result<()> {
    let Some(io) = io else { return Ok(()) };
    while io.read(b, 0).await? > 0 { if b.len() > most { return Err(io::ErrorKind::FileTooLarge.into()) } }
    Ok(())
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use crate::fuzz::block_on;
    use std::{os::unix::process::ExitStatusExt, time::{Duration, Instant}};

    fn sh(script: &str) -> Command { let mut c = Command::new("/bin/sh"); c.args(["-c", script]); c }

    #[test]
    fn output_moves_more_than_the_sockets_hold_both_ways() {
        block_on(async || {
            let input: Vec<u8> = (0..1_000_000u32).map(|n| n as u8).collect();
            let (status, out, err) = output(Command::new("/bin/cat"), &input, 2_000_000).await.unwrap();
            assert!(status.success() && out == input && err.is_empty());
        });
    }

    #[test]
    fn status_errors_and_limits_are_reported() {
        block_on(async || {
            let (status, out, err) = output(sh("echo no >&2; exit 3"), b"never read", 100).await.unwrap();
            assert_eq!((status.code(), out.as_slice(), err.as_slice()), (Some(3), &b""[..], &b"no\n"[..]));
            let e = output(sh("while :; do echo more; done"), b"", 1000).await.unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::FileTooLarge);
            assert_eq!(spawn(Command::new("/no/such/file"), Pipes::default()).err().unwrap().kind(), io::ErrorKind::NotFound);
        });
    }

    #[test]
    fn a_timeout_kills_and_collects_the_process() {
        block_on(async || {
            let start = Instant::now();
            let mut child = spawn(sh("echo $$; exec sleep 30"), Pipes { stdout: true, ..Pipes::default() }).unwrap();
            let mut b = Vec::new();
            child.stdout.as_ref().unwrap().read(&mut b, 1).await.unwrap();
            assert_eq!(String::from_utf8(b).unwrap().trim(), child.id().to_string());
            let stat = format!("/proc/{}/stat", child.id());
            assert_eq!(rt::timeout(Duration::from_millis(5), child.wait()).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
            assert!(std::path::Path::new(&stat).exists());
            drop(child);
            assert!(!std::path::Path::new(&stat).exists());
            assert!(start.elapsed() < Duration::from_secs(1));
        });
    }

    #[test]
    fn a_child_can_be_terminated_although_the_loop_blocks_that_signal() {
        block_on(async || {
            let (status, ..) = output(sh("kill -TERM $$; exit 0"), b"", 100).await.unwrap();
            assert_eq!(status.signal(), Some(15));
            let mut child = spawn(sh("exec sleep 30"), Pipes::default()).unwrap();
            child.kill().unwrap();
            assert_eq!(child.wait().await.unwrap().signal(), Some(9));
            assert_eq!(child.wait().await.unwrap().signal(), Some(9));
            child.kill().unwrap();
        });
    }
}
