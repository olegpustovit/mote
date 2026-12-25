//! A small heap in the executable's BSS, with mmap for large blocks and System for small overflow.

use std::{alloc::{GlobalAlloc, Layout, System}, cell::UnsafeCell, ffi::c_void, mem::MaybeUninit, ptr::null_mut, sync::Mutex};

const PAGE: usize = 4096;
const PAGES: usize = 4;
const UNIT: usize = 32;
const SLOTS: usize = PAGE / UNIT;

#[repr(align(4096))]
struct Arena(UnsafeCell<[MaybeUninit<u8>; PAGE * PAGES]>);

// SAFETY: bitmap changes are serialized by USED. Each claimed range has one allocator client.
unsafe impl Sync for Arena {}

static ARENA: Arena = Arena(UnsafeCell::new([MaybeUninit::uninit(); PAGE * PAGES]));
static USED: Mutex<[u128; PAGES]> = Mutex::new([0; PAGES]);

unsafe extern "C" {
    fn getpagesize() -> i32;
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
}

fn slots(layout: Layout) -> usize { layout.size().max(layout.align()).max(UNIT).next_power_of_two() / UNIT }

struct IdleArena;

// SAFETY: the aligned static pages use a lock to issue disjoint slots. All other allocations
// go to mmap or System, and are freed by their matching allocator.
unsafe impl GlobalAlloc for IdleArena {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let n = slots(layout);
        if n <= SLOTS {
            let mask = u128::MAX >> (SLOTS - n);
            let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
            for (page, bits) in used.iter_mut().enumerate() {
                for slot in (0..SLOTS).step_by(n) {
                    let claim = mask << slot;
                    if *bits & claim == 0 {
                        *bits |= claim;
                        return ARENA.0.get().cast::<u8>().wrapping_add(page * PAGE + slot * UNIT);
                    }
                }
            }
        }
        if layout.align() > PAGE || layout.size() < PAGE {
            // SAFETY: the caller provided a nonempty layout.
            return unsafe { System.alloc(layout) };
        }
        // SAFETY: a private anonymous map with no place hint supplies this size and alignment.
        let p = unsafe { mmap(null_mut(), layout.size(), 3, 0x22, -1, 0) }.cast::<u8>();
        if p.addr() == usize::MAX { null_mut() } else { p }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        let offset = p.addr().wrapping_sub(ARENA.0.get().addr());
        if offset < PAGE * PAGES {
            let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
            let page = offset / PAGE;
            let mask = (u128::MAX >> (SLOTS - slots(layout))) << ((offset % PAGE) / UNIT);
            used[page] &= !mask;
            if page != 0 && used[page] == 0 {
                // SAFETY: all slots on this page are free and the bitmap lock prevents reuse.
                // Only discard on a 4 KiB system, where this range is an entire page.
                unsafe {
                    if getpagesize() as usize == PAGE {
                        madvise(ARENA.0.get().cast::<u8>().add(page * PAGE).cast(), PAGE, 4);
                    }
                }
            }
        } else if layout.align() > PAGE || layout.size() < PAGE {
            // SAFETY: this layout goes directly to System in alloc.
            unsafe { System.dealloc(p, layout) };
        } else {
            // SAFETY: p is a live mapping issued by alloc for this layout.
            unsafe { munmap(p.cast(), layout.size()); }
        }
    }
}

#[cfg(all(target_env = "musl", not(feature = "count")))]
#[global_allocator]
static ALLOC: IdleArena = IdleArena;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overspill_and_small_slots_are_aligned_and_reusable_across_threads() {
        std::thread::scope(|scope| {
            for id in 1..=8u8 {
                scope.spawn(move || {
                    let mut blocks = Vec::new();
                    for i in 1..=128 {
                        let layout = Layout::from_size_align(i * 5, 1 << (i % 7)).unwrap();
                        // SAFETY: these nonempty allocations remain live until each is verified and freed.
                        unsafe {
                            let p = IdleArena.alloc(layout);
                            assert!(!p.is_null() && p.addr() % layout.align() == 0);
                            p.write_bytes(id, layout.size());
                            blocks.push((p, layout));
                        }
                    }
                    for (p, layout) in blocks {
                        // SAFETY: each block is initialized and still owned by this thread.
                        unsafe {
                            assert!(std::slice::from_raw_parts(p, layout.size()).iter().all(|&b| b == id));
                            IdleArena.dealloc(p, layout);
                        }
                    }
                });
            }
        });
    }
}
