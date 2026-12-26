//! A limit per visitor address for routes that anybody can call, such as registration and sign-in.
#![forbid(unsafe_code)]
use mote::{http::{Ctx, Req}, log::{self, F}};
use std::{net::IpAddr, sync::Mutex, time::{Duration, Instant}};

/// Where the visitor's address stands when a reverse proxy is in front. If this does not fit the proxy, visitors can
/// forge an address or all share one: see "The visitor's address" in the documentation.
#[derive(Clone, Copy)]
pub struct Proxy {
    /// A header that the proxy sets on every request, such as x-forwarded-for.
    pub header: &'static str,
    /// Which address in it, counted from the end: 1 is the one written by the proxy next to the app, and 2 the one
    /// before it, written by a second proxy.
    pub from_end: usize,
    /// Proxies on other machines. The header is read only on connections from loopback and from these.
    pub peers: &'static [IpAddr],
}

impl Proxy {
    fn trusts(&self, ip: IpAddr) -> bool { ip.is_loopback() || self.peers.contains(&ip) }
    fn visitor<'a>(&self, peer: IpAddr, values: impl DoubleEndedIterator<Item = &'a [u8]>) -> Result<IpAddr, &'static str> {
        if !self.trusts(peer) { return Err("the connection is from neither loopback nor a listed proxy") }
        // Only the end is the proxies' work. What stands before it came from the visitor.
        let value = values.rev().flat_map(|v| v.rsplit(|b| *b == b',')).nth(self.from_end - 1);
        let ip = value.and_then(|v| std::str::from_utf8(v.trim_ascii()).ok()?.parse::<IpAddr>().ok());
        let ip = ip.ok_or("the header is missing, too short or not an address")?.to_canonical();
        if self.trusts(ip) { Err("the header names a proxy, not a visitor") } else { Ok(ip) }
    }
}

const SLOTS: usize = 256;
const SILENCE: Duration = Duration::from_secs(60);

/// An IPv4 address, or the /64 of an IPv6 one, which is what one visitor has. No visitor is in ffff::/16.
fn key(ip: IpAddr) -> u64 {
    match ip { IpAddr::V4(a) => u64::MAX << 32 | u64::from(u32::from(a)), IpAddr::V6(a) => (u128::from(a) >> 64) as u64 }
}

/// Counts requests per visitor address, in this process only and in 6 KB. The addresses are compared whole, so no
/// visitor pays for another. With more than 256 of them at a time, the one that used least is forgotten and starts
/// anew: nobody is locked out, and somebody with that many addresses is not limited.
pub struct Limit { proxy: Proxy, every: Duration, ahead: Duration, table: Mutex<Table> }
/// When each address will have its whole burst back, and when the log last heard that addresses cannot be read.
struct Table { slots: [(u64, Option<Instant>); SLOTS], said: Option<Instant> }

impl Limit {
    /// `burst` requests at once and `per_minute` over time. Panics if one of the numbers is 0.
    pub const fn new(per_minute: u32, burst: u32, proxy: Proxy) -> Self {
        assert!(per_minute > 0 && burst > 0 && proxy.from_end > 0);
        let every = 60_000_000_000 / per_minute as u64;
        Self { proxy, every: Duration::from_nanos(every), ahead: Duration::from_nanos(every * (burst as u64 - 1)),
            table: Mutex::new(Table { slots: [(0, None); SLOTS], said: None }) }
    }

    /// Counts this request, unless its address has used up its share: then answer 429. Requests whose address cannot
    /// be read share the limit of the connection's own address, and the log says so once a minute.
    pub fn allow(&self, r: &Req<'_>, c: &Ctx) -> bool {
        // Nobody is there to hear the answer.
        let Some(peer) = c.peer() else { return false };
        self.allow_at(peer, r.headers(self.proxy.header), Instant::now())
    }

    fn allow_at<'a>(&self, peer: IpAddr, values: impl DoubleEndedIterator<Item = &'a [u8]>, now: Instant) -> bool {
        let (ip, wrong) = self.proxy.visitor(peer, values).map_or_else(|e| (peer, Some(e)), |ip| (ip, None));
        let key = key(ip);
        let Table { slots, said } = &mut *self.table.lock().unwrap();
        if let Some(why) = wrong && said.is_none_or(|t| now >= t + SILENCE) {
            *said = Some(now);
            log::event("error", "visitor address unknown, so these requests share one limit", &[("why", F::S(why))]);
        }
        let known = slots.iter().position(|s| s.0 == key);
        // Otherwise the slot that is full again first, which is one that is full already if there is any.
        let slot = known.unwrap_or_else(|| (0..SLOTS).min_by_key(|&i| slots[i].1).unwrap());
        let full = known.and(slots[slot].1).map_or(now, |t| t.max(now));
        if full > now + self.ahead { return false }
        slots[slot] = (key, Some(full + self.every));
        true
    }
}

#[cfg(test)]
mod tests;
