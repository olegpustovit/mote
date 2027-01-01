//! One limit on what all connections together keep in memory, so that many slow clients cannot use it up.
use crate::{log, rt};
use std::{cell::Cell, sync::atomic::{AtomicUsize, Ordering::Relaxed}, time::Duration};

/// Buffers up to this size are not counted and never refused: small requests go on while large ones have to wait.
const SMALL: usize = 8 << 10;
/// How long the client may take for a reply that did not fit.
pub(crate) const HURRY: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1000 });
// The most and what is held now, until the first worker starts.
thread_local!(static ALL: Cell<(usize, usize)> = const { Cell::new((32 << 20, 0)) });
static MOST: AtomicUsize = AtomicUsize::new(32 << 20);
static HELD: AtomicUsize = AtomicUsize::new(0);
pub(crate) fn share() {
    let (most, held) = ALL.replace((32 << 20, 0));
    MOST.store(most, Relaxed);
    HELD.fetch_add(held, Relaxed);
}

/// Sets the most that request bodies and unsent replies may take in all connections together (32 MB unless set).
/// Call it before serving, inside or before rt::run on the same thread.
pub fn limit(bytes: usize) { if rt::shared() { MOST.store(bytes, Relaxed) } else { ALL.set((bytes, ALL.get().1)) } }
/// A limit below two of the largest bodies would refuse them for good.
pub(crate) fn at_least(bytes: usize) { if rt::shared() { MOST.fetch_max(bytes, Relaxed); } else { ALL.set((ALL.get().0.max(bytes), ALL.get().1)) } }

/// The share of one buffer. Only its loop can release a charge made before the first worker starts.
#[derive(Default)]
pub(crate) struct Held(usize, std::marker::PhantomData<*const ()>);
impl Held {
    /// Changes the share to `n` bytes. False, and no change, if that does not fit.
    pub(crate) fn set(&mut self, n: usize) -> bool {
        let n = if n <= SMALL { 0 } else { n };
        if n == self.0 { return true }
        let shared = rt::shared();
        let (most, local) = if shared { (MOST.load(Relaxed), 0) } else { ALL.get() };
        let change = |total: usize| (total - self.0).checked_add(n).filter(|&value| n <= self.0 || value <= most);
        let fits = if shared { HELD.try_update(Relaxed, Relaxed, change).is_ok() }
            else if let Some(all) = change(local) { ALL.set((most, all)); true } else { false };
        if !fits { log::event("error", "no memory left for large requests and replies", &[("limit", log::F::N(most as i64))]); return false }
        self.0 = n;
        true
    }
}
impl Drop for Held { fn drop(&mut self) { self.set(0); } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "upload")]
    fn collected_uploads_cannot_release_their_charge_on_a_worker() {
        // If Collected implements Send, the two impls make the inferred type ambiguous.
        trait Local<T> { fn check() {} }
        impl<T> Local<()> for T {}
        impl<T: Send> Local<u8> for T {}
        <crate::upload::Collected as Local<_>>::check();
    }

    #[test]
    fn lowering_the_limit_allows_the_same_share_and_releases() {
        let mut a = Held::default();
        let mut b = Held::default();
        limit(64 << 10);
        assert!(a.set(32 << 10));
        assert!(b.set(32 << 10));
        limit(32 << 10);
        assert!(a.set(32 << 10));
        assert!(!a.set(33 << 10));
        assert!(a.set(16 << 10));
        assert!(a.set(0));
        assert!(b.set(32 << 10));
        drop(b);
        limit(32 << 20);
    }
}
