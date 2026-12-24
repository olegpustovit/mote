//! One thread, one epoll, many tasks. A task is a boxed future; a socket remembers which task waits on it.
use std::{cell::{Cell, OnceCell, RefCell}, cmp::Reverse, collections::{BinaryHeap, VecDeque}, future::{Future, poll_fn}, io, net::SocketAddr, panic::{AssertUnwindSafe, catch_unwind}, pin::Pin, sync::{Arc, Mutex, atomic::{AtomicI32, Ordering::Relaxed}}, task::{Context, Poll, RawWaker, RawWakerVTable, Waker}, time::{Duration, Instant}};

type Task = Pin<Box<dyn Future<Output = ()>>>;
const NONE: u32 = u32::MAX;
/// Who waits on a descriptor and until when (deciseconds since start, 0 for no limit).
#[derive(Clone, Copy)]
struct Wait { task: u32, until: u32, late: bool, idle: bool }
const FREE: Wait = Wait { task: NONE, until: 0, late: false, idle: false };
struct Rt {
    ep: i32, start: Instant, cur: Cell<u32>, timed: Cell<usize>, live: Cell<usize>, drain: Cell<u32>,
    tasks: RefCell<Vec<Option<Task>>>, queued: RefCell<Vec<bool>>, free: RefCell<Vec<u32>>, ready: RefCell<VecDeque<u32>>,
    fds: RefCell<Vec<Wait>>, sleeps: RefCell<BinaryHeap<Reverse<(Instant, u32)>>>, bufs: RefCell<Vec<Vec<u8>>>,
}
thread_local!(static RT: OnceCell<Rt> = const { OnceCell::new() });
static WAKE: AtomicI32 = AtomicI32::new(-1);
static REMOTE: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn rt<T>(f: impl FnOnce(&Rt) -> T) -> T { RT.with(|r| f(r.get().expect("inside rt::run"))) }
impl Rt {
    fn now(&self) -> u32 { (self.start.elapsed().as_millis() / 100) as u32 + 1 }
    fn push(&self, id: u32) { if let Some(q) = self.queued.borrow_mut().get_mut(id as usize) && !*q { *q = true; self.ready.borrow_mut().push_back(id) } }
}
fn sys(r: i32) -> io::Result<i32> { if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) } }

/// Wakes a task by id; from another thread it goes through the eventfd.
pub fn wake(id: u32) {
    if !RT.with(|r| r.get().map(|r| r.push(id)).is_some()) {
        REMOTE.lock().unwrap_or_else(|e| e.into_inner()).push(id);
        let one = 1u64; unsafe { libc::write(WAKE.load(Relaxed), (&raw const one).cast(), 8); }
    }
}
/// The running task, to be handed to `wake` later.
pub fn current() -> u32 { rt(|r| r.cur.get()) }
pub fn draining() -> bool { rt(|r| r.drain.get() > 0) }
static VT: RawWakerVTable = RawWakerVTable::new(|p| RawWaker::new(p, &VT), |p| wake(p.addr() as u32), |p| wake(p.addr() as u32), |_| {});

pub fn spawn(f: impl Future<Output = ()> + 'static) {
    let t: Task = Box::pin(f);
    rt(|r| {
        let id = r.free.borrow_mut().pop().unwrap_or_else(|| { r.tasks.borrow_mut().push(None); r.queued.borrow_mut().push(false); r.tasks.borrow().len() as u32 - 1 });
        r.tasks.borrow_mut()[id as usize] = Some(t);
        r.push(id);
    });
}
/// Counts work that shutdown waits for.
pub struct Live(());
pub fn live() -> Live { rt(|r| r.live.set(r.live.get() + 1)); Live(()) }
impl Drop for Live { fn drop(&mut self) { rt(|r| r.live.set(r.live.get() - 1)) } }

