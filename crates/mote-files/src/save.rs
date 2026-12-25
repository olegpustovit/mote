//! A file that gets its name only when it is complete and on the disk.
use crate::{dir::{Dir, TEMPORARY, check, plain}, pool::WRITE};
use mote::{hash::Sha256, upload::Upload};
use std::{ffi::CString, fs::File, io, os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::fs::FileExt}, sync::atomic::{AtomicU32, Ordering}};

const PIECE: usize = 64 << 10;
/// Written back early in steps of this size, so that the fsync at the end has little left to do.
const STEP: u64 = 8 << 20;

/// An unfinished file. Dropped, also by a crash, it leaves nothing.
pub struct Save { work: Option<Box<Work>>, buf: Vec<u8> }
pub struct Saved { pub bytes: u64, /** If `hashed` was called. */ pub sha256: Option<[u8; 32]> }

/// Owned by whichever thread uses it, so no drop on the way can leave it half used.
struct Work { dir: Dir, file: File, /** Its temporary name, if it has one. */ name: Option<CString>, bytes: u64, begun: u64, hash: Option<Sha256> }
impl Drop for Work {
    fn drop(&mut self) {
        if let Some(name) = &self.name {
            // SAFETY: name ends in NUL.
            unsafe { libc::unlinkat(self.dir.fd.as_raw_fd(), name.as_ptr(), 0); }
        }
    }
}

fn temporary() -> CString {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let now = std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_nanos());
    CString::new(format!("{TEMPORARY}{}-{now}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))).unwrap_or_default()
}

impl Work {
    fn new(dir: Dir, size: u64, unnamed: bool) -> io::Result<Self> {
        dir.room(size)?;
        let open = |name: &std::ffi::CStr, flags| {
            // SAFETY: name ends in NUL. A successful call returns a new descriptor.
            check(unsafe { libc::openat(dir.fd.as_raw_fd(), name.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC | flags, 0o644) }).map(|fd| File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
        };
        // Without a name there is nothing to clean up after a crash. Some file systems, such as NFS, cannot do that.
        let (file, name) = match if unnamed { open(c".", libc::O_TMPFILE) } else { Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP)) } {
            Ok(file) => (file, None),
            Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL)) => {
                let name = temporary();
                (open(&name, libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW)?, Some(name))
            }
            Err(e) => return Err(e),
        };
        let work = Work { dir, file, name, bytes: 0, begun: 0, hash: None };
        // Tells another process that starts now that this is not left over.
        let _ = work.file.try_lock();
        Ok(work)
    }
    fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.file.write_all_at(b, self.bytes)?;
        if let Some(hash) = &mut self.hash { hash.update(b) }
        self.bytes += b.len() as u64;
        if self.bytes - self.begun >= STEP {
            self.dir.room(0)?;
            // SAFETY: a plain call on an open file. It is only a hint, so its result does not matter.
            unsafe { libc::sync_file_range(self.file.as_raw_fd(), self.begun as i64, (self.bytes - self.begun) as i64, libc::SYNC_FILE_RANGE_WRITE); }
            self.begun = self.bytes;
        }
        Ok(())
    }
    /// Another name for the file. Fails if there is a file of that name.
    fn link(&self, to: &CString) -> io::Result<()> {
        let dir = self.dir.fd.as_raw_fd();
        let from = |fd, from: &CString, flags| check(unsafe {
            // SAFETY: both names end in NUL.
            libc::linkat(fd, from.as_ptr(), dir, to.as_ptr(), flags)
        });
        match &self.name {
            Some(name) => from(dir, name, 0),
            None => from(libc::AT_FDCWD, &CString::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()))?, libc::AT_SYMLINK_FOLLOW)
                // Without /proc, which newer kernels do not need.
                .or_else(|e| if e.kind() == io::ErrorKind::NotFound { from(self.file.as_raw_fd(), &CString::default(), libc::AT_EMPTY_PATH) } else { Err(e) }),
        }.map(drop)
    }
    fn finish(mut self: Box<Self>, name: CString, replace: bool) -> io::Result<Saved> {
        self.file.sync_all()?;
        if replace {
            if self.name.is_none() { let name = temporary(); self.link(&name)?; self.name = Some(name) }
            let (dir, from) = (self.dir.fd.as_raw_fd(), self.name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()));
            // SAFETY: both names end in NUL; the first was set just above.
            check(unsafe { libc::renameat(dir, from, dir, name.as_ptr()) })?;
            self.name = None;
        } else { self.link(&name)? }
        let dir = self.dir.clone();
        let saved = Saved { bytes: self.bytes, sha256: self.hash.take().map(Sha256::finish) };
        // Removes the temporary name, if there still is one, before the directory is written.
        drop(self);
        dir.sync()?;
        Ok(saved)
    }
}

