//! Linux libc ABI for the calls made by the runtime.

#![allow(non_camel_case_types)]

use std::{ffi::c_void, mem::{align_of, offset_of, size_of}};

#[cfg(not(all(target_os = "linux", target_endian = "little", any(target_arch = "x86_64", target_arch = "aarch64"), any(target_env = "gnu", target_env = "musl"))))]
compile_error!("mote supports little-endian Linux x86-64 and AArch64 with glibc or musl");

pub(crate) const AF_UNIX: i32 = 1;
pub(crate) const AF_INET: i32 = 2;
pub(crate) const AF_INET6: i32 = 10;
pub(crate) const SOCK_STREAM: i32 = 1;
pub(crate) const SOCK_NONBLOCK: i32 = 0o4000;
pub(crate) const SOCK_CLOEXEC: i32 = 0o2000000;
pub(crate) const SOL_SOCKET: i32 = 1;
pub(crate) const SO_ERROR: i32 = 4;
pub(crate) const SO_SNDBUF: i32 = 7;
pub(crate) const SO_RCVBUF: i32 = 8;
pub(crate) const TIOCOUTQ: u64 = 0x5411;
pub(crate) const SO_KEEPALIVE: i32 = 9;
pub(crate) const TCP_KEEPIDLE: i32 = 4;
pub(crate) const TCP_KEEPINTVL: i32 = 5;
pub(crate) const TCP_KEEPCNT: i32 = 6;
pub(crate) const POLLOUT: i16 = 4;
pub(crate) const RLIMIT_NOFILE: i32 = 7;
pub(crate) const IPPROTO_TCP: i32 = 6;
pub(crate) const TCP_NODELAY: i32 = 1;
pub(crate) const SHUT_WR: i32 = 1;
pub(crate) const MSG_PEEK: i32 = 2;
pub(crate) const MSG_DONTWAIT: i32 = 0x40;
pub(crate) const MSG_NOSIGNAL: i32 = 0x4000;
pub(crate) const EINPROGRESS: i32 = 115;
pub(crate) const SIG_BLOCK: i32 = 0;
#[cfg(feature = "process")]
pub(crate) const SIG_SETMASK: i32 = 2;
pub(crate) const SIGINT: i32 = 2;
pub(crate) const SIGTERM: i32 = 15;
pub(crate) const _SC_PAGESIZE: i32 = 30;
pub(crate) const MADV_DONTNEED: i32 = 4;
/// The same number on both architectures.
#[cfg(feature = "process")]
pub(crate) const SYS_PIDFD_OPEN: i64 = 434;
pub(crate) const EPOLLIN: u32 = 1;
/// Urgent data. Miri does not know the flag.
pub(crate) const EPOLLPRI: u32 = if cfg!(miri) { 0 } else { 2 };
pub(crate) const EPOLLOUT: u32 = 4;
pub(crate) const EPOLLERR: u32 = 8;
pub(crate) const EPOLLHUP: u32 = 16;
pub(crate) const EPOLLRDHUP: u32 = 0x2000;
pub(crate) const EPOLLEXCLUSIVE: u32 = 1 << 28;
pub(crate) const EPOLLET: u32 = 1 << 31;
pub(crate) const EPOLL_CTL_ADD: i32 = 1;
pub(crate) const EPOLL_CTL_DEL: i32 = 2;

#[derive(Clone, Copy)]
#[repr(C)]
#[cfg_attr(target_arch = "x86_64", repr(packed))]
pub(crate) struct epoll_event { pub events: u32, pub u64: u64 }

#[repr(C)]
pub(crate) struct sigset_t([u64; 16]);

/// Only the signal number is named, and the runtime just consumes the record.
#[repr(C, align(8))]
pub(crate) struct signalfd_siginfo { signo: u32, rest: [u8; 124] }

/// Two 64-bit numbers with both C libraries on 64-bit Linux.
#[repr(C)]
pub(crate) struct rlimit { pub cur: u64, pub max: u64 }

#[repr(C)]
pub(crate) struct sockaddr_in { pub family: u16, pub port: u16, pub addr: u32, pub zero: [u8; 8] }