/// Runs until SIGTERM or SIGINT, then lets live work finish for up to four seconds.
pub fn run(main: impl Future<Output = ()> + 'static) -> io::Result<()> {
    // SAFETY: plain syscalls; the descriptors live as long as the process.
    let (ep, sfd, wfd) = unsafe {
        let mut set = std::mem::zeroed(); libc::sigemptyset(&mut set); libc::sigaddset(&mut set, libc::SIGTERM); libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        (sys(libc::epoll_create1(libc::EPOLL_CLOEXEC))?, sys(libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK))?, sys(libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK))?)
    };
    for fd in [sfd, wfd] { let mut e = libc::epoll_event { events: libc::EPOLLIN as u32, u64: fd as u64 }; sys(unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, fd, &mut e) })?; }
    WAKE.store(wfd, Relaxed);
    RT.with(|r| r.set(Rt { ep, start: Instant::now(), cur: Cell::new(NONE), timed: Cell::new(0), live: Cell::new(0), drain: Cell::new(0), tasks: RefCell::default(), queued: RefCell::default(), free: RefCell::default(), ready: RefCell::default(), fds: RefCell::default(), sleeps: RefCell::default(), bufs: RefCell::default() }).map_err(|_| io::Error::other("runtime already running")))?;
    spawn(main);
    let mut swept = 0;
    let mut evs: [libc::epoll_event; 64] = unsafe { std::mem::zeroed() };
    loop {
        for _ in 0..rt(|r| r.ready.borrow().len()) {
            let Some(id) = rt(|r| r.ready.borrow_mut().pop_front()) else { break };
            let Some(mut t) = rt(|r| { r.queued.borrow_mut()[id as usize] = false; r.cur.set(id); r.tasks.borrow_mut()[id as usize].take() }) else { continue };
            // SAFETY: the waker carries only a task id; waking a finished or reused id is a harmless extra poll.
            let w = unsafe { Waker::from_raw(RawWaker::new(std::ptr::without_provenance(id as usize), &VT)) };
            match catch_unwind(AssertUnwindSafe(|| t.as_mut().poll(&mut Context::from_waker(&w)))) {
                Ok(Poll::Pending) => rt(|r| r.tasks.borrow_mut()[id as usize] = Some(t)),
                done => { if done.is_err() { crate::log::event("error", "task panicked", &[]) } let _ = catch_unwind(AssertUnwindSafe(|| drop(t))); rt(|r| r.free.borrow_mut().push(id)) }
            }
        }
        let (now, drain, live) = rt(|r| (r.now(), r.drain.get(), r.live.get()));
        if drain > 0 && (live == 0 || now > drain + 40) { return Ok(()) }
        let wait = rt(|r| {
            if !r.ready.borrow().is_empty() { return 0 }
            let next = r.sleeps.borrow().peek().map(|s| s.0.0.saturating_duration_since(Instant::now()).as_millis() as i32 + 1);
            let tick = if drain > 0 { Some(100) } else if r.timed.get() > 0 || !r.bufs.borrow().is_empty() { Some(1000) } else { None };
            next.into_iter().chain(tick).min().unwrap_or(-1)
        });
        let n = unsafe { libc::epoll_wait(ep, evs.as_mut_ptr(), 64, wait) }.max(0) as usize;
        for e in &evs[..n] {
            let fd = e.u64 as i32;
            if fd == wfd { let mut b = 0u64; unsafe { libc::read(wfd, (&raw mut b).cast(), 8); } for id in std::mem::take(&mut *REMOTE.lock().unwrap_or_else(|e| e.into_inner())) { wake(id) } }
            else if fd == sfd { let mut i: libc::signalfd_siginfo = unsafe { std::mem::zeroed() }; unsafe { libc::read(sfd, (&raw mut i).cast(), size_of_val(&i)); } rt(|r| { r.drain.set(r.now()); for id in 0..r.tasks.borrow().len() { r.push(id as u32) } }) }
            else { rt(|r| { let t = r.fds.borrow()[fd as usize].task; r.push(t) }) }
        }
        rt(|r| {
            let t = Instant::now();
            while r.sleeps.borrow().peek().is_some_and(|s| s.0.0 <= t) { let Some(Reverse((_, id))) = r.sleeps.borrow_mut().pop() else { break }; r.push(id) }
            let now = r.now();
            if now >= swept + 10 {
                swept = now;
                // A quiet second gives the spare buffers back.
                if n == 0 { *r.bufs.borrow_mut() = Vec::new() }
                if r.timed.get() > 0 { for w in r.fds.borrow_mut().iter_mut().filter(|w| w.until > 0 && now > w.until) { w.until = 0; w.late = true; r.timed.set(r.timed.get() - 1); r.push(w.task) } }
            }
        });
    }
}

pub async fn sleep(d: Duration) {
    let at = Instant::now() + d;
    let mut set = false;
    poll_fn(|_| { if Instant::now() >= at { return Poll::Ready(()) } if !set { set = true; rt(|r| r.sleeps.borrow_mut().push(Reverse((at, r.cur.get())))) } Poll::Pending }).await;
}

