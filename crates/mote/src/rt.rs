//! One thread, one epoll, many tasks. A task is a boxed future; a socket remembers which task waits on it.
use crate::{http, sys};
pub use crate::topic::{Broadcast, Lagged, Topic};
use std::{any::Any, cell::{Cell, OnceCell, RefCell}, collections::VecDeque, future::{Future, poll_fn}, io, marker::PhantomData, net::{IpAddr, SocketAddr}, os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd}, panic::{AssertUnwindSafe, catch_unwind}, pin::Pin, sync::{Arc, Condvar, Mutex, OnceLock}, task::{Context, Poll, RawWaker, RawWakerVTable, Wake, Waker}, time::{Duration, Instant}};

#[path = "rt_groups.rs"]
pub(crate) mod groups;
#[doc(hidden)] pub use groups::{group, start_loop};

type Task = Pin<Box<dyn Future<Output = ()>>>;
const NONE: u32 = u32::MAX;
/// In `Rt::main`: the main future panicked.
const DIED: u32 = NONE - 1;
/// Who waits on a descriptor and until when (deciseconds since start, 0 for no limit).
#[derive(Clone, Copy)]
struct Wait { task: u32, until: u32, stream: u32, busy: bool, late: bool, disconnected: bool, registered: bool, /** See `dry`. */ dry: bool, urgent: bool }
const FREE: Wait = Wait { task: NONE, until: 0, stream: 0, busy: false, late: false, disconnected: false, registered: false, dry: false, urgent: false };
pub(crate) struct Rt {
    /// -1 once `run` has returned.
    ep: Cell<i32>, /** The task of the future given to `run`, until it ends. */ main: Cell<u32>, start: Instant, turn: Cell<Instant>, cur: Cell<u32>, spent: Cell<u32>, timed: Cell<usize>, next_io: Cell<u32>, live: Cell<usize>, drain: Cell<u32>, streams: Cell<u32>,
    tasks: RefCell<Vec<Option<Task>>>, queued: RefCell<Vec<bool>>, free: RefCell<Vec<u32>>, ready: RefCell<VecDeque<u32>>,
    fds: RefCell<Vec<Wait>>, /** In the order in which they end. */ sleeps: RefCell<Vec<(Instant, u32)>>, bufs: RefCell<Vec<Vec<u8>>>,
    /// Empty places for requests, each as large as its listener's largest route.
    slots: RefCell<Vec<Box<dyn Any>>>,
}
thread_local!(static RT: OnceCell<Rt> = const { OnceCell::new() });

thread_local! {
    static ENGINE: Cell<Option<&'static Engine>> = const { Cell::new(None) };
    static SHARED: Cell<bool> = const { Cell::new(false) };
    static LOOP_LIMIT: Cell<usize> = const { Cell::new(1) };
    static GRACE: Cell<u32> = const { Cell::new(4) };
    static END: Cell<CallbackList> = const { Cell::new([None; 8]) };
    #[cfg(all(test, not(miri)))]
    static FAIL_POLL: Cell<bool> = const { Cell::new(false) };
    static GROW: Cell<CallbackList> = const { Cell::new([None; 8]) };
}

type ReadIdle = fn(i32, bool, u32, &mut bool, &mut Vec<u8>) -> Poll<io::Result<usize>>;
pub(crate) struct Engine {
    pub serve: fn(std::net::TcpListener, Arc<http::Dispatch>) -> http::ServeFuture,
    pub start_job: fn(groups::Launch) -> io::Result<()>,
    pub enter: fn(i32),
    pub count: fn() -> Option<usize>,
    pub group_id: fn() -> Option<usize>,
    pub stopping: fn() -> Option<Instant>,
    pub wait_for_group: fn() -> bool,
    pub is_worker: fn() -> bool,
    pub leave: fn(),
    pub read_idle: ReadIdle,
    pub close_http: fn(i32),
    pub begin_turn: fn(Instant) -> Option<Instant>,
    pub before_wait: fn(Instant, Instant, i32) -> i32,
    pub after_wait: fn(Instant, Instant, &[sys::epoll_event], i32),
    pub signal: fn(),
    pub finish: fn(),
    pub concurrent_logs: fn() -> bool,
}
static LOG_MODE: OnceLock<fn() -> bool> = OnceLock::new();
pub(crate) fn engine() -> Option<&'static Engine> { ENGINE.try_with(Cell::get).ok().flatten() }
pub(crate) fn concurrent_logs() -> bool { LOG_MODE.get().is_some_and(|check| check()) }

/// Sets the most loops this process may run, 1 unless set and at most 64. Call it before [run].
/// Only the app raises it. More loops start as needed, and each has its own thread-local values.
/// Move limits, pending steps and other shared state into a static Mutex, inside LazyLock if needed.
/// Release the lock before awaiting.
/// With multiple listeners, use [http::serve_loops] on at most one. [http::serve_on] always serves on one loop.
/// If only one loop has started, it has to finish a slow handler's turn before it can grow. A single such turn starts
/// no loop, a second one within three seconds does. So does a tenth of a second of work without a rest. Long waits
/// for a CPU that other processes hold count as neither.
/// A connection with buffered pipelined requests stays on its current loop.
/// HTTP drains extra loops when their combined load over three seconds is below about 30% of one core.
pub fn loops(most: usize) {
    let most = most.clamp(1, 64);
    LOOP_LIMIT.set(most);
    let backend = (most > 1).then_some(&http::parallel::ENGINE);
    if let Some(backend) = backend { let _ = LOG_MODE.set(backend.concurrent_logs); }
    ENGINE.set(backend);
}
/// The loop limit, including before the first worker starts.
pub fn loop_limit() -> usize { LOOP_LIMIT.get() }
/// The number of running loops in this runtime's group. A new loop counts shortly before it can take connections.
pub fn running() -> usize { if active() { engine().and_then(|e| (e.count)()).unwrap_or(1) } else { 0 } }
fn active() -> bool { RT.try_with(|r| r.get().is_some_and(|r| r.ep.get() >= 0)).unwrap_or(false) }
/// Runs a callback once after this loop drops its tasks. Calls before [run] apply to all its loops.
pub fn on_end(f: fn()) { register(&END, f) }
/// Runs a callback on the primary loop before the second loop starts. May be called before [run].
pub fn on_grow(f: fn()) { register(&GROW, f) }
type CallbackList = [Option<fn()>; 8];
fn register(slot: &'static std::thread::LocalKey<Cell<CallbackList>>, f: fn()) {
    let mut fs = slot.get();
    if fs.iter().flatten().any(|&old| std::ptr::fn_addr_eq(old, f)) { return }
    *fs.iter_mut().find(|f| f.is_none()).expect("too many runtime callbacks (maximum 8 per hook)") = Some(f);
    slot.set(fs);
}
#[derive(Clone, Copy)]
struct Hooks { end: CallbackList, grow: CallbackList }
impl Hooks { const EMPTY: Self = Self { end: [None; 8], grow: [None; 8] }; }
fn callbacks() -> Hooks { Hooks { end: END.get(), grow: GROW.get() } }
fn inherit(hooks: Hooks) { END.set(hooks.end); GROW.set(hooks.grow); }
fn growing() {
    for f in GROW.get().into_iter().flatten() {
        if catch_unwind(f).is_err() { fatal("growth callback panicked") }
    }
}

pub(crate) fn shared() -> bool { SHARED.get() }
pub(crate) fn fatal(reason: &str) -> ! {
    crate::log::event("error", "HTTP loop failed", &[("error", crate::log::F::S(reason))]);
    // SAFETY: the error was written. Failed runtime state cannot run its destructors safely.
    unsafe { sys::_exit(1) }
}

/// The process budget a streamed body or file uses.
#[derive(Clone, Copy)]
pub enum Transfer { Upload, Download }
/// A place in a transfer budget, returned on drop on the owning loop.
pub struct TransferSlot(Transfer, PhantomData<*const ()>);
thread_local!(static TRANSFERS: [Cell<usize>; 2] = const { [Cell::new(0), Cell::new(0)] });
static SHARED_TRANSFERS: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
use std::sync::atomic::Ordering::Relaxed;
impl Transfer {
    /// Reserves a slot unless the number of transfers already reaches the limit.
    pub fn take(self, most: usize) -> Option<TransferSlot> {
        let kind = self as usize;
        let fits = if shared() { SHARED_TRANSFERS[kind].try_update(Relaxed, Relaxed, |n| (n < most).then_some(n + 1)).is_ok() }
            else { TRANSFERS.with(|ns| { let n = &ns[kind]; n.get() < most && { n.set(n.get() + 1); true } }) };
        if fits { Some(TransferSlot(self, PhantomData)) } else { None }
    }
}
impl Drop for TransferSlot {
    fn drop(&mut self) {
        let kind = self.0 as usize;
        if shared() { SHARED_TRANSFERS[kind].fetch_sub(1, Relaxed); }
        else { let _ = TRANSFERS.try_with(|ns| ns[kind].set(ns[kind].get() - 1)); }
    }
}
#[cfg(all(test, feature = "upload"))]
pub(crate) fn local_transfers(transfer: Transfer) -> usize { TRANSFERS.with(|ns| ns[transfer as usize].get()) }
fn share_limits() {
    if SHARED.replace(true) { return }
    crate::memory::share();
    TRANSFERS.with(|ns| {
        for (total, n) in SHARED_TRANSFERS.iter().zip(ns) { total.fetch_add(n.replace(0), Relaxed); }
    });
}

