//! What a test that starts a server needs.
use std::{
    net::{Ipv4Addr, SocketAddr, TcpListener},
    sync::atomic::{AtomicU16, Ordering},
};

/// A listen address no other test can take. To pick a free port and bind it later lets another test
/// take it in between, and then one test talks to the other's server. So each process has a loopback
/// address of its own, `127.x.y.z` from its pid (Linux takes all of `127/8` for this machine), and
/// on it each call gets the next free port. `mote t` runs every case in a process of its own.
pub fn address() -> SocketAddr {
    // Below the ports the system hands out, so nobody gets one of these by chance.
    static NEXT: AtomicU16 = AtomicU16::new(20_000);
    let [_, x, y, z] = std::process::id().to_be_bytes(); // a pid fits in 24 bits
    let ip = Ipv4Addr::new(127, x, y, z);
    for _ in 0..1000 {
        // Taken only if a server listens on every address (0.0.0.0).
        let at = SocketAddr::from((ip, NEXT.fetch_add(1, Ordering::Relaxed)));
        if TcpListener::bind(at).is_ok() {
            return at;
        }
    }
    panic!("no free port on {ip}");
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_address_is_of_this_process_alone_and_not_given_twice() {
        let (a, b) = (super::address(), super::address());
        let [_, x, y, z] = std::process::id().to_be_bytes();
        assert_eq!((a.ip(), b.ip()), ([127, x, y, z].into(), [127, x, y, z].into()));
        assert_ne!(a.port(), b.port());
    }
}