#[repr(C)]
pub(crate) struct sockaddr_in6 { pub family: u16, pub port: u16, pub flow: u32, pub addr: [u8; 16], pub scope: u32 }

#[repr(C)]
pub(crate) struct sockaddr_un { pub family: u16, pub path: [u8; 108] }

#[repr(C, align(8))]
pub(crate) struct sockaddr_storage { family: u16, rest: [u8; 126] }

#[repr(C)]
pub(crate) struct pollfd { pub fd: i32, pub events: i16, pub revents: i16 }

#[repr(C)]
pub(crate) struct iovec { pub iov_base: *const u8, pub iov_len: usize }

#[repr(C)]
pub(crate) struct msghdr {
    name: *mut c_void,
    namelen: u32,
    pub msg_iov: *const iovec,
    #[cfg(target_env = "gnu")]
    pub msg_iovlen: usize,
    #[cfg(target_env = "musl")]
    pub msg_iovlen: i32,
    #[cfg(target_env = "musl")]
    iovlen_pad: i32,
    control: *mut c_void,
    #[cfg(target_env = "gnu")]
    controllen: usize,
    #[cfg(target_env = "musl")]
    controllen: u32,
    #[cfg(target_env = "musl")]
    controllen_pad: u32,
    flags: i32,
}

const _: () = {
    #[cfg(target_arch = "x86_64")]
    assert!(size_of::<epoll_event>() == 12 && align_of::<epoll_event>() == 1 && offset_of!(epoll_event, u64) == 4);
    #[cfg(target_arch = "aarch64")]
    assert!(size_of::<epoll_event>() == 16 && align_of::<epoll_event>() == 8 && offset_of!(epoll_event, u64) == 8);
    assert!(offset_of!(epoll_event, events) == 0);
    assert!(size_of::<sigset_t>() == 128 && align_of::<sigset_t>() == 8);
    assert!(size_of::<signalfd_siginfo>() == 128 && align_of::<signalfd_siginfo>() == 8);
    assert!(offset_of!(signalfd_siginfo, signo) == 0 && offset_of!(signalfd_siginfo, rest) == 4);
    assert!(size_of::<rlimit>() == 16 && align_of::<rlimit>() == 8 && offset_of!(rlimit, max) == 8);
    assert!(size_of::<sockaddr_in>() == 16 && align_of::<sockaddr_in>() == 4);
    assert!(offset_of!(sockaddr_in, family) == 0 && offset_of!(sockaddr_in, port) == 2 && offset_of!(sockaddr_in, addr) == 4);
    assert!(size_of::<sockaddr_in6>() == 28 && align_of::<sockaddr_in6>() == 4);
    assert!(offset_of!(sockaddr_in6, family) == 0 && offset_of!(sockaddr_in6, port) == 2);
    assert!(offset_of!(sockaddr_in6, flow) == 4 && offset_of!(sockaddr_in6, addr) == 8 && offset_of!(sockaddr_in6, scope) == 24);
    assert!(size_of::<sockaddr_un>() == 110 && align_of::<sockaddr_un>() == 2 && offset_of!(sockaddr_un, path) == 2);
    assert!(size_of::<sockaddr_storage>() == 128 && align_of::<sockaddr_storage>() == 8);
    assert!(size_of::<pollfd>() == 8 && align_of::<pollfd>() == 4 && offset_of!(pollfd, events) == 4 && offset_of!(pollfd, revents) == 6);
    assert!(size_of::<iovec>() == 16 && align_of::<iovec>() == 8 && offset_of!(iovec, iov_len) == 8);
    assert!(size_of::<msghdr>() == 56 && align_of::<msghdr>() == 8);
    assert!(offset_of!(msghdr, namelen) == 8 && offset_of!(msghdr, msg_iov) == 16 && offset_of!(msghdr, msg_iovlen) == 24);
    assert!(offset_of!(msghdr, control) == 32 && offset_of!(msghdr, controllen) == 40 && offset_of!(msghdr, flags) == 48);
    #[cfg(target_env = "musl")]
    assert!(offset_of!(msghdr, iovlen_pad) == 28 && offset_of!(msghdr, controllen_pad) == 44);
};