/// Runs CPU-heavy or blocking work on its own thread.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    let slot = Arc::new(Mutex::new(None));
    let (s, id) = (slot.clone(), current());
    std::thread::Builder::new().stack_size(256 << 10).spawn(move || { let r = catch_unwind(AssertUnwindSafe(f)); *s.lock().unwrap_or_else(|e| e.into_inner()) = Some(r); wake(id) })?;
    poll_fn(|_| match slot.lock().unwrap_or_else(|e| e.into_inner()).take() { Some(r) => Poll::Ready(r.map_err(|_| io::Error::other("blocking work panicked"))), None => Poll::Pending }).await
}

/// Buffers are lent only while bytes are in flight.
pub fn take_buf() -> Vec<u8> { rt(|r| r.bufs.borrow_mut().pop()).unwrap_or_else(|| Vec::with_capacity(4096)) }
pub fn give_buf(mut b: Vec<u8>) { if b.capacity() > 0 && b.capacity() <= 64 << 10 { b.clear(); rt(|r| { let mut p = r.bufs.borrow_mut(); if p.len() < 16 { p.push(b) } }) } }

/// A non-blocking socket, closed on drop.
pub struct Io(i32);
impl Drop for Io { fn drop(&mut self) { rt(|r| { let mut f = r.fds.borrow_mut(); if f[self.0 as usize].until > 0 { r.timed.set(r.timed.get() - 1) } f[self.0 as usize] = FREE; }); unsafe { libc::close(self.0); } } }
impl Io {
    pub fn new(fd: i32) -> io::Result<Self> {
        let io = rt(|r| { let mut f = r.fds.borrow_mut(); if f.len() <= fd as usize { f.resize(fd as usize + 1, FREE) } f[fd as usize] = FREE; Io(fd) });
        // Edge-triggered for both directions: every operation tries the syscall first and waits only on EAGAIN.
        let mut e = libc::epoll_event { events: (libc::EPOLLIN | libc::EPOLLOUT | libc::EPOLLRDHUP | libc::EPOLLET) as u32, u64: fd as u64 };
        sys(rt(|r| unsafe { libc::epoll_ctl(r.ep, libc::EPOLL_CTL_ADD, fd, &mut e) }))?;
        Ok(io)
    }
    pub fn fd(&self) -> i32 { self.0 }
    pub async fn connect(a: SocketAddr) -> io::Result<Self> {
        let io = Io::new(sys(unsafe { libc::socket(if a.is_ipv4() { libc::AF_INET } else { libc::AF_INET6 }, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) })?)?;
        nodelay(io.0);
        let r = unsafe { match a {
            SocketAddr::V4(v) => { let s = libc::sockaddr_in { sin_family: libc::AF_INET as _, sin_port: v.port().to_be(), sin_addr: libc::in_addr { s_addr: u32::from_ne_bytes(v.ip().octets()) }, sin_zero: [0; 8] }; libc::connect(io.0, (&raw const s).cast(), size_of_val(&s) as u32) }
            SocketAddr::V6(v) => { let s = libc::sockaddr_in6 { sin6_family: libc::AF_INET6 as _, sin6_port: v.port().to_be(), sin6_flowinfo: 0, sin6_addr: libc::in6_addr { s6_addr: v.ip().octets() }, sin6_scope_id: v.scope_id() }; libc::connect(io.0, (&raw const s).cast(), size_of_val(&s) as u32) }
        } };
        if r < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINPROGRESS) { return Err(io::Error::last_os_error()) }
        op(io.0, 5, false, || unsafe {
            let (mut e, mut l) = (0i32, 4u32); libc::getsockopt(io.0, libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut e).cast(), &mut l);
            if e != 0 { return Err(io::Error::from_raw_os_error(e)) }
            let mut sa: libc::sockaddr_storage = std::mem::zeroed(); let mut l = size_of_val(&sa) as u32;
            if libc::getpeername(io.0, (&raw mut sa).cast(), &mut l) == 0 { Ok(0) } else { Err(io::ErrorKind::WouldBlock.into()) }
        }).await?;
        Ok(io)
    }
    /// Appends what is available to `b`; 0 means the peer closed.
    pub async fn read(&self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> { op(self.0, secs, false, || recv(self.0, b)).await }
    /// Waits for the next request without holding a buffer. Shutdown ends the wait.
    pub async fn read_idle(&self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
        op(self.0, secs, true, || { let mut t = take_buf(); match recv(self.0, &mut t) { Ok(n) => { *b = t; Ok(n) } Err(e) => { give_buf(t); Err(e) } } }).await
    }
    pub async fn write(&self, a: &[u8], b: &[u8]) -> io::Result<()> { write_fd(self.0, a, b).await }
}
pub fn nodelay(fd: i32) { let one = 1i32; unsafe { libc::setsockopt(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, (&raw const one).cast(), 4); } }
fn recv(fd: i32, b: &mut Vec<u8>) -> io::Result<usize> {
    if b.capacity() - b.len() < 1024 { b.reserve(4096) }
    let (l, s) = (b.len(), b.spare_capacity_mut());
    // SAFETY: recv initialises the first n spare bytes.
    let n = unsafe { libc::recv(fd, s.as_mut_ptr().cast(), s.len(), 0) };
    if n < 0 { return Err(io::Error::last_os_error()) }
    unsafe { b.set_len(l + n as usize) }
    Ok(n as usize)
}
/// Sends two slices with as few syscalls as possible.
pub(crate) async fn write_fd(fd: i32, a: &[u8], b: &[u8]) -> io::Result<()> {
    let mut at = 0;
    while at < a.len() + b.len() {
        at += op(fd, 30, false, || {
            let (x, y) = (a.get(at..).unwrap_or(&[]), &b[at.saturating_sub(a.len())..]);
            let v = [libc::iovec { iov_base: x.as_ptr() as *mut _, iov_len: x.len() }, libc::iovec { iov_base: y.as_ptr() as *mut _, iov_len: y.len() }];
            let mut m: libc::msghdr = unsafe { std::mem::zeroed() }; m.msg_iov = v.as_ptr() as *mut _; m.msg_iovlen = 2;
            let n = unsafe { libc::sendmsg(fd, &m, libc::MSG_NOSIGNAL) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        }).await?;
    }
    Ok(())
}
pub(crate) async fn accept(fd: i32) -> io::Result<i32> { op(fd, 0, true, || sys(unsafe { libc::accept4(fd, std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC) }).map(|n| n as usize)).await.map(|n| n as i32) }

async fn op(fd: i32, secs: u32, idle: bool, mut f: impl FnMut() -> io::Result<usize>) -> io::Result<usize> {
    poll_fn(move |_| loop {
        match f() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return rt(|r| {
                let mut fds = r.fds.borrow_mut(); let w = &mut fds[fd as usize];
                if w.late { *w = FREE; return Poll::Ready(Err(io::ErrorKind::TimedOut.into())) }
                if idle && r.drain.get() > 0 { return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())) }
                if w.until == 0 && secs > 0 { w.until = r.now() + secs * 10; r.timed.set(r.timed.get() + 1) }
                w.task = r.cur.get(); w.idle = idle;
                Poll::Pending
            }),
            done => return rt(|r| { let w = &mut r.fds.borrow_mut()[fd as usize]; if w.until > 0 { r.timed.set(r.timed.get() - 1) } w.until = 0; w.late = false; Poll::Ready(done) }),
        }
    }).await
}

/// Latest-value broadcast for live updates. Waiting costs one u32.
#[derive(Default)]
pub struct Topic { seq: Cell<u64>, msg: RefCell<std::rc::Rc<[u8]>>, wait: RefCell<Vec<u32>> }
impl Topic {
    pub fn publish(&self, m: &[u8]) { *self.msg.borrow_mut() = m.into(); self.seq.set(self.seq.get() + 1); for id in self.wait.borrow_mut().drain(..) { wake(id) } }
    pub fn seq(&self) -> u64 { self.seq.get() }
    /// The newest message after `seen`, or None when the client left or the app is stopping.
    pub async fn next(&self, seen: &mut u64, out: &crate::http::Out) -> Option<std::rc::Rc<[u8]>> {
        let mut joined = false;
        poll_fn(|_| {
            if draining() || out.closed() { return Poll::Ready(None) }
            if self.seq.get() > *seen { *seen = self.seq.get(); return Poll::Ready(Some(self.msg.borrow().clone())) }
            if !joined { joined = true; self.wait.borrow_mut().push(current()) }
            out.watch();
            Poll::Pending
        }).await
    }
}
pub(crate) fn watch(fd: i32) { rt(|r| r.fds.borrow_mut()[fd as usize].task = r.cur.get()) }
