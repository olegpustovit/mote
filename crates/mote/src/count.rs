//! Counts heap allocations, for budgets, and what is allocated now, to find leaks. With the `count` feature this is the program's global
//! allocator, so an app measures itself without writing any `unsafe` code:
//!
//! ```toml
//! [features]
//! count = ["mote/count"]
//! ```
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

/// Allocations and reallocations since the program started.
pub fn allocations() -> u64 { ALLOCATIONS.load(Relaxed) }
/// Bytes allocated and not freed yet, as asked for. In a quiet app that does the same work again and again this
/// stays level unless something leaks; the memory of the process can rise all the same, because the system allocator
/// keeps freed memory.
pub fn bytes() -> u64 { BYTES.load(Relaxed) }

/// Wraps around while one thread frees what another has not counted yet, and is right again after both.
fn count(ptr: *mut u8, freed: usize, size: usize) -> *mut u8 {
    ALLOCATIONS.fetch_add(1, Relaxed);
    if !ptr.is_null() { BYTES.fetch_add((size as u64).wrapping_sub(freed as u64), Relaxed); }
    ptr
}

struct Counter;

// SAFETY: every method hands its arguments unchanged to the system allocator, which keeps
// GlobalAlloc's contract; counting touches only atomics and cannot allocate or unwind.
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps alloc's contract.
        count(unsafe { System.alloc(layout) }, 0, layout.size())
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps alloc_zeroed's contract.
        count(unsafe { System.alloc_zeroed(layout) }, 0, layout.size())
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: ptr came from this allocator, which is System, with this layout.
        unsafe { System.dealloc(ptr, layout) }
        BYTES.fetch_sub(layout.size() as u64, Relaxed);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: ptr came from System with this layout, and the caller keeps realloc's contract.
        count(unsafe { System.realloc(ptr, layout, size) }, layout.size(), size)
    }
}

#[global_allocator]
static COUNTER: Counter = Counter;

#[cfg(test)]
#[test]
fn bytes_are_what_is_allocated_now() {
    // The test runner may allocate a little meanwhile.
    let near = |from: u64, more: u64| { let is = bytes().wrapping_sub(from); assert!(is.abs_diff(more) < 4096, "{is} bytes, not {more}") };
    let from = bytes();
    let mut v: Vec<u8> = Vec::with_capacity(1 << 20); near(from, 1 << 20);
    v.reserve_exact(3 << 20); near(from, 3 << 20);
    v.push(1); v.shrink_to_fit(); near(from, 0);
    let zeroed = vec![0u8; 2 << 20]; near(from, 2 << 20);
    std::thread::spawn(move || drop(zeroed)).join().unwrap(); near(from, 0);
}
