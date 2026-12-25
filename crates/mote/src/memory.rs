//! One limit on what all connections together keep in memory, so that many slow clients cannot use it up.
use crate::log;
use std::{cell::Cell, time::Duration};

/// Buffers up to this size are not counted and never refused: small requests go on while large ones have to wait.
const SMALL: usize = 8 << 10;
/// How long the client may take for a reply that did not fit.
pub(crate) const HURRY: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1000 });
// The most, and what is held now. Per thread, like the connections.
thread_local!(static ALL: Cell<(usize, usize)> = const { Cell::new((32 << 20, 0)) });

/// Sets the most that request bodies and unsent replies may take in all connections together (32 MB unless set).
/// Call it before serving, inside or before rt::run on the same thread.
pub fn limit(bytes: usize) { ALL.set((bytes, ALL.get().1)) }
/// A limit below two of the largest bodies would refuse them for good.
pub(crate) fn at_least(bytes: usize) { ALL.set((ALL.get().0.max(bytes), ALL.get().1)) }

/// The share of one buffer, returned on drop.
#[derive(Default)]
pub(crate) struct Held(usize);
impl Held {
    /// Changes the share to `n` bytes. False, and no change, if that does not fit.
    pub(crate) fn set(&mut self, n: usize) -> bool {
        let n = if n <= SMALL { 0 } else { n };
        if n == self.0 { return true }
        let (most, all) = ALL.get();
        let all = all - self.0 + n;
        if n > self.0 && all > most { log::event("error", "no memory left for large requests and replies", &[("limit", log::F::N(most as i64))]); return false }
        ALL.set((most, all));
        self.0 = n;
        true
    }
}
impl Drop for Held { fn drop(&mut self) { self.set(0); } }