fn rt<T>(f: impl FnOnce(&Rt) -> T) -> T { RT.with(|r| f(r.get().expect("inside rt::run"))) }
impl Rt {
    #[inline(never)]
    fn compact(&self) {
        release_stack();
        // Smaller slots stay while there are connections. Without them the next small allocations would open new
        // pages, and one that lives long would keep those.
        self.slots.borrow_mut().retain(|s| size_of_val(&**s) <= 4096);
        let mut fds = self.fds.borrow_mut();
        let open = fds.iter().rposition(|w| w.registered).map_or(0, |i| i + 1);
        if fds.capacity() > open.max(16) * 2 {
            fds.truncate(open);
            fds.shrink_to(open.max(16));
        }
        // One timer of an hour would keep the room for all that a burst had set.
        self.sleeps.borrow_mut().shrink_to(16);
        let mut tasks = self.tasks.borrow_mut();
        let used = tasks.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
        if self.ready.borrow().is_empty() && tasks.capacity() > used.max(16) * 2 {
            tasks.truncate(used);
            tasks.shrink_to(used.max(16));
            let mut free = self.free.borrow_mut();
            free.retain(|id| (*id as usize) < used);
            free.shrink_to(16);
            let mut queued = self.queued.borrow_mut();
            queued.truncate(used);
            queued.shrink_to(16);
            self.ready.borrow_mut().shrink_to(16);
        }
        // Ask glibc to give pages back after the caches have released their memory.
        #[cfg(all(target_env = "gnu", not(miri)))]
        // SAFETY: a plain call that only gives free memory back.
        unsafe { sys::malloc_trim(0); }
    }
    fn now(&self) -> u32 { self.tick_at(Instant::now()) }
    fn tick_at(&self, at: Instant) -> u32 { (at.duration_since(self.start).as_millis() / 100) as u32 + 1 }
    fn push(&self, id: u32) { if let Some(q) = self.queued.borrow_mut().get_mut(id as usize) && !*q { *q = true; self.ready.borrow_mut().push_back(id) } }
}
pub(crate) fn compact_after_workers(no_clients: bool) {
    rt(|r| {
        if no_clients {
            *r.slots.borrow_mut() = Vec::new();
            *r.bufs.borrow_mut() = Vec::new();
        }
        r.compact();
    });
}
/// Gives back the pages of the main thread's stack that deeper calls have used, for example to move a large future.
#[inline(never)]
fn release_stack() {
    const DEEP: usize = 1000 << 10;
    let here = 0u8;
    // SAFETY: both only return a number.
    if cfg!(miri) || unsafe { sys::gettid() } != std::process::id() as i32 { return }
    // SAFETY: sysconf only returns a number.
    let page = unsafe { sys::sysconf(sys::_SC_PAGESIZE) } as usize;
    // Less a page for the frame of madvise itself.
    let end = ((&raw const here).addr() & !(page - 1)) - page;
    // SAFETY: the stack grows down, so nothing below this frame is in use, and signals are handled on this thread
    // only before or after the call. Linux keeps other mappings 1 MB away from the end of the main stack, so the
    // range holds that stack alone. Where nothing is mapped the call does nothing.
    unsafe { sys::madvise(std::ptr::without_provenance_mut(end - DEEP), DEEP, sys::MADV_DONTNEED); }
}
fn sys(r: i32) -> io::Result<i32> { if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) } }
fn owned_fd(r: i32) -> io::Result<OwnedFd> {
    let fd = sys(r)?;
    // SAFETY: all callers pass the result of a syscall that creates a fresh descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Wakes a task by id on the current runtime. For cross-thread wakes, clone the polling context's waker.
pub fn wake(id: u32) { rt(|r| r.push(id)) }
/// The running task's id, to be handed to `wake` on this runtime later.
pub fn current() -> u32 { rt(|r| r.cur.get()) }
pub(crate) fn turn_elapsed() -> Duration { rt(|r| r.turn.get().elapsed()) }
/// Requests the same group shutdown as SIGTERM. Call only inside [run], on any loop.
/// On a running loop, [draining] becomes true on a later turn.
pub fn stop() {
    assert!(active(), "inside rt::run");
    let backend = engine();
    if draining() {
        // A retiring worker's end hooks run after its last turn, while the group can still be active.
        shutdown(backend);
    } else {
        // Growth hooks hold the group lock. A retiring worker must poll this task before leaving.
        let live = live();
        spawn(async move { let _live = live; shutdown(backend); });
    }
}
/// Whether shutdown has begun.
pub fn draining() -> bool { rt(|r| r.drain.get() > 0) }
#[cfg(all(test, not(miri)))]
pub(crate) fn fail_poll() { FAIL_POLL.set(true); }
#[cfg(all(test, not(miri)))]
pub(crate) fn stop_before_epoll() { shutdown(engine()); }
#[cfg(all(test, not(miri)))]
pub(crate) fn drain_before_epoll(fd: i32) {
    assert!(dry(fd));
    assert!(peek(fd).is_ok_and(|n| n > 0));
    if let Some(e) = engine() { (e.signal)() }
    begin_drain(Instant::now());
}
fn begin_drain(at: Instant) {
    rt(|r| {
        if r.drain.get() > 0 { return }
        r.drain.set((at.saturating_duration_since(r.start).as_millis() / 100) as u32 + 1);
        // Input can arrive after the last epoll wait. Let idle readers check before they close.
        for w in r.fds.borrow_mut().iter_mut().filter(|w| w.registered) { w.dry = false; }
        wake_all();
    });
}
pub(crate) fn ready_except(task: u32) -> bool { rt(|r| r.ready.borrow().iter().any(|&id| id != task)) }
pub(crate) fn wake_all() { rt(|r| for id in 0..r.tasks.borrow().len() { r.push(id as u32) }) }
pub(crate) fn epoll() -> i32 { rt(|r| r.ep.get()) }
pub(crate) fn unwatch(ep: i32, fd: i32) -> io::Result<i32> {
    // SAFETY: DEL doesn't inspect its last argument. The caller keeps both descriptors open.
    sys(unsafe { sys::epoll_ctl(ep, sys::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) })
}

/// Route readiness through the loop's own epoll descriptor number. It cannot be reused while a
/// result from epoll_wait is pending, even if another loop has already closed the listener.
pub(crate) fn watch_listener(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    let ep = epoll();
    let mut event = sys::epoll_event { events: sys::EPOLLIN | sys::EPOLLET | sys::EPOLLEXCLUSIVE, u64: ep as u64 };
    // SAFETY: this loop owns ep and fd is borrowed through the call.
    sys(unsafe { sys::epoll_ctl(ep, sys::EPOLL_CTL_ADD, fd.as_raw_fd(), &mut event) })?;
    rt(|r| {
        let task = r.cur.get();
        let mut fds = r.fds.borrow_mut();
        if fds.len() <= ep as usize { fds.resize(ep as usize + 1, FREE) }
        fds[ep as usize] = Wait { task, registered: true, ..FREE };
    });
    Ok(())
}
pub(crate) fn clear_listener_watch() {
    rt(|r| {
        if let Some(w) = r.fds.borrow_mut().get_mut(r.ep.get() as usize) { *w = FREE; }
    });
}

struct WakeChannel {
    fd: OwnedFd,
    // The address of the owner's TLS slot is unique while this channel is live.
    owner: usize,
    remote: OnceLock<Arc<Mutex<Remote>>>,
}
pub(crate) struct Remote {
    fd: Option<i32>, pending: Vec<u32>, batches: Vec<u64>,
    #[cfg(test)] pub(crate) rings: usize,
}
impl WakeChannel {
    fn remote(&self) -> &Arc<Mutex<Remote>> {
        self.remote.get_or_init(|| Arc::new(Mutex::new(Remote { fd: Some(self.fd.as_raw_fd()), pending: Vec::new(), batches: Vec::new(), #[cfg(test)] rings: 0 })))
    }
    fn drain(&self) {
        let remote = self.remote.get().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
        let mut count = 0u64;
        // SAFETY: fd is an open eventfd and count is writable for eight bytes.
        unsafe { sys::read(self.fd.as_raw_fd(), (&raw mut count).cast(), 8); }
        if let Some(mut remote) = remote {
            for id in remote.pending.drain(..) { wake(id) }
            for (at, mut bits) in std::mem::take(&mut remote.batches).into_iter().enumerate() {
                while bits != 0 {
                    wake((at as u32 * 64) + bits.trailing_zeros());
                    bits &= bits - 1;
                }
            }
        }
    }
}
impl Drop for WakeChannel {
    fn drop(&mut self) {
        if let Some(remote) = self.remote.get() {
            // Serialize invalidation with writes before OwnedFd closes the descriptor.
            remote.lock().unwrap_or_else(|e| e.into_inner()).fd = None;
        }
    }
}
fn ring(remote: &mut Remote, fd: i32) {
    #[cfg(test)] { remote.rings += 1; }
    let _ = remote;
    let one = 1u64;
    // SAFETY: the lock keeps fd open through the write and one is an initialized eight-byte value.
    while unsafe { sys::write(fd, (&raw const one).cast(), 8) } < 0
        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {}
}
fn send_wake(remote: &Mutex<Remote>, id: u32) {
    let mut remote = remote.lock().unwrap_or_else(|e| e.into_inner());
    let Some(fd) = remote.fd else { return };
    if remote.pending.is_empty() && remote.batches.is_empty() { ring(&mut remote, fd) }
    remote.pending.push(id);
}
pub(crate) fn wake_many(remote: &Mutex<Remote>, ids: impl Iterator<Item = u32>) {
    let mut remote = remote.lock().unwrap_or_else(|e| e.into_inner());
    let Some(fd) = remote.fd else { return };
    let quiet = remote.pending.is_empty() && remote.batches.is_empty();
    for id in ids {
        // A busy receiver needs each task id only once across any number of publishes.
        let at = id as usize / 64;
        if remote.batches.len() <= at { remote.batches.resize(at + 1, 0) }
        remote.batches[at] |= 1 << (id % 64);
    }
    if quiet && !remote.batches.is_empty() { ring(&mut remote, fd) }
}

pub(crate) fn loop_owner() -> usize { RT.try_with(|r| std::ptr::from_ref(r).addr()).unwrap_or(0) }
thread_local!(static WAKE_CHANNEL: Cell<*const WakeChannel> = const { Cell::new(std::ptr::null()) });
struct ActiveWake<'a>(&'a WakeChannel);
impl<'a> ActiveWake<'a> {
    fn set(channel: &'a WakeChannel) -> Self {
        WAKE_CHANNEL.set(std::ptr::from_ref(channel));
        Self(channel)
    }
}
impl Drop for ActiveWake<'_> {
    fn drop(&mut self) {
        debug_assert_eq!(WAKE_CHANNEL.get(), std::ptr::from_ref(self.0));
        WAKE_CHANNEL.set(std::ptr::null());
    }
}
pub(crate) fn loop_remote() -> Arc<Mutex<Remote>> {
    let channel = WAKE_CHANNEL.get();
    assert!(!channel.is_null(), "inside rt::run");
    // SAFETY: ActiveWake borrows the channel and clears this same-thread pointer before the channel drops.
    unsafe { &*channel }.remote().clone()
}

struct BorrowedWake<'a> { channel: &'a WakeChannel, id: u32 }
struct OwnedWake { remote: Arc<Mutex<Remote>>, id: u32 }
impl Wake for OwnedWake {
    fn wake(self: Arc<Self>) { self.wake_by_ref() }
    fn wake_by_ref(self: &Arc<Self>) { send_wake(&self.remote, self.id) }
}
unsafe fn clone_borrowed(p: *const ()) -> RawWaker {
    // SAFETY: the original waker only lives within the poll, where this BorrowedWake is valid.
    let w = unsafe { &*p.cast::<BorrowedWake<'_>>() };
    RawWaker::from(Arc::new(OwnedWake { remote: w.channel.remote().clone(), id: w.id }))
}
unsafe fn wake_borrowed(p: *const ()) {
    // SAFETY: the original waker only lives within the poll, where this BorrowedWake is valid.
    let w = unsafe { &*p.cast::<BorrowedWake<'_>>() };
    if RT.try_with(|r| std::ptr::from_ref(r).addr() == w.channel.owner).unwrap_or(false) { wake(w.id) }
    else { send_wake(w.channel.remote(), w.id) }
}
static VT: RawWakerVTable = RawWakerVTable::new(clone_borrowed, wake_borrowed, wake_borrowed, |_| {});

/// Runs `f` as a task of its own on this thread. Shutdown does not wait for it unless it holds a [`live`] guard.
pub fn spawn(f: impl Future<Output = ()> + 'static) { spawn_task(Box::pin(f)); }
pub(crate) fn spawn_id(f: impl Future<Output = ()> + 'static) -> u32 { spawn_task(Box::pin(f)) }

// The queue operations are the same for every future type.
#[inline(never)]
fn spawn_task(t: Task) -> u32 {
    rt(|r| {
        let id = r.free.borrow_mut().pop().unwrap_or_else(|| { r.tasks.borrow_mut().push(None); r.queued.borrow_mut().push(false); r.tasks.borrow().len() as u32 - 1 });
        r.tasks.borrow_mut()[id as usize] = Some(t);
        r.push(id);
        id
    })
}
/// Counts work that shutdown waits for.
pub struct Live(());
pub fn live() -> Live { rt(|r| r.live.set(r.live.get() + 1)); Live(()) }
impl Drop for Live { fn drop(&mut self) { rt(|r| r.live.set(r.live.get() - 1)) } }

struct LoopFds { ep: OwnedFd, signals: OwnedFd, wake: OwnedFd }
impl LoopFds {
    fn open(block: bool) -> io::Result<Self> {
        // SAFETY: the signal syscalls receive a mask initialized by sigemptyset.
        let fds = unsafe {
            let mut set = std::mem::zeroed(); sys::sigemptyset(&mut set); sys::sigaddset(&mut set, sys::SIGTERM); sys::sigaddset(&mut set, sys::SIGINT);
            if block { sys::sigprocmask(sys::SIG_BLOCK, &set, std::ptr::null_mut()); }
            Self { ep: owned_fd(sys::epoll_create1(sys::SOCK_CLOEXEC))?, signals: owned_fd(sys::signalfd(-1, &set, sys::SOCK_CLOEXEC | sys::SOCK_NONBLOCK))?, wake: owned_fd(sys::eventfd(0, sys::SOCK_CLOEXEC | sys::SOCK_NONBLOCK))? }
        };
        for fd in [fds.signals.as_raw_fd(), fds.wake.as_raw_fd()] {
            let mut e = sys::epoll_event { events: sys::EPOLLIN, u64: fd as u64 };
            // SAFETY: the descriptors and event are valid until this function returns.
            sys(unsafe { sys::epoll_ctl(fds.ep.as_raw_fd(), sys::EPOLL_CTL_ADD, fd, &mut e) })?;
        }
        Ok(fds)
    }
}

/// Set the time in seconds for live work to finish on shutdown, clamped to 1..=60.
/// Call before [run]. Its workers inherit the same deadline. The default is four seconds.
pub fn shutdown_grace(seconds: u32) {
    assert!(!active(), "call shutdown_grace before rt::run");
    GRACE.set(seconds.clamp(1, 60));
}
// Allow for timer rounding, scheduling delay and worker cleanup after the drain.
pub(crate) fn join_grace() -> Duration { Duration::from_secs(u64::from(GRACE.get()) + 2) }

/// Runs until SIGTERM or SIGINT, then lets live work finish for up to [shutdown_grace].
/// If `main` panics, it shuts down in the same way and returns an error. A panic in any other task ends only that task.
/// A thread can call it once.
pub fn run(main: impl Future<Output = ()> + 'static) -> io::Result<()> { run_with(LoopFds::open(true)?, Box::pin(main)) }
#[inline(always)]
fn run_with(fds: LoopFds, main: Task) -> io::Result<()> {
    // The caller can reuse the stack space that held the main future before it was boxed.
    let mut evs = [sys::epoll_event { events: 0, u64: 0 }; 64];
    run_loop(fds, main, &mut evs)
}
#[inline(never)]
fn run_loop(fds: LoopFds, main: Task, evs: &mut [sys::epoll_event; 64]) -> io::Result<()> {
    crate::log::guard_panics();
    let (ep, sfd, wfd) = (fds.ep.as_raw_fd(), fds.signals.as_raw_fd(), fds.wake.as_raw_fd());
    let channel = WakeChannel { fd: fds.wake, owner: RT.with(|r| std::ptr::from_ref(r).addr()), remote: OnceLock::new() };
    let start = Instant::now();
    install_runtime(ep, start)?;
    let _active = ActiveWake::set(&channel);
    let backend = engine();
    if let Some(e) = backend { (e.enter)(wfd) }
    let main = spawn_task(main);
    // A worker only retires when its future panics.
    if !backend.is_some_and(|e| (e.is_worker)()) { rt(|r| r.main.set(main)) }
    let mut swept = 0;
    let mut needs_compact = true;
    let mut turn = Instant::now();
    let result = loop {
        if let Some(e) = backend && shared() {
            if let Some(at) = (e.stopping)() && !draining() { (e.signal)(); begin_drain(at) }
            if let Some(at) = (e.begin_turn)(turn) { begin_drain(at) }
        }
        let ready = rt(|r| { r.turn.set(turn); r.ready.borrow().len() });
        // Also after work that a timer woke, such as closing idle database connections.
        needs_compact |= ready > 0;
        if ready > 0 { poll_tasks(&channel, ready); }
        crate::log::flush();
        let before = Instant::now();
        let (now, drain, live) = rt(|r| (r.tick_at(before), r.drain.get(), r.live.get()));
        if drain > 0 && (live == 0 && !backend.is_some_and(|e| (e.wait_for_group)()) || now > drain.saturating_add(GRACE.get() * 10)) { break Ok(()) }
        let wait = rt(|r| {
            if !r.ready.borrow().is_empty() { return 0 }
            let next = r.sleeps.borrow().first().map(|s| i32::try_from(s.0.saturating_duration_since(before).as_millis() + 1).unwrap_or(i32::MAX));
            let tick = if drain > 0 { Some(100) } else if !r.bufs.borrow().is_empty() || needs_compact { Some(1000) } else { None };
            let io = (r.timed.get() > 0).then(|| {
                let at = u64::from(r.next_io.get() - 1) * 100;
                i32::try_from(u128::from(at).saturating_sub(before.duration_since(r.start).as_millis())).unwrap_or(i32::MAX)
            });
            next.into_iter().chain(tick).chain(io).min().unwrap_or(-1)
        });
        let wait = backend.map_or(wait, |e| {
            let wait = (e.before_wait)(turn, before, wait);
            // Growth hooks can queue work after the timeout was chosen.
            if wait != 0 && rt(|r| !r.ready.borrow().is_empty()) { 0 } else { wait }
        });
        #[cfg(all(test, not(miri)))]
        let ep = if FAIL_POLL.replace(false) { -1 } else { ep };
        // SAFETY: evs holds room for all 64 events, and ep belongs to this loop or is the invalid test descriptor.
        let n = unsafe { sys::epoll_wait(ep, evs.as_mut_ptr(), 64, wait) };
        if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted { break Err(io::Error::last_os_error()) }
        turn = Instant::now();
        let n = n.max(0) as usize;
        if let Some(e) = backend { (e.after_wait)(before, turn, &evs[..n], wfd) }
        for e in &evs[..n] {
            let fd = e.u64 as i32;
            if fd == wfd { channel.drain() }
            else if fd == sfd { read_signal(sfd, backend) }
            else { rt(|r| { let mut fds = r.fds.borrow_mut(); let w = &mut fds[fd as usize];
                w.disconnected |= e.events & (sys::EPOLLRDHUP | sys::EPOLLHUP | sys::EPOLLERR) != 0;
                w.urgent |= e.events & sys::EPOLLPRI != 0;
                w.dry = false;
                r.push(w.task) }) }
        }
        rt(|r| {
            let mut sleeps = r.sleeps.borrow_mut();
            if sleeps.first().is_some_and(|s| s.0 <= turn) { let ended = sleeps.partition_point(|s| s.0 <= turn); for (_, id) in sleeps.drain(..ended) { r.push(id) } }
            // Even a small empty buffer can keep a page of the heap in an idle app.
            if sleeps.is_empty() && sleeps.capacity() > 0 { *sleeps = Vec::new() }
            drop(sleeps);
            let now = r.tick_at(turn);
            if r.timed.get() > 0 && now >= r.next_io.get() {
                let mut next = u32::MAX;
                for w in r.fds.borrow_mut().iter_mut().filter(|w| w.until > 0) {
                    if now >= w.until {
                        w.until = 0; w.late = true; r.timed.set(r.timed.get() - 1); r.push(w.task);
                    } else { next = next.min(w.until); }
                }
                r.next_io.set(next);
            }
            if now >= swept + 10 {
                swept = now;
                // A quiet second gives the spare buffers back.
                if n == 0 {
                    *r.bufs.borrow_mut() = Vec::new();
                    if needs_compact {
                        r.compact();
                        crate::log::release_buffer();
                        needs_compact = false;
                    }
                }
            }
        });
    };
    if let Err(e) = &result && (shared() || running() > 1) { fatal(&e.to_string()) }
    drop_tasks();
    run_end_hooks();
    drop_tasks();
    // A worker can retire without another epoll wait. Its end hooks can also raise a signal.
    if backend.is_some_and(|e| (e.is_worker)()) { read_signal(sfd, backend) }
    if let Some(e) = backend { (e.finish)() }
    crate::log::flush();
    if let Some(e) = backend { (e.leave)(); SHARED.set(false) }
    let died = rt(|r| { r.ep.set(-1); r.main.get() == DIED });
    if died { Err(io::Error::other("the main task panicked")) } else { result }
}

#[inline(never)]
fn poll_tasks(channel: &WakeChannel, ready: usize) {
    for _ in 0..ready {
        let Some(id) = rt(|r| r.ready.borrow_mut().pop_front()) else { break };
        let Some(mut t) = rt(|r| { r.queued.borrow_mut()[id as usize] = false; r.cur.set(id); r.spent.set(0); r.tasks.borrow_mut()[id as usize].take() }) else { continue };
        let borrowed = BorrowedWake { channel, id };
        // SAFETY: w is dropped before borrowed. Its clone callback creates an owned waker.
        let w = unsafe { Waker::from_raw(RawWaker::new((&raw const borrowed).cast(), &VT)) };
        match catch_unwind(AssertUnwindSafe(|| t.as_mut().poll(&mut Context::from_waker(&w)))) {
            Ok(Poll::Pending) => rt(|r| r.tasks.borrow_mut()[id as usize] = Some(t)),
            done => { if done.is_err() { crate::log::event("error", "task panicked", &[]) } let _ = catch_unwind(AssertUnwindSafe(|| drop(t))); rt(|r| r.free.borrow_mut().push(id)); ended(id, done.is_err()) }
        }
    }
}

/// An app without its main work would look healthy and do nothing, so it stops for its supervisor to start it again.
fn ended(id: u32, panicked: bool) {
    if rt(|r| r.main.get()) != id { return }
    rt(|r| r.main.set(if panicked { DIED } else { NONE }));
    if panicked { shutdown(engine()) }
}

#[cold]
#[inline(never)]
fn run_end_hooks() {
    for f in END.replace([None; 8]).into_iter().flatten() {
        if catch_unwind(f).is_err() {
            if shared() || running() > 1 { fatal("runtime end callback panicked") }
            crate::log::event("error", "runtime end callback panicked", &[]);
        }
    }
}

// Keep the temporary Rt used by OnceCell::set out of the running loop's frame.
#[inline(never)]
fn install_runtime(ep: i32, start: Instant) -> io::Result<()> {
    RT.with(|r| r.set(Rt { ep: Cell::new(ep), main: Cell::new(NONE), start, turn: Cell::new(start), cur: Cell::new(NONE), spent: Cell::new(0), timed: Cell::new(0), next_io: Cell::new(0), live: Cell::new(0), drain: Cell::new(0), streams: Cell::new(0), tasks: RefCell::default(), queued: RefCell::default(), free: RefCell::default(), ready: RefCell::default(), fds: RefCell::default(), sleeps: RefCell::default(), bufs: RefCell::default(), slots: RefCell::default() }).map_err(|_| io::Error::other("a thread can call rt::run only once")))
}

fn read_signal(fd: i32, backend: Option<&Engine>) {
    // SAFETY: this buffer holds one full signalfd record; fd belongs to this loop.
    let mut i: sys::signalfd_siginfo = unsafe { std::mem::zeroed() };
    if unsafe { sys::read(fd, (&raw mut i).cast(), size_of_val(&i)) } > 0 { shutdown(backend) }
}

fn shutdown(backend: Option<&Engine>) {
    if let Some(e) = backend { (e.signal)() }
    begin_drain(Instant::now());
}

fn drop_tasks() {
    // Drop these on their loop while its runtime is still available. Destructors may still spawn.
    rt(|r| r.free.borrow_mut().clear());
    let mut id = 0;
    while let Some(t) = rt(|r| r.tasks.borrow_mut().get_mut(id).map(Option::take)) {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(t)));
        id += 1;
    }
}

pub async fn sleep(d: Duration) {
    let Some(at) = Instant::now().checked_add(d) else { return std::future::pending().await };
    let mut set = Sleep(at, NONE);
    poll_fn(|_| set.poll()).await
}
/// An entry in the list of sleeps, which goes with it: a dropped limit of an hour would stay for that hour.
/// Most start last and are dropped among the last, so little moves.
struct Sleep(Instant, u32);
impl Sleep {
    fn poll(&mut self) -> Poll<()> {
        if Instant::now() >= self.0 { return Poll::Ready(()) }
        // Again when another task took over the future.
        let task = rt(|r| r.cur.get());
        if self.1 != task { *self = Self(self.0, task); self.list(true) }
        Poll::Pending
    }
    #[inline(never)]
    fn list(&self, start: bool) {
        // Dropped after the end of its thread's runtime it has no entry either.
        let _ = RT.try_with(|r| if let Some(r) = r.get() {
            let (mut all, own) = (r.sleeps.borrow_mut(), (self.0, self.1));
            let at = all.partition_point(|s| *s < own);
            // Two with the same time and task are as good as one another. One that has ended is no longer there.
            if start { all.insert(at, own) } else if all.get(at) == Some(&own) { all.remove(at); }
        });
    }
}
impl Drop for Sleep { fn drop(&mut self) { if self.1 != NONE { self.list(false) } } }

/// Runs `f` for at most `d`. After that it is dropped, and the result is an error of kind `TimedOut`. Around a whole call to
/// another service it bounds the lookup, the connection, TLS and the reply together, however slowly each of them goes on.
pub fn timeout<T>(d: Duration, f: impl Future<Output = T>) -> impl Future<Output = io::Result<T>> { Limited(sleep(d), f) }
/// Written out, because an async fn would keep `f` twice: as its argument and where it pins it.
struct Limited<S, F>(S, F);
impl<S: Future<Output = ()>, F: Future> Future for Limited<S, F> {
    type Output = io::Result<F::Output>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: the two fields are pinned as the whole is. They are never moved, and Limited has no Drop.
        let (end, f) = unsafe { let s = self.get_unchecked_mut(); (Pin::new_unchecked(&mut s.0), Pin::new_unchecked(&mut s.1)) };
        // First, because work that always finds something to do would never let it have its turn.
        if end.poll(cx).is_ready() { return Poll::Ready(Err(io::ErrorKind::TimedOut.into())) }
        f.poll(cx).map(Ok)
    }
}

/// Runs CPU-heavy or blocking work on another thread. At most 16 calls run at a time in the process; the others wait
/// their turn, oldest first. A call that is dropped before its turn never runs.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> io::Result<T> { WORK.run(f).await }

type Job = Box<dyn FnOnce() + Send>;
/// The jobs without a thread, the number of threads, and whether one of them waits for a job that nobody has promised it.
/// They end when there is nothing left to do, the last one after LINGER, which is gone before a quiet second is over.
struct Work(Mutex<(VecDeque<Job>, usize, bool)>, Condvar);
static WORK: Work = Work::new();
const THREADS: usize = 16;
const LINGER: Duration = Duration::from_millis(if cfg!(test) { 2 } else { 250 });
impl Work {
    const fn new() -> Self { Work(Mutex::new((VecDeque::new(), 0, false)), Condvar::new()) }
    fn state(&self) -> std::sync::MutexGuard<'_, (VecDeque<Job>, usize, bool)> { self.0.lock().unwrap_or_else(|e| e.into_inner()) }
    fn add(&'static self, job: Job) -> io::Result<()> {
        let mut s = self.state();
        s.0.push_back(job);
        // The next job finds nobody waiting, so two never count on the same thread.
        if std::mem::take(&mut s.2) { self.1.notify_one() }
        else if s.1 < THREADS {
            match std::thread::Builder::new().stack_size(256 << 10).spawn(|| self.work()) {
                Ok(_) => s.1 += 1,
                Err(e) if s.1 == 0 => { let job = s.0.pop_back(); drop(s); drop(job); return Err(e) }
                // The threads there are will come to it.
                Err(_) => {}
            }
        }
        Ok(())
    }
    fn work(&self) {
        loop {
            let mut s = self.state();
            if s.0.is_empty() && !s.2 {
                s.2 = true;
                // Whoever adds a job takes the mark away. Another thread may have done that job already.
                s = self.1.wait_timeout_while(s, LINGER, |s| s.2).unwrap_or_else(|e| e.into_inner()).0;
                s.2 = false;
            }
            let Some(job) = s.0.pop_front() else { s.1 -= 1; if s.1 == 0 { s.0 = VecDeque::new() } return };
            drop(s);
            // What it owns may panic when it is dropped, and the thread must still be counted.
            let _ = catch_unwind(AssertUnwindSafe(job));
        }
    }
    async fn run<T: Send + 'static>(&'static self, f: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
        let slot = Arc::new(Mutex::new((None, None::<Waker>)));
        let mut start = Some(f);
        poll_fn(|cx| {
            let mut state = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = state.0.take() { return Poll::Ready(r) }
            if state.1.as_ref().is_none_or(|w| !w.will_wake(cx.waker())) { state.1 = Some(cx.waker().clone()) }
            if let Some(f) = start.take() {
                let s = Arc::downgrade(&slot);
                self.add(Box::new(move || {
                    if s.strong_count() == 0 { return }
                    let result = catch_unwind(AssertUnwindSafe(f)).map_err(|_| io::Error::other("blocking work panicked"));
                    let Some(s) = s.upgrade() else { return };
                    let waker = {
                        let mut state = s.lock().unwrap_or_else(|e| e.into_inner());
                        state.0 = Some(result);
                        state.1.take()
                    };
                    if let Some(waker) = waker { waker.wake() }
                }))?;
            }
            Poll::Pending
        }).await
    }
}

/// An empty place for a future, from the spares if there is one of its type.
pub(crate) fn take_slot<F: 'static>() -> Pin<Box<Option<F>>> {
    let spare = rt(|r| {
        let mut slots = r.slots.borrow_mut();
        let i = slots.iter().rposition(|s| s.is::<Option<F>>())?;
        slots.remove(i).downcast::<Option<F>>().ok()
    });
    spare.map_or_else(|| Box::pin(None), Box::into_pin)
}
pub(crate) fn give_slot<F: 'static>(mut slot: Pin<Box<Option<F>>>) {
    slot.as_mut().set(None);
    // SAFETY: the future has been dropped in place, and None may move.
    let slot = unsafe { Pin::into_inner_unchecked(slot) };
    rt(|r| {
        let mut slots = r.slots.borrow_mut();
        if slots.len() == 8 { slots.remove(0); }
        slots.push(slot);
    });
}
/// For when the last connection has closed.
pub(crate) fn drop_slots() { rt(|r| *r.slots.borrow_mut() = Vec::new()) }
/// Buffers are lent only while bytes are in flight.
pub fn take_buf() -> Vec<u8> { rt(|r| r.bufs.borrow_mut().pop()).unwrap_or_else(|| Vec::with_capacity(4096)) }
pub fn give_buf(b: Vec<u8>) {
    // First, so that one which is freed below is wiped too.
    #[cfg(feature = "scrub")]
    let b = wipe(b);
    keep_buf(b)
}
/// For a buffer that nothing was read into.
fn keep_buf(mut b: Vec<u8>) { if b.capacity() > 0 && b.capacity() <= KEPT { b.clear(); rt(|r| { let mut p = r.bufs.borrow_mut(); if p.len() < 16 { p.push(b) } }) } }
/// Wiping touches every page of a buffer, so with `scrub` large ones are not kept.
const KEPT: usize = if cfg!(feature = "scrub") { 16 << 10 } else { 64 << 10 };
/// All of the capacity and not only the length, which says nothing about what was there: `drain` and `clear` leave it.
#[cfg(feature = "scrub")]
fn wipe(mut b: Vec<u8>) -> Vec<u8> {
    b.clear();
    let room = b.spare_capacity_mut();
    let at = room.as_mut_ptr();
    // SAFETY: the spare capacity may be written, and any byte is a valid MaybeUninit<u8>.
    unsafe { at.write_bytes(0, room.len()) };
    // SAFETY: no instructions. The compiler has to assume that they read the memory, so it cannot leave the writes out,
    // also when the buffer is freed next.
    #[cfg(not(miri))]
    unsafe { std::arch::asm!("/* {0} */", in(reg) at, options(nostack, preserves_flags, readonly)) };
    b
}

/// A non-blocking socket, closed on drop. It belongs to the runtime of the thread that made it.
pub struct Io(i32, PhantomData<*const ()>);
impl Io {
    fn unregister(&self) {
        // At the end of the thread the runtime may be gone already.
        let _ = RT.try_with(|r| if let Some(r) = r.get() {
            let w = std::mem::replace(&mut r.fds.borrow_mut()[self.0 as usize], FREE);
            if w.until > 0 { r.timed.set(r.timed.get() - 1) }
            // Closing alone does not end the reports while a duplicate of the descriptor exists.
            let _ = unwatch(r.ep.get(), self.0);
        });
    }
}
impl Drop for Io {
    fn drop(&mut self) {
        self.unregister();
        // SAFETY: this Io owns the descriptor and never uses it again.
        unsafe { sys::close(self.0); }
    }
}
impl Io {
    /// Takes over a socket that is already in non-blocking mode.
    pub fn new(fd: OwnedFd) -> io::Result<Self> {
        Self::register(&fd, sys::EPOLLIN | sys::EPOLLOUT | sys::EPOLLRDHUP | sys::EPOLLPRI | sys::EPOLLET)?;
        Ok(Self(fd.into_raw_fd(), PhantomData))
    }
    pub(crate) fn listener(fd: OwnedFd) -> io::Result<Self> {
        Self::retry_listener(fd).map_err(|(e, _)| e)
    }
    pub(crate) fn retry_listener(fd: OwnedFd) -> Result<Self, (io::Error, OwnedFd)> {
        match Self::register(&fd, sys::EPOLLIN | sys::EPOLLET | sys::EPOLLEXCLUSIVE) {
            Ok(()) => Ok(Self(fd.into_raw_fd(), PhantomData)),
            Err(e) => Err((e, fd)),
        }
    }
    /// Removes the socket from this runtime and returns its owned descriptor.
    pub fn into_fd(self) -> OwnedFd {
        let this = std::mem::ManuallyDrop::new(self);
        this.unregister();
        // SAFETY: this owns the descriptor and ManuallyDrop prevents a second owner from closing it.
        unsafe { OwnedFd::from_raw_fd(this.0) }
    }
    fn register(fd: &OwnedFd, events: u32) -> io::Result<()> {
        let fd = fd.as_raw_fd();
        let mut e = sys::epoll_event { events, u64: fd as u64 };
        // Register with epoll before taking the descriptor so a failed add leaves any old watch alone.
        rt(|r| {
            // SAFETY: this loop owns its epoll descriptor and fd and e stay live through the call.
            sys(unsafe { sys::epoll_ctl(r.ep.get(), sys::EPOLL_CTL_ADD, fd, &mut e) })?;
            let mut f = r.fds.borrow_mut();
            if f.len() <= fd as usize { f.resize(fd as usize + 1, FREE) }
            f[fd as usize] = Wait { registered: true, ..FREE };
            Ok(())
        })
    }
    pub(crate) fn fd(&self) -> i32 { self.0 }
    pub async fn connect(a: SocketAddr) -> io::Result<Self> {
        let io = Self::start_connect(a)?;
        let mut first = true;
        poll_fn(|_| io.poll_connect(50, &mut first)).await?;
        Ok(io)
    }
    pub(crate) fn start_connect(a: SocketAddr) -> io::Result<Self> {
        let io = Io::new(socket(if a.is_ipv4() { sys::AF_INET } else { sys::AF_INET6 })?)?;
        nodelay(io.0);
        let r = unsafe { match a {
            SocketAddr::V4(v) => { let s = sys::sockaddr_in { family: sys::AF_INET as _, port: v.port().to_be(), addr: u32::from_ne_bytes(v.ip().octets()), zero: [0; 8] }; sys::connect(io.0, (&raw const s).cast(), size_of_val(&s) as u32) }
            SocketAddr::V6(v) => { let s = sys::sockaddr_in6 { family: sys::AF_INET6 as _, port: v.port().to_be(), flow: v.flowinfo().to_be(), addr: v.ip().octets(), scope: v.scope_id() }; sys::connect(io.0, (&raw const s).cast(), size_of_val(&s) as u32) }
        } };
        if r < 0 && io::Error::last_os_error().raw_os_error() != Some(sys::EINPROGRESS) { return Err(io::Error::last_os_error()) }
        Ok(io)
    }
    pub(crate) fn poll_connect(&self, ticks: u32, first: &mut bool) -> Poll<io::Result<()>> {
        poll_socket(self.0, ConnectTicks(ticks), false, first, || unsafe {
            let (mut e, mut l) = (0i32, 4u32); sys::getsockopt(self.0, sys::SOL_SOCKET, sys::SO_ERROR, (&raw mut e).cast(), &mut l);
            if e != 0 { return Err(io::Error::from_raw_os_error(e)) }
            let mut sa: sys::sockaddr_storage = std::mem::zeroed(); let mut l = size_of_val(&sa) as u32;
            if sys::getpeername(self.0, (&raw mut sa).cast(), &mut l) == 0 { Ok(0) } else { Err(io::ErrorKind::WouldBlock.into()) }
        }).map_ok(drop)
    }
    /// Lets the kernel ask a silent peer once a minute whether it is still there, and end the connection when it has not
    /// answered for 30 s more. For connections that wait without a time limit. The app is not woken meanwhile.
    pub fn keepalive(&self) {
        for (level, option, value) in [(sys::IPPROTO_TCP, sys::TCP_KEEPIDLE, 60i32), (sys::IPPROTO_TCP, sys::TCP_KEEPINTVL, 10), (sys::IPPROTO_TCP, sys::TCP_KEEPCNT, 3), (sys::SOL_SOCKET, sys::SO_KEEPALIVE, 1)] {
            // SAFETY: each option is a four byte integer that outlives the call.
            unsafe { sys::setsockopt(self.0, level, option, (&raw const value).cast(), 4); }
        }
    }
    /// Connects to a Unix-domain stream socket at a filesystem path.
    pub fn connect_unix(path: &std::path::Path) -> io::Result<Self> {
        let path = path.as_os_str().as_encoded_bytes();
        let mut addr = sys::sockaddr_un { family: sys::AF_UNIX as _, path: [0; 108] };
        if path.is_empty() || path.len() >= addr.path.len() || path.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid Unix socket path"));
        }
        addr.path[..path.len()].copy_from_slice(path);
        let io = Self::new(socket(sys::AF_UNIX)?)?;
        let len = (std::mem::offset_of!(sys::sockaddr_un, path) + path.len() + 1) as u32;
        // SAFETY: addr is initialized through len, which includes the pathname's NUL terminator.
        sys(unsafe { sys::connect(io.0, (&raw const addr).cast(), len) })?;
        Ok(io)
    }
    /// Checks for input or EOF without consuming anything. WouldBlock means the peer is still open and silent.
    pub fn peek(&self) -> io::Result<usize> { peek(self.0) }
    /// Waits, for as long as it takes, until there is input or the peer has closed, and consumes nothing.
    pub async fn heard(&self) { let _ = op(self.0, 0, false, || peek(self.0)).await; }
    /// Appends what is available to `b`; 0 means the peer closed.
    pub async fn read(&self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> { read_fd(self.0, b, secs).await }
    /// Like [Io::read], but an empty `b` holds no memory during the wait. For connections that mostly wait: one that is
    /// read often fragments the heap by allocating its buffer each time.
    pub async fn read_late(&self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
        op(self.0, secs, false, || {
            let r = if dry(self.0) { Err(io::ErrorKind::WouldBlock.into()) } else { recv(self.0, b) };
            if r.is_err() && b.is_empty() { *b = Vec::new() }
            r
        }).await
    }
    /// Waits for the next request without holding a buffer. Shutdown ends the wait.
    pub async fn read_idle(&self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
        let mut first = true;
        poll_fn(|_| poll_idle(self.0, b, secs, &mut first)).await
    }
    pub async fn write(&self, a: &[u8], b: &[u8]) -> io::Result<()> { write_fd(self.0, a, b).await }
}
pub(crate) fn poll_idle(fd: i32, b: &mut Vec<u8>, until: impl Timeout, first: &mut bool) -> Poll<io::Result<usize>> {
    poll_socket(fd, until, true, first, || {
        if dry(fd) { return Err(io::ErrorKind::WouldBlock.into()) }
        let mut t = take_buf();
        match recv(fd, &mut t) { Ok(n) => { *b = t; Ok(n) } Err(e) => { keep_buf(t); Err(e) } }
    })
}
pub(crate) fn idle_deadline(fd: i32) -> Option<Instant> {
    rt(|r| r.fds.borrow()[fd as usize].until.checked_sub(1).map(|tick| r.start + Duration::from_millis(u64::from(tick) * 100)))
}
pub(crate) async fn read_fd(fd: i32, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
    op(fd, secs, false, || recv(fd, b)).await
}
/// Appends at most `most` bytes, into spare room if there is any. While it waits an empty `b` holds no memory.
pub(crate) async fn read_most(fd: i32, b: &mut Vec<u8>, most: usize, at: Instant) -> io::Result<usize> {
    socket_op(fd, at, false, || {
        if dry(fd) { if b.is_empty() { *b = Vec::new() } return Err(io::ErrorKind::WouldBlock.into()) }
        if b.capacity() == b.len() { b.reserve_exact(PIECE) }
        let l = b.len();
        let room = most.min(b.capacity() - l);
        // SAFETY: recv initialises the first n spare bytes, and room is no more than what is spare.
        let n = unsafe { sys::recv(fd, b.spare_capacity_mut().as_mut_ptr().cast(), room, 0) };
        if n < 0 { let e = io::Error::last_os_error(); if l == 0 { *b = Vec::new() } return Err(e) }
        // SAFETY: as above.
        unsafe { b.set_len(l + n as usize) }
        emptied(fd, n as usize, room);
        Ok(n as usize)
    }).await
}
/// What a streamed body is read and written by.
pub(crate) const PIECE: usize = 64 << 10;
pub(crate) async fn read_until(fd: i32, b: &mut Vec<u8>, at: Instant) -> io::Result<usize> {
    socket_op(fd, at, false, || if dry(fd) { Err(io::ErrorKind::WouldBlock.into()) } else { recv(fd, b) }).await
}

/// Send FIN and discard a bounded amount of outstanding input before closing.
///
/// Some peers look for a reply only once they cannot write: nginx sends a body it has stored in one go, and a connection
/// closed under it is a 502, whatever was said before. So nothing is read at first and at last. Those peers get stuck
/// and find the reply, while the ones that write everything before they read are let through in between.
pub(crate) async fn drain_input(fd: i32, mut left: usize, time: Duration) {
    // SAFETY: fd is an open stream socket owned by the connection.
    if unsafe { sys::shutdown(fd, sys::SHUT_WR) } < 0 { return }
    let end = Instant::now() + time;
    gone(fd, end - time / 10 * 9).await;
    while left > 0 {
        match socket_op(fd, end - time / 5, false, || discard(fd, left)).await {
            Ok(n @ 1..) => left -= n,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => break,
            _ => return,
        }
    }
    gone(fd, end).await;
}
/// Waits until the peer has closed, without reading.
async fn gone(fd: i32, at: Instant) {
    let _ = socket_op(fd, at, false, || if disconnected(fd) { Ok(0) } else { Err(io::ErrorKind::WouldBlock.into()) }).await;
}

// Keep the scratch buffer off the runtime's stack when it is polling ordinary requests.
#[inline(never)]
fn discard(fd: i32, left: usize) -> io::Result<usize> {
    let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 4096];
    // SAFETY: recv writes at most the number of bytes available in buf.
    let n = unsafe { sys::recv(fd, buf.as_mut_ptr().cast(), left.min(buf.len()), 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

pub(crate) fn peek(fd: i32) -> io::Result<usize> {
    let mut byte = 0u8;
    // SAFETY: recv sees one writable byte and MSG_PEEK leaves the stream unchanged.
    let n = unsafe { sys::recv(fd, (&raw mut byte).cast(), 1, sys::MSG_PEEK | sys::MSG_DONTWAIT) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}
fn socket(family: i32) -> io::Result<OwnedFd> { owned_fd(unsafe { sys::socket(family, sys::SOCK_STREAM | sys::SOCK_NONBLOCK | sys::SOCK_CLOEXEC, 0) }) }
/// Fixes the kernel's buffer (it doubles the number), so that a peer faster or slower than the app costs a known amount.
pub(crate) fn buffer(fd: i32, side: i32, bytes: i32) {
    // SAFETY: the option is a four byte integer that outlives the call.
    unsafe { sys::setsockopt(fd, sys::SOL_SOCKET, side, (&raw const bytes).cast(), 4); }
}
/// What was written and not yet acknowledged by the peer.
pub(crate) fn unsent(fd: i32) -> u64 {
    let mut n = 0i32;
    // SAFETY: TIOCOUTQ writes one integer.
    unsafe { sys::ioctl(fd, sys::TIOCOUTQ, &raw mut n); }
    n.max(0) as u64
}
/// Room for writing now. When there is none, the next wake of a task that watches `fd` may bring it.
pub(crate) fn readable(fd: i32) -> bool { ready(fd, 1) }
pub(crate) fn writable(fd: i32) -> bool { ready(fd, sys::POLLOUT) }
fn ready(fd: i32, events: i16) -> bool {
    let mut p = sys::pollfd { fd, events, revents: 0 };
    // SAFETY: one valid pollfd, and no waiting.
    unsafe { sys::poll(&mut p, 1, 0) > 0 }
}
/// When streams that shutdown interrupts have to give up, in time to still answer.
pub(crate) fn last_moment() -> Option<Instant> { rt(|r| Some(r.start + Duration::from_millis(u64::from(r.drain.get().checked_sub(1)?) * 100 + u64::from(GRACE.get() - 1) * 1000))) }
pub(crate) fn nodelay(fd: i32) { let one = 1i32; unsafe { sys::setsockopt(fd, sys::IPPROTO_TCP, sys::TCP_NODELAY, (&raw const one).cast(), 4); } }
/// Whether the last read took all there was and nothing has happened since, so that another would only say EAGAIN.
/// What arrives later is a new event, which ends this. What had arrived before the last event is in that event: the
/// end of the input, after which a read is short too, and urgent data, at which TCP stops reading although more is there.
/// Only for what clients send. Waiting for the database at once made its answers come one by one: 7% fewer reads a second.
fn dry(fd: i32) -> bool { rt(|r| { let w = r.fds.borrow()[fd as usize]; w.dry && !w.disconnected && !w.urgent }) }
/// After a read of `n` bytes into room for `room`.
fn emptied(fd: i32, n: usize, room: usize) { rt(|r| r.fds.borrow_mut()[fd as usize].dry = n > 0 && n < room) }
fn recv(fd: i32, b: &mut Vec<u8>) -> io::Result<usize> {
    if b.capacity() - b.len() < 1024 { b.reserve(4096) }
    let (l, s) = (b.len(), b.spare_capacity_mut());
    // SAFETY: recv initialises the first n spare bytes.
    let room = s.len();
    let n = unsafe { sys::recv(fd, s.as_mut_ptr().cast(), room, 0) };
    if n < 0 { return Err(io::Error::last_os_error()) }
    unsafe { b.set_len(l + n as usize) }
    emptied(fd, n as usize, room);
    Ok(n as usize)
}
/// Sends two slices with as few syscalls as possible.
pub(crate) fn write_fd<'a>(fd: i32, a: &'a [u8], b: &'a [u8]) -> impl Future<Output = io::Result<()>> { write_in(fd, a, b, 30) }
/// With a number of seconds each step may take that long, with an instant all of it has to be done by then.
pub(crate) async fn write_in(fd: i32, a: &[u8], b: &[u8], time: impl Timeout + Copy) -> io::Result<()> {
    let mut at = 0;
    while at < a.len() + b.len() {
        at += socket_op(fd, time, false, || {
            let (x, y) = (a.get(at..).unwrap_or(&[]), &b[at.saturating_sub(a.len())..]);
            let v = [sys::iovec { iov_base: x.as_ptr(), iov_len: x.len() }, sys::iovec { iov_base: y.as_ptr(), iov_len: y.len() }];
            let mut m: sys::msghdr = unsafe { std::mem::zeroed() }; m.msg_iov = v.as_ptr(); m.msg_iovlen = 2;
            let n = unsafe { sys::sendmsg(fd, &m, sys::MSG_NOSIGNAL) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        }).await?;
    }
    Ok(())
}
/// How many descriptors this process may have, after raising its own limit to `want` if it is allowed to.
/// The usual limit of 1024 is only a default for programs that use select.
pub(crate) fn descriptors(want: u64) -> u64 {
    let mut l = sys::rlimit { cur: 0, max: 0 };
    // SAFETY: both calls get a valid rlimit.
    unsafe {
        if sys::getrlimit(sys::RLIMIT_NOFILE, &mut l) < 0 { return 1024 }
        let more = sys::rlimit { cur: want.min(l.max), max: l.max };
        if more.cur > l.cur && sys::setrlimit(sys::RLIMIT_NOFILE, &more) == 0 { more.cur } else { l.cur }
    }
}
/// The address at the other end, IPv4 as such on an IPv6 socket too. None once the connection is gone.
pub(crate) fn peer(fd: i32) -> Option<IpAddr> {
    let mut a = sys::sockaddr_in6 { family: 0, port: 0, flow: 0, addr: [0; 16], scope: 0 };
    let mut l = size_of_val(&a) as u32;
    // SAFETY: the kernel writes at most `l` bytes, and any bytes are a value of this struct.
    if unsafe { sys::getpeername(fd, (&raw mut a).cast(), &mut l) } != 0 { return None }
    match i32::from(a.family) {
        // The IPv4 address is where the IPv6 one has its flow.
        sys::AF_INET => Some(a.flow.to_ne_bytes().into()),
        sys::AF_INET6 => Some(IpAddr::from(a.addr).to_canonical()),
        _ => None,
    }
}
fn accept_fd(fd: i32) -> io::Result<i32> {
    // SAFETY: fd is an open nonblocking listener. accept4 returns a new descriptor on success.
    sys(unsafe { sys::accept4(fd, std::ptr::null_mut(), std::ptr::null_mut(), sys::SOCK_NONBLOCK | sys::SOCK_CLOEXEC) })
}
pub(crate) fn accept_now(fd: i32) -> io::Result<OwnedFd> {
    // SAFETY: a successful accept returned a fresh descriptor that our caller will own.
    accept_fd(fd).map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(crate) fn accept(fd: i32, mut can_drain: impl FnMut() -> bool) -> impl Future<Output = Option<io::Result<OwnedFd>>> {
    let mut first = true;
    poll_fn(move |_| {
        if draining() {
            return Poll::Ready(if can_drain() { accept_now(fd).ok().map(Ok) } else { None });
        }
        poll_socket(fd, 0, true, &mut first, || accept_fd(fd).map(|n| n as usize)).map(|r| {
            // SAFETY: a successful accept returned a fresh descriptor that our caller will own.
            Some(r.map(|n| unsafe { OwnedFd::from_raw_fd(n as i32) }))
        })
    })
}

pub(crate) async fn first_bytes(fd: i32) -> bool {
    let mut end = Sleep(Instant::now() + Duration::from_millis(25), NONE);
    poll_fn(|_| poll_first_bytes(fd, &mut end)).await
}

#[cold]
#[inline(never)]
fn poll_first_bytes(fd: i32, end: &mut Sleep) -> Poll<bool> {
    // Look before checking the clock in case the task was delayed with input already queued.
    match peek(fd) {
        Ok(n) => Poll::Ready(n > 0),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            if end.poll().is_ready() { Poll::Ready(false) } else { watch(fd); Poll::Pending }
        }
        Err(_) => Poll::Ready(false),
    }
}

fn op(fd: i32, secs: u32, idle: bool, f: impl FnMut() -> io::Result<usize>) -> impl Future<Output = io::Result<usize>> {
    socket_op(fd, secs, idle, f)
}

pub(crate) trait Timeout {
    fn expired(&self) -> bool;
    fn deadline(&self) -> Deadline;
}
/// A relative limit in 100 ms ticks (0 for none), or an absolute deadline.
pub(crate) enum Deadline { Ticks(u32), At(Instant) }
impl Timeout for u32 {
    fn expired(&self) -> bool { false }
    fn deadline(&self) -> Deadline { Deadline::Ticks(self.saturating_mul(10)) }
}
struct ConnectTicks(u32);
impl Timeout for ConnectTicks {
    fn expired(&self) -> bool { false }
    fn deadline(&self) -> Deadline { Deadline::Ticks(self.0) }
}
impl Timeout for Instant {
    fn expired(&self) -> bool { Instant::now() >= *self }
    fn deadline(&self) -> Deadline { Deadline::At(*self) }
}
impl Deadline {
    fn tick(&self, rt: &Rt) -> Option<u32> {
        match *self {
            Self::Ticks(n) => (n > 0).then(|| rt.now().saturating_add(n).saturating_add(1)),
            Self::At(at) => {
                let ticks = at.saturating_duration_since(rt.start).as_nanos().div_ceil(100_000_000) + 1;
                Some(u32::try_from(ticks).unwrap_or(u32::MAX))
            }
        }
    }
}

/// What one task may move before the others get a turn: a peer as fast as this program never makes it wait.
const TURN: u32 = 32;
fn socket_op(fd: i32, timeout: impl Timeout + Copy, idle: bool, mut f: impl FnMut() -> io::Result<usize>) -> impl Future<Output = io::Result<usize>> {
    let mut first = true;
    poll_fn(move |_| poll_socket(fd, timeout, idle, &mut first, &mut f))
}
fn poll_socket(fd: i32, timeout: impl Timeout, idle: bool, first: &mut bool, mut f: impl FnMut() -> io::Result<usize>) -> Poll<io::Result<usize>> {
    loop {
        if *first && rt(|r| r.spent.get() >= TURN && { r.push(r.cur.get()); true }) { return Poll::Pending }
        let expired = timeout.expired();
        // An idle socket may have become readable while its loop was stalled.
        let result = if expired && !idle { Err(io::ErrorKind::TimedOut.into()) } else { f() };
        match result {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return park_socket(fd, timeout.deadline(), idle, first, expired),
            done => { finish_socket(fd, *done.as_ref().unwrap_or(&0)); return Poll::Ready(done) }
        }
    }
}

// The read, write and accept closures differ, but each does the same bookkeeping afterward.
#[inline(never)]
fn finish_socket(fd: i32, n: usize) {
    rt(|r| {
        r.spent.set(r.spent.get() + 1 + n as u32 / 4096);
        let w = &mut r.fds.borrow_mut()[fd as usize];
        if w.until > 0 { r.timed.set(r.timed.get() - 1) }
        w.until = 0;
        w.late = false;
    });
}
#[inline(never)]
fn park_socket(fd: i32, timeout: Deadline, idle: bool, first: &mut bool, expired: bool) -> Poll<io::Result<usize>> {
    rt(|r| {
        let mut fds = r.fds.borrow_mut(); let w = &mut fds[fd as usize];
        // A wait that was dropped may have left its deadline.
        if std::mem::take(first) { if w.until > 0 { r.timed.set(r.timed.get() - 1) } w.until = 0; w.late = false; }
        if w.late || expired { w.late = false; return Poll::Ready(Err(io::ErrorKind::TimedOut.into())) }
        if idle && r.drain.get() > 0 { return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())) }
        if w.until == 0 && let Some(until) = timeout.tick(r) {
            w.until = until;
            if r.timed.get() == 0 || until < r.next_io.get() { r.next_io.set(until); }
            r.timed.set(r.timed.get() + 1);
        }
        w.task = r.cur.get();
        Poll::Pending
    })
}

/// Waits until `f` stops answering WouldBlock, asking again after each event on `fd`.
#[cfg(feature = "process")]
pub(crate) fn ready_when(fd: i32, f: impl FnMut() -> io::Result<usize>) -> impl Future<Output = io::Result<usize>> { op(fd, 0, false, f) }
pub(crate) fn watch(fd: i32) { rt(|r| r.fds.borrow_mut()[fd as usize].task = r.cur.get()) }
pub(crate) fn disconnected(fd: i32) -> bool { rt(|r| r.fds.borrow()[fd as usize].disconnected) }

/// A number for one streaming reply, never 0.
pub(crate) fn stream_id() -> u32 { rt(|r| { let id = r.streams.get().checked_add(1).unwrap_or(1); r.streams.set(id); id }) }
/// Says which streaming reply a connection is sending now; 0 for none.
pub(crate) fn open_stream(fd: i32, id: u32) { rt(|r| { let w = &mut r.fds.borrow_mut()[fd as usize]; w.stream = id; w.busy = false; }) }
/// False once the stream ended, also when the descriptor was closed or belongs to another connection.
pub(crate) fn stream_open(fd: i32, id: u32) -> bool { rt(|r| r.fds.borrow().get(fd as usize).is_some_and(|w| w.stream == id)) }
/// Marks a send as begun or finished. False if the stream ended, or a send is under way or was abandoned.
pub(crate) fn stream_busy(fd: i32, id: u32, busy: bool) -> bool {
    rt(|r| r.fds.borrow_mut().get_mut(fd as usize).is_some_and(|w| w.stream == id && std::mem::replace(&mut w.busy, busy) != busy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::{block_on, settle, until};
    use std::os::unix::net::UnixStream;

    #[test]
    fn shutdown_grace_reserves_the_last_second_for_the_reply() {
        std::thread::spawn(|| {
            assert_eq!(join_grace(), Duration::from_secs(6));
            shutdown_grace(30);
            loops(2);
            let (send, receive) = std::sync::mpsc::channel();
            run(async move {
                start_loop(move || async move {
                    send.send(join_grace()).unwrap();
                    stop();
                }).unwrap();
            }).unwrap();
            assert_eq!(receive.recv().unwrap(), Duration::from_secs(32));
        }).join().unwrap();
        std::thread::spawn(|| {
            shutdown_grace(30);
            let (send, receive) = std::sync::mpsc::channel();
            run(async move {
                let start = rt(|r| r.start);
                begin_drain(start);
                send.send(last_moment().unwrap() - start).unwrap();
            }).unwrap();
            assert_eq!(receive.recv().unwrap(), Duration::from_secs(29));
        }).join().unwrap();
    }

    #[test]
    fn stop_before_the_first_await_is_idempotent_with_one_loop() {
        std::thread::spawn(|| {
            loops(1);
            let deferred = std::rc::Rc::new(Cell::new(false));
            let saw = deferred.clone();
            run(async move {
                assert_eq!(running(), 1);
                stop();
                stop();
                saw.set(!draining());
            }).unwrap();
            assert!(deferred.get());
        }).join().unwrap();
    }

    #[test]
    #[should_panic(expected = "inside rt::run")]
    fn stop_requires_a_running_loop() { stop(); }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_other_end_is_named_in_the_shortest_form() {
        use std::net::{TcpListener, TcpStream};
        // An IPv6 socket that takes IPv4 too sees it as ::ffff:127.0.0.1.
        for (listen, dial, seen) in [("127.0.0.1:0", "127.0.0.1", "127.0.0.1"), ("[::]:0", "127.0.0.1", "127.0.0.1"), ("[::]:0", "::1", "::1")] {
            let l = TcpListener::bind(listen).unwrap();
            let _client = TcpStream::connect((dial, l.local_addr().unwrap().port())).unwrap();
            assert_eq!(peer(l.accept().unwrap().0.as_raw_fd()), Some(seen.parse().unwrap()), "{listen} {dial}");
        }
        assert_eq!(peer(UnixStream::pair().unwrap().0.as_raw_fd()), None);
        assert_eq!(peer(-1), None);
    }

    #[test]
    fn slots_are_used_again_by_type_and_large_ones_go_when_quiet() {
        type Small = [u8; 64];
        type Large = [u8; 8192];
        block_on(|| async {
            let (small, large) = (take_slot::<Small>(), take_slot::<Large>());
            let at = ((&raw const *small).addr(), (&raw const *large).addr());
            give_slot(small);
            give_slot(large);
            let (large, small) = (take_slot::<Large>(), take_slot::<Small>());
            assert_eq!(at, ((&raw const *small).addr(), (&raw const *large).addr()));
            for _ in 0..9 { give_slot(Box::pin(Some([0u8; 32]))) }
            give_slot(large);
            give_slot(small);
            let count = || rt(|r| r.slots.borrow().len());
            assert_eq!(count(), 8);
            rt(Rt::compact);
            assert_eq!(count(), 7);
            drop_slots();
            assert_eq!(count(), 0);
        });
    }

    #[test]
    fn one_long_timer_does_not_keep_the_room_of_a_burst() {
        block_on(|| async {
            let room = || rt(|r| r.sleeps.borrow().capacity());
            let mut long = Box::pin(sleep(Duration::from_secs(3600)));
            let mut burst: Vec<_> = (0..5000).map(|_| Box::pin(sleep(Duration::from_millis(1)))).collect();
            poll_fn(|cx| { for s in &mut burst { let _ = s.as_mut().poll(cx); } let _ = long.as_mut().poll(cx); Poll::Ready(()) }).await;
            assert!(room() > 5000);
            sleep(Duration::from_millis(2)).await;
            rt(Rt::compact);
            assert!((1..=16).contains(&room()), "{}", room());
        });
    }

    const MS: Duration = Duration::from_millis(1);
    fn start(s: &mut Pin<Box<impl Future<Output = ()>>>) -> bool { s.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready() }
    fn timers() -> usize { rt(|r| r.sleeps.borrow().len()) }

    #[test]
    fn dropped_sleeps_leave_the_list_and_the_others_end_in_order() {
        block_on(|| async {
            let ended = std::rc::Rc::new(RefCell::new(Vec::new()));
            let from = Instant::now();
            // The last to start is the first to end, and two end at once.
            for n in (1..=20u32).rev().chain([7]) {
                let ended = ended.clone();
                spawn(async move { let d = (300 + n * 5) * MS; sleep(d).await; assert!(from.elapsed() >= d); ended.borrow_mut().push(n) });
            }
            sleep(MS).await;
            for i in 0..10_000u32 {
                // Before, among and after the others, and eight at a time.
                let mut held: Vec<_> = (0..8).map(|n| Box::pin(sleep((200 + i % 7 * 9973 + n * 31) * MS))).collect();
                for s in &mut held { assert!(!start(s)) }
                assert_eq!(timers(), 29);
                drop(held);
                assert_eq!(timers(), 21);
            }
            assert!(rt(|r| r.sleeps.borrow().capacity()) <= 64);
            while ended.borrow().len() < 21 { sleep(5 * MS).await }
            assert!(ended.borrow().is_sorted(), "{:?}", ended.borrow());
            assert_eq!(timers(), 0);
        });
    }

    #[test]
    fn a_sleep_takes_only_its_own_entry_with_it() {
        block_on(|| async {
            let hour = 3600 * 1000 * MS;
            let mut other = Box::pin(sleep(hour));
            assert!(!start(&mut other));
            // Never polled, polled again after its end, and dropped after its time without another look.
            drop(sleep(MS));
            let (mut done, mut unseen) = (Box::pin(sleep(20 * MS)), Box::pin(sleep(20 * MS)));
            assert!(!start(&mut done) && !start(&mut unseen));
            sleep(21 * MS).await;
            assert!(start(&mut done));
            drop((done, unseen));
            assert_eq!(timers(), 1);
            // Taken over by another task: the entry of the first goes, and the second one is woken.
            let mut moved = Box::pin(sleep(150 * MS));
            assert!(!start(&mut moved) && !start(&mut moved));
            assert_eq!(timers(), 2);
            let ended = std::rc::Rc::new(Cell::new(false));
            let seen = ended.clone();
            spawn(async move { moved.await; seen.set(true) });
            sleep(MS).await;
            assert_eq!(timers(), 2);
            while !ended.get() { sleep(5 * MS).await }
            assert_eq!(timers(), 1);
            // Taken over and dropped there.
            spawn(async move { assert!(!start(&mut other)); drop(other) });
            sleep(MS).await;
            assert_eq!(timers(), 0);
        });
    }

    #[test]
    fn socket_read_wakes_when_peer_writes_and_closes() {
        let completed = std::rc::Rc::new(Cell::new(false));
        let done = completed.clone();
        run(async move {
            let (a, b) = UnixStream::pair().unwrap();
            a.set_nonblocking(true).unwrap();
            b.set_nonblocking(true).unwrap();
            let (a, b) = (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap());
            spawn(async move { b.write(b"a", b"b").await.unwrap(); });
            let mut buf = Vec::new();
            assert_eq!(a.read_idle(&mut buf, 0).await.unwrap(), 2);
            assert_eq!(buf, b"ab");
            assert_eq!(a.read(&mut buf, 0).await.unwrap(), 0);
            poll_fn(|_| {
                watch(a.fd());
                if disconnected(a.fd()) { Poll::Ready(()) } else { Poll::Pending }
            }).await;
            done.set(true);
            rt(|r| r.drain.set(r.now()));
        }).unwrap();
        assert!(completed.get());
    }

    #[test]
    fn blocking_worker_wakes_the_runtime() {
        let completed = std::rc::Rc::new(Cell::new(false));
        let done = completed.clone();
        run(async move {
            assert_eq!(blocking(|| 42).await.unwrap(), 42);
            done.set(true);
            rt(|r| r.drain.set(r.now()));
        }).unwrap();
        assert!(completed.get());
    }

    #[test]
    fn blocking_work_is_bounded_and_takes_turns() {
        use std::sync::mpsc;
        static POOL: Work = Work::new();
        block_on(|| async {
            let order = Arc::new(Mutex::new(Vec::new()));
            let done = std::rc::Rc::new(Cell::new(0));
            // One gate per thread, then the ones that have to wait.
            let gates: Vec<_> = (0..THREADS).map(|_| {
                let (open, gate) = mpsc::channel::<()>();
                let done = done.clone();
                spawn(async move { POOL.run(move || gate.recv().unwrap()).await.unwrap(); done.set(done.get() + 1) });
                open
            }).collect();
            settle().await;
            while !POOL.state().0.is_empty() { sleep(Duration::from_millis(1)).await }
            for i in 0..100 {
                let (order, done) = (order.clone(), done.clone());
                spawn(async move { POOL.run(move || order.lock().unwrap().push(i)).await.unwrap(); done.set(done.get() + 1) });
            }
            // Given up before its turn, and one whose value panics when it is dropped.
            struct Loud;
            impl Drop for Loud { fn drop(&mut self) { panic!("dropped") } }
            let (never, loud) = (order.clone(), Loud);
            let mut gone = Box::pin(POOL.run(move || { let _loud = &loud; never.lock().unwrap().push(1000) }));
            poll_fn(|cx| { assert!(gone.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
            drop(gone);
            settle().await;
            let (waiting, threads) = { let s = POOL.state(); (s.0.len(), s.1) };
            assert_eq!((threads, waiting, order.lock().unwrap().len()), (THREADS, 101, 0));
            gates[0].send(()).unwrap();
            while done.get() < 101 { sleep(Duration::from_millis(1)).await }
            assert_eq!(*order.lock().unwrap(), (0..100).collect::<Vec<_>>());
            for gate in &gates[1..] { gate.send(()).unwrap() }
            while done.get() < 100 + THREADS || POOL.state().1 > 0 { sleep(Duration::from_millis(1)).await }
        });
    }

    /// What was in a buffer is gone from all of it, whatever its length says by then.
    #[cfg(feature = "scrub")]
    #[test]
    fn a_buffer_that_comes_back_holds_nothing_of_before() {
        block_on(|| async {
            for used in [1, 100, 4096] { for shorten in [|_: &mut Vec<u8>| (), Vec::clear, |b: &mut Vec<u8>| drop(b.drain(..b.len() / 2)), |b: &mut Vec<u8>| b.truncate(1)] {
                let mut b = take_buf();
                b.resize(used, 7);
                shorten(&mut b);
                let (at, room) = (b.as_ptr(), b.capacity());
                give_buf(b);
                let mut again = take_buf();
                assert_eq!((again.as_ptr(), again.capacity(), again.len()), (at, room, 0));
                // SAFETY: wipe has written every byte of the capacity.
                assert!(again.spare_capacity_mut().iter().all(|x| unsafe { x.assume_init() } == 0));
                give_buf(again);
            } }
            give_buf(vec![7; 20_000]);
            assert!(take_buf().capacity() <= 16 << 10);
        });
    }

    /// Jobs that come just as the waiting thread gives up are done, and in the end there is no thread left.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_job_is_never_left_to_a_thread_that_has_gone() {
        static POOL: Work = Work::new();
        let owners: Vec<_> = (0..4u64).map(|id| std::thread::spawn(move || block_on(move || async move {
            let mut r = crate::fuzz::Rng::new(id + 1);
            for n in 0..120 {
                let nap = Duration::from_micros(r.pick(&[0, 0, 200, 1900, 2000, 2050, 2100, 3000]));
                if !nap.is_zero() { sleep(nap).await }
                let bad = r.one_in(20);
                let got = timeout(Duration::from_secs(1), POOL.run(move || { assert!(!bad, "expected job panic"); n })).await.expect("the job was left lying");
                assert_eq!(got.ok(), (!bad).then_some(n));
            }
        }))).collect();
        for o in owners { o.join().unwrap() }
        for _ in 0..200 { if POOL.state().1 == 0 { break } std::thread::sleep(Duration::from_millis(1)) }
        assert!(POOL.state().1 == 0 && POOL.state().0.is_empty());
    }

    #[test]
    fn an_expired_idle_poll_reads_queued_data() {
        block_on(|| async {
            for already_waiting in [false, true] {
                let (client, server) = pair();
                let mut first = true;
                let mut bytes = Vec::new();
                if already_waiting {
                    let later = Instant::now() + Duration::from_secs(1);
                    assert!(poll_idle(server.fd(), &mut bytes, later, &mut first).is_pending());
                    assert!(!first);
                    rt(|r| r.fds.borrow_mut()[server.fd() as usize].late = true);
                }
                client.write(b"data", b"").await.unwrap();
                let at = Instant::now();
                assert_eq!(poll_fn(|_| poll_idle(server.fd(), &mut bytes, at, &mut first)).await.unwrap(), 4);
                assert_eq!(bytes, b"data");
                let mut first = true;
                let error = poll_fn(|_| poll_idle(server.fd(), &mut bytes, at, &mut first)).await.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            }
        });
    }

    fn pair() -> (Io, Io) {
        let (a, b) = UnixStream::pair().unwrap();
        for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
        (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap())
    }

    fn tcp() -> (Io, Io) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let b = l.accept().unwrap().0;
        for s in [&a, &b] { s.set_nonblocking(true).unwrap(); s.set_nodelay(true).unwrap(); }
        (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap())
    }
    /// Closes with a reset instead of an ordinary end.
    fn reset(io: Io) {
        let linger = [1i32, 0];
        // SAFETY: SO_LINGER (13) takes two integers, which outlive the call.
        assert_eq!(unsafe { sys::setsockopt(io.fd(), sys::SOL_SOCKET, 13, linger.as_ptr().cast(), 8) }, 0);
    }
    fn end(io: &Io) { unsafe { sys::shutdown(io.fd(), sys::SHUT_WR); } }

    /// A read that is skipped because the last one was short must not miss an end that came before, with or after the data.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn an_end_at_any_moment_around_a_short_read_is_seen() {
        block_on(|| async {
            for kind in 0..3 { for wire in [pair as fn() -> (Io, Io), tcp] { for moment in 0..5 {
                if kind == 2 && wire as usize == pair as fn() -> (Io, Io) as usize { continue }
                let (server, client) = wire();
                let (peer, mut client) = (client.fd(), Some(client));
                let mut hang_up = |at| if at == moment { match kind { 0 => end(client.as_ref().unwrap()), 1 => drop(client.take()), _ => reset(client.take().unwrap()) } };
                let c = server.fd();
                let seen = std::rc::Rc::new(RefCell::new(None));
                if moment < 4 { settle().await }
                // Written without the runtime, so that nothing is between the data and the end.
                assert_eq!(unsafe { sys::sendmsg(peer, &message(&sys::iovec { iov_base: b"hello".as_ptr(), iov_len: 5 }), 0) }, 5);
                hang_up(0);
                if moment == 1 { settle().await; hang_up(1) }
                let mut b = Vec::new();
                match server.read(&mut b, 1).await { Ok(n) => assert_eq!((n, &b[..]), (5, &b"hello"[..])), Err(e) => { assert!(kind == 2 && e.kind() == io::ErrorKind::ConnectionReset, "{e}"); continue } }
                assert!(dry(c) || moment < 2 || disconnected(c));
                hang_up(2);
                let mark = seen.clone();
                spawn(async move { let mut b = Vec::new(); let r = server.read_idle(&mut b, 1).await.map_err(|e| e.kind()); *mark.borrow_mut() = Some(r); });
                hang_up(3);
                settle().await;
                hang_up(4);
                for _ in 0..500 { if seen.borrow().is_some() { break } sleep(Duration::from_millis(1)).await }
                let got = seen.borrow_mut().take().unwrap_or_else(|| panic!("the end was missed: kind {kind}, moment {moment}"));
                assert!(got == Ok(0) || kind == 2 && got == Err(io::ErrorKind::ConnectionReset), "{kind} {moment} {got:?}");
            } } }
        });
    }
    fn message(v: &sys::iovec) -> sys::msghdr { let mut m: sys::msghdr = unsafe { std::mem::zeroed() }; m.msg_iov = v; m.msg_iovlen = 1; m }

    /// TCP stops a read at urgent data, which looks like the end of what is there.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn urgent_data_hides_nothing_behind_it() {
        block_on(|| async {
            for pauses in 0..16 {
                let (server, client) = tcp();
                let fd = client.fd();
                let (done, mark) = { let d = std::rc::Rc::new(Cell::new(false)); (d.clone(), d) };
                if pauses & 8 == 0 { settle().await }
                spawn(async move {
                    let mut b = Vec::new();
                    // Twice, because the urgent mark stays with the connection.
                    while b.iter().filter(|&&x| x != b'c').count() < 8 { read_until(server.fd(), &mut b, Instant::now() + Duration::from_secs(1)).await.expect("data behind the urgent byte was missed"); }
                    // An urgent byte that a second one overtakes comes as an ordinary one.
                    b.retain(|&x| x != b'c');
                    assert_eq!(b, b"abdeabde");
                    mark.set(true);
                });
                for _ in 0..2 { for (i, (part, urgent)) in [(&b"ab"[..], 0), (b"c", 1), (b"de", 0)].into_iter().enumerate() {
                    assert_eq!(unsafe { sys::sendmsg(fd, &message(&sys::iovec { iov_base: part.as_ptr(), iov_len: part.len() }), urgent) }, part.len() as isize);
                    if pauses >> i & 1 == 1 { settle().await }
                } }
                for _ in 0..500 { if done.get() { break } sleep(Duration::from_millis(1)).await }
                assert!(done.get(), "pauses {pauses:b}");
            }
        });
    }

    /// Pieces of any size at any moment, some exactly as large as the room for them. A missed one is a timeout.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn no_piece_is_missed_whatever_its_size_and_time() {
        crate::fuzz::async_cases(150, |mut r| async move {
            let (server, client) = if r.one_in(2) { pair() } else { tcp() };
            let sizes: Vec<usize> = (0..1 + r.below(12)).map(|_| r.pick(&[1, 100, 1023, 1024, 3072, 4095, 4096, 4097, 8192, 20_000])).collect();
            let total: usize = sizes.iter().sum();
            let pauses: Vec<bool> = sizes.iter().map(|_| r.one_in(2)).collect();
            spawn(async move {
                let mut sent = 0;
                for (n, pause) in sizes.into_iter().zip(pauses) {
                    let piece: Vec<u8> = (sent..sent + n).map(|i| (i % 251) as u8).collect();
                    client.write(&piece, &[]).await.unwrap();
                    sent += n;
                    if pause { settle().await }
                }
                // Stays open: only the pieces may wake the reader.
                sleep(Duration::from_secs(5)).await;
                drop(client);
            });
            let (mut got, mut b) = (0, Vec::new());
            while got < total {
                let n = match r.below(4) {
                    0 => server.read_idle(&mut b, 1).await,
                    1 => { let most = r.pick(&[1, 100, 4096, 70_000]); read_most(server.fd(), &mut b, most, Instant::now() + Duration::from_secs(1)).await }
                    2 => read_until(server.fd(), &mut b, Instant::now() + Duration::from_secs(1)).await,
                    _ => server.read(&mut b, 1).await,
                }.unwrap_or_else(|e| panic!("{e} after {got} of {total}"));
                assert!(n > 0);
                for x in b.drain(..) { assert_eq!(x, (got % 251) as u8); got += 1; }
                if r.one_in(3) { settle().await }
            }
        });
    }

    #[test]
    fn a_very_long_sleep_does_not_hold_up_other_timers() {
        block_on(|| async {
            for days in [30, u64::MAX / 86400] { spawn(sleep(Duration::from_secs(days * 86400))); }
            settle().await;
            sleep(Duration::from_millis(5)).await;
            let (a, _b) = pair();
            let at = Instant::now() + Duration::from_millis(5);
            assert_eq!(read_until(a.fd(), &mut Vec::new(), at).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        });
    }

    #[test]
    fn a_cancelled_wait_leaves_no_deadline_behind() {
        block_on(|| async {
            let (a, b) = pair();
            let mut buf = Vec::new();
            {
                let mut read = std::pin::pin!(a.read(&mut buf, 1));
                poll_fn(|cx| { assert!(read.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
            }
            // Bring the forgotten deadline forward instead of waiting for it.
            rt(|r| { r.fds.borrow_mut()[a.fd() as usize].until = 1; r.next_io.set(1) });
            settle().await;
            let mut read = std::pin::pin!(a.read(&mut buf, 0));
            poll_fn(|cx| { assert!(read.as_mut().poll(cx).is_pending(), "the old deadline ended a new wait"); Poll::Ready(()) }).await;
            b.write(b"x", &[]).await.unwrap();
            assert_eq!(read.await.unwrap(), 1);
            assert_eq!(rt(|r| r.timed.get()), 0);
        });
    }

    /// mote-pg's jobs worker keeps its timer between calls, which may come from different tasks.
    #[test]
    fn a_sleep_wakes_the_task_that_polls_it_last() {
        block_on(|| async {
            let mut nap = Box::pin(sleep(Duration::from_millis(5)));
            poll_fn(|cx| { assert!(nap.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
            let done = std::rc::Rc::new(Cell::new(false));
            let mark = done.clone();
            spawn(async move { nap.await; mark.set(true) });
            sleep(Duration::from_millis(20)).await;
            settle().await;
            assert!(done.get());
        });
    }

    #[test]
    fn blocking_workers_wake_their_own_runtimes() {
        use std::{sync::{Barrier, mpsc}, thread};

        const RUNTIMES: usize = 16;
        let all_running = Arc::new(Barrier::new(RUNTIMES));
        let (send, receive) = mpsc::channel();
        let threads: Vec<_> = (0..RUNTIMES).map(|id| {
            let all_running = all_running.clone();
            let send = send.clone();
            thread::spawn(move || {
                run(async move {
                    let result = blocking(move || { all_running.wait(); id }).await.unwrap();
                    send.send(result).unwrap();
                    rt(|r| r.drain.set(r.now()));
                }).unwrap();
            })
        }).collect();
        drop(send);

        let mut completed = [false; RUNTIMES];
        for _ in 0..RUNTIMES {
            let id = receive.recv_timeout(Duration::from_secs(if cfg!(miri) { 60 } else { 1 })).expect("a worker failed to wake its runtime");
            assert!(!std::mem::replace(&mut completed[id], true));
        }
        for thread in threads { thread.join().unwrap(); }
    }

    #[test]
    fn borrowed_waker_crosses_threads_and_clone_outlives_runtime() {
        use std::{sync::mpsc, thread};

        let (send, receive) = mpsc::channel();
        let runtime = thread::spawn(move || {
            run(async move {
                let mut retained = None;
                poll_fn(|cx| {
                    if retained.is_some() { return Poll::Ready(()) }
                    let waker = cx.waker();
                    thread::scope(|scope| scope.spawn(|| waker.wake_by_ref()).join().unwrap());
                    retained = Some(waker.clone());
                    Poll::Pending
                }).await;
                send.send(retained.unwrap()).unwrap();
                rt(|r| r.drain.set(r.now()));
            }).unwrap();
        });
        let retained = receive.recv_timeout(Duration::from_secs(1)).expect("the borrowed waker did not wake its runtime");
        runtime.join().unwrap();
        run(async move {
            retained.wake_by_ref();
            retained.wake();
            assert!(rt(|r| r.ready.borrow().is_empty()));
            rt(|r| r.drain.set(r.now()));
        }).unwrap();
    }

    /// What a handler still running at the end of the drain may hold: a socket, and values whose drop uses the runtime.
    #[test]
    fn tasks_left_at_shutdown_are_dropped_inside_the_runtime() {
        struct Held { _socket: Io, told: std::sync::mpsc::Sender<&'static str> }
        impl Drop for Held {
            fn drop(&mut self) {
                wake(current());
                give_buf(take_buf());
                let told = Told(self.told.clone());
                spawn(async move { let _told = told; std::future::pending::<()>().await });
                self.told.send("held").unwrap();
                panic!("a panic in a drop at shutdown");
            }
        }
        struct Told(std::sync::mpsc::Sender<&'static str>);
        impl Drop for Told { fn drop(&mut self) { self.0.send("spawned").unwrap(); } }
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            run(async move {
                let (a, b) = pair();
                spawn(async move { let _held = Held { _socket: a, told: send }; std::future::pending::<()>().await });
                settle().await;
                drop(b);
                // As if the four seconds had passed.
                rt(|r| { r.drain.set(1); r.live.set(0) });
            }).unwrap();
            // The runtime is over: nothing may reach whoever owns its descriptor numbers now.
            let (a, _b) = UnixStream::pair().unwrap();
            assert!(Io::new(a.into()).is_err());
        }).join().unwrap();
        assert_eq!(receive.iter().collect::<Vec<_>>(), ["held", "spawned"]);
    }

    /// A duplicate keeps the socket open, so epoll would go on reporting it under the old number.
    #[test]
    fn a_dropped_io_is_silent_although_a_duplicate_lives() {
        block_on(|| until(|| async {
            let (a, b) = UnixStream::pair().unwrap();
            for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
            let duplicate = a.try_clone().unwrap();
            let (a, b) = (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap());
            let number = a.fd();
            drop(a);
            let (c, d) = pair();
            if ![c.fd(), d.fd()].contains(&number) { return false }
            settle().await;
            drop(duplicate.shutdown(std::net::Shutdown::Both));
            b.write(b"x", &[]).await.ok();
            settle().await;
            assert!(!disconnected(number), "another socket's end was taken for this one's");
            true
        }));
    }

    #[test]
    fn a_panicking_task_does_not_stop_the_reactor() {
        let completed = std::rc::Rc::new(Cell::new(false));
        let done = completed.clone();
        run(async move {
            spawn(async { panic!("expected task panic") });
            spawn(async move {
                done.set(true);
                rt(|r| r.drain.set(r.now()));
            });
        }).unwrap();
        assert!(completed.get());
    }

    #[test]
    fn a_panic_in_the_main_task_stops_the_app_with_an_error() {
        let drained = std::rc::Rc::new(Cell::new(false));
        let done = drained.clone();
        let result = run(async move {
            let work = live();
            spawn(async move { while !draining() { crate::fuzz::settle().await } done.set(true); drop(work); });
            sleep(Duration::from_millis(1)).await;
            panic!("expected main panic");
        });
        assert_eq!(result.unwrap_err().to_string(), "the main task panicked");
        assert!(drained.get(), "live work was cut off");
        assert!(run(async {}).unwrap_err().to_string().contains("only once"));
    }

    #[test]
    fn a_later_task_in_the_place_of_the_main_one_may_panic() {
        run(async {
            spawn(async move {
                // The main future has returned, and its place is free.
                settle().await;
                spawn(async { assert_eq!(rt(|r| r.cur.get()), 0); panic!("expected task panic") });
                settle().await;
                assert!(!draining());
                stop();
            });
        }).unwrap();
    }
}