impl Dir {
    /// Begins a file of `size` bytes, or of an unknown size. Fails at once with StorageFull if it would not fit.
    pub async fn create(&self, size: Option<u64>) -> io::Result<Save> {
        let dir = self.clone();
        let work = WRITE.run(move || Work::new(dir, size.unwrap_or(0), true)).await??;
        Ok(Save { work: Some(Box::new(work)), buf: Vec::new() })
    }
}

impl Save {
    /// Computes the SHA-256 of the content on the way. Call it before writing.
    pub fn hashed(mut self) -> Self {
        if let Some(w) = &mut self.work { w.hash = Some(Sha256::default()) }
        self
    }
    pub async fn write(&mut self, mut b: &[u8]) -> io::Result<()> {
        while !b.is_empty() {
            if self.buf.capacity() == 0 { self.buf.reserve_exact(PIECE) }
            let n = b.len().min(PIECE - self.buf.len());
            self.buf.extend_from_slice(&b[..n]);
            b = &b[n..];
            if self.buf.len() == PIECE { self.flush().await? }
        }
        Ok(())
    }
    /// Writes all of an upload and returns its length. After an error, drop this: the upload is not complete.
    pub async fn copy(&mut self, from: &mut Upload) -> io::Result<u64> {
        let mut bytes = 0;
        loop {
            if self.buf.len() > PIECE / 4 * 3 { self.flush().await? }
            match from.read(&mut self.buf).await? { 0 => return Ok(bytes), n => bytes += n as u64 }
        }
    }
    async fn flush(&mut self) -> io::Result<()> {
        let mut work = self.work.take().ok_or_else(failed)?;
        let mut buf = std::mem::take(&mut self.buf);
        let (work, buf) = WRITE.run(move || { let r = work.write(&buf); buf.clear(); r.map(|()| (work, buf)) }).await??;
        (self.work, self.buf) = (Some(work), buf);
        Ok(())
    }
    /// Makes the file durable under `name`. If there is one already, that stays and the error is AlreadyExists.
    pub async fn commit(self, name: &str) -> io::Result<Saved> { self.finish(name, false).await }
    /// As `commit`, but takes the place of an older file. Who reads that one now reads it to its end.
    pub async fn replace(self, name: &str) -> io::Result<Saved> { self.finish(name, true).await }
    async fn finish(mut self, name: &str, replace: bool) -> io::Result<Saved> {
        let name = plain(name)?;
        let (mut work, buf) = (self.work.take().ok_or_else(failed)?, std::mem::take(&mut self.buf));
        WRITE.run(move || { work.write(&buf)?; work.finish(name, replace) }).await?
    }
}
fn failed() -> io::Error { io::Error::other("an earlier write of this file failed or was given up") }
impl Drop for Save {
    fn drop(&mut self) {
        // At shutdown the process may end before a thread gets to it.
        if let Some(work) = self.work.take() { if mote::rt::draining() { drop(work) } else { WRITE.dispose(work) } }
    }
}

#[cfg(test)]
mod tests;
