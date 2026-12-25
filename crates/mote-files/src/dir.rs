//! An open directory: the only place files are written to and served from.
use crate::pool::WRITE;
use std::{ffi::{CStr, CString}, fs::File, io, mem::MaybeUninit, os::fd::{AsRawFd, FromRawFd, OwnedFd}, path::Path, sync::Arc};

/// Files under construction that have a name. A download never finds them, because it refuses names with a leading dot.
pub(crate) const TEMPORARY: &str = ".mote-tmp-";

#[derive(Clone)]
pub struct Dir { pub(crate) fd: Arc<OwnedFd>, pub(crate) keep: u64 }

pub(crate) fn check(r: libc::c_int) -> io::Result<libc::c_int> { if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) } }

/// Opens `path` below `dir`. Links are followed only as long as they stay below it.
pub(crate) fn open_below(dir: &OwnedFd, path: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: open_how is plain numbers, for which zero is valid.
    let mut how: libc::open_how = unsafe { MaybeUninit::zeroed().assume_init() };
    how.flags = (flags | libc::O_CLOEXEC | libc::O_NOCTTY | libc::O_NONBLOCK) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS;
    loop {
        // SAFETY: path ends in NUL, and how lives through the call, which gets its size.
        let fd = unsafe { libc::syscall(libc::SYS_openat2, dir.as_raw_fd(), path.as_ptr(), &raw const how, size_of_val(&how)) };
        // SAFETY: a successful call returns a new descriptor.
        if fd >= 0 { return Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) }) }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted { return Err(e) }
    }
}

/// One plain name, not a path, and none that is hidden or could be a temporary file.
pub(crate) fn plain(name: &str) -> io::Result<CString> {
    if name.is_empty() || name.starts_with('.') || name.len() > 255 || name.contains(['/', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a plain file name"));
    }
    Ok(CString::new(name)?)
}

impl Dir {
    /// At startup, because this blocks. It also deletes what a crash may have left of unfinished files.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let fd = OwnedFd::from(File::open(path)?);
        open_below(&fd, c".", libc::O_RDONLY | libc::O_DIRECTORY).map_err(|e| io::Error::new(e.kind(), format!("openat2 (Linux 5.6, and allowed by the container) is needed: {e}")))?;
        for entry in std::fs::read_dir(path)?.flatten() {
            if !entry.file_name().as_encoded_bytes().starts_with(TEMPORARY.as_bytes()) { continue }
            // One that is locked belongs to a running process, and a very new one may be about to be.
            let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|m| m.elapsed().is_ok_and(|t| t.as_secs() > 60));
            if old && File::open(entry.path()).is_ok_and(|f| f.try_lock().is_ok()) { let _ = std::fs::remove_file(entry.path()); }
        }
        Ok(Dir { fd: Arc::new(fd), keep: 100 << 20 })
    }
    /// How much of the file system uploads leave free, 100 MB unless set. A full disk also stops databases and logs.
    pub fn keep_free(self, bytes: u64) -> Self { Dir { keep: bytes, ..self } }
    /// An error of the kind StorageFull if `more` bytes do not fit.
    pub(crate) fn room(&self, more: u64) -> io::Result<()> {
        // SAFETY: statvfs is plain numbers; the call fills it in.
        let mut s: libc::statvfs = unsafe { MaybeUninit::zeroed().assume_init() };
        // SAFETY: the descriptor is open and s is writable.
        check(unsafe { libc::fstatvfs(self.fd.as_raw_fd(), &mut s) })?;
        let free = s.f_bavail.saturating_mul(s.f_frsize);
        if free < more.saturating_add(self.keep) { Err(io::Error::from_raw_os_error(libc::ENOSPC)) } else { Ok(()) }
    }
    /// Makes additions, replacements and removals of names durable.
    pub(crate) fn sync(&self) -> io::Result<()> {
        // SAFETY: a plain call on an open descriptor.
        check(unsafe { libc::fsync(self.fd.as_raw_fd()) }).map(drop)
    }
    pub async fn remove(&self, name: &str) -> io::Result<()> {
        let (dir, name) = (self.clone(), plain(name)?);
        WRITE.run(move || {
            // SAFETY: name ends in NUL.
            check(unsafe { libc::unlinkat(dir.fd.as_raw_fd(), name.as_ptr(), 0) })?;
            dir.sync()
        }).await?
    }
}