/// Miri has no signals, so there the runtime waits on a descriptor that stays silent. Nor has it sendmsg.
#[cfg(miri)]
pub(crate) use for_miri::*;
#[cfg(miri)]
mod for_miri {
    use super::*;
    pub(crate) unsafe fn sigemptyset(_: *mut sigset_t) -> i32 { 0 }
    pub(crate) unsafe fn sigaddset(_: *mut sigset_t, _: i32) -> i32 { 0 }
    pub(crate) unsafe fn sigprocmask(_: i32, _: *const sigset_t, _: *mut sigset_t) -> i32 { 0 }
    // SAFETY: the same call as any other of eventfd.
    pub(crate) unsafe fn signalfd(_: i32, _: *const sigset_t, flags: i32) -> i32 { unsafe { eventfd(0, flags) } }
    pub(crate) unsafe fn sendmsg(fd: i32, m: *const msghdr, _: i32) -> isize {
        // SAFETY: the caller's two slices are readable for their lengths.
        unsafe { let v = std::slice::from_raw_parts((*m).msg_iov, 2); let v = &v[usize::from(v[0].iov_len == 0)]; write(fd, v.iov_base.cast(), v.iov_len) }
    }
}
#[cfg(not(miri))]
unsafe extern "C" {
    pub(crate) fn sigemptyset(set: *mut sigset_t) -> i32;
    pub(crate) fn sigaddset(set: *mut sigset_t, sig: i32) -> i32;
    pub(crate) fn sigprocmask(how: i32, set: *const sigset_t, old: *mut sigset_t) -> i32;
    pub(crate) fn signalfd(fd: i32, set: *const sigset_t, flags: i32) -> i32;
    pub(crate) fn sendmsg(fd: i32, msg: *const msghdr, flags: i32) -> isize;
}
unsafe extern "C" {
    #[cfg(all(target_env = "gnu", not(miri)))]
    pub(crate) fn malloc_trim(pad: usize) -> i32;
    pub(crate) fn gettid() -> i32;
    #[cfg(feature = "process")]
    pub(crate) fn syscall(number: i64, ...) -> i64;
    pub(crate) fn sysconf(name: i32) -> i64;
    pub(crate) fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
    pub(crate) fn eventfd(init: u32, flags: i32) -> i32;
    pub(crate) fn epoll_create1(flags: i32) -> i32;
    pub(crate) fn epoll_ctl(ep: i32, op: i32, fd: i32, ev: *mut epoll_event) -> i32;
    pub(crate) fn epoll_wait(ep: i32, ev: *mut epoll_event, max: i32, timeout: i32) -> i32;
    pub(crate) fn read(fd: i32, buf: *mut c_void, len: usize) -> isize;
    pub(crate) fn write(fd: i32, buf: *const c_void, len: usize) -> isize;
    pub(crate) fn _exit(status: i32) -> !;
    pub(crate) fn close(fd: i32) -> i32;
    pub(crate) fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    pub(crate) fn connect(fd: i32, addr: *const c_void, len: u32) -> i32;
    pub(crate) fn getpeername(fd: i32, addr: *mut c_void, len: *mut u32) -> i32;
    pub(crate) fn getsockopt(fd: i32, level: i32, key: i32, val: *mut c_void, len: *mut u32) -> i32;
    pub(crate) fn setsockopt(fd: i32, level: i32, key: i32, val: *const c_void, len: u32) -> i32;
    pub(crate) fn recv(fd: i32, buf: *mut c_void, len: usize, flags: i32) -> isize;
    // The request is an unsigned long in glibc and an int in musl. It fits both, and both take it in a register.
    pub(crate) fn ioctl(fd: i32, request: u64, ...) -> i32;
    pub(crate) fn poll(fds: *mut pollfd, count: u64, timeout: i32) -> i32;
    pub(crate) fn shutdown(fd: i32, how: i32) -> i32;
    pub(crate) fn getrlimit(kind: i32, limit: *mut rlimit) -> i32;
    pub(crate) fn setrlimit(kind: i32, limit: *const rlimit) -> i32;
    pub(crate) fn accept4(fd: i32, addr: *mut c_void, len: *mut u32, flags: i32) -> i32;
}
