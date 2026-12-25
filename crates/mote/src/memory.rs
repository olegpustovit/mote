//! One-time reclamation of the main thread's startup stack.

use std::ffi::c_void;

unsafe extern "C" {
    fn getpagesize() -> i32;
    fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
}

/// Discard pages below the active main-thread stack after startup. Skips other stacks.
#[inline(never)]
pub fn trim_startup_stack() {
    let sp: usize;
    // SAFETY: this reads the current stack pointer without changing it.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        std::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags));
        #[cfg(target_arch = "aarch64")]
        std::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags));
    }
    let Some(start) = main_stack_start(sp) else { return };
    // SAFETY: getpagesize takes no arguments and returns a positive power of two on Linux.
    let page = unsafe { getpagesize() } as usize;
    let end = (sp & !(page - 1)).saturating_sub(page);
    if start < end {
        // SAFETY: the aligned range lies in the main stack VMA and is below SP, leaving
        // at least one page for the red zone and the madvise call itself.
        unsafe { madvise(std::ptr::without_provenance_mut(start), end - start, 4); }
    }
}

#[inline(never)]
fn main_stack_start(sp: usize) -> Option<usize> {
    use std::{fs::File, io::Read};
    let mut maps = [0; 8192];
    let mut file = File::open("/proc/self/maps").ok()?;
    let mut used = 0;
    while used < maps.len() {
        let n = file.read(&mut maps[used..]).ok()?;
        if n == 0 { break }
        used += n;
    }
    let maps = std::str::from_utf8(&maps[..used]).ok()?;
    let line = maps.lines().find(|line| line.ends_with(" [stack]"))?;
    let (begin, end) = line.split_ascii_whitespace().next()?.split_once('-')?;
    let begin = usize::from_str_radix(begin, 16).ok()?;
    let end = usize::from_str_radix(end, 16).ok()?;
    (begin..end).contains(&sp).then_some(begin)
}
