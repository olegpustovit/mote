use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const NEAR: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
const fn proxy(from_end: usize) -> Proxy { Proxy { header: "x-forwarded-for", from_end, peers: &[NEAR] } }
fn ip(s: &str) -> IpAddr { s.parse().unwrap() }
fn values(head: &[u8]) -> impl DoubleEndedIterator<Item = &[u8]> { mote::head::all(head, "x-forwarded-for") }
fn visitor(from_end: usize, peer: IpAddr, headers: &[u8]) -> Result<IpAddr, &'static str> { proxy(from_end).visitor(peer, values(headers)) }
/// Whether one request of this address passes, `ms` after the start.
fn asks(l: &Limit, address: &str, start: Instant, ms: u64) -> bool {
    l.allow_at(HERE, values(format!("x-forwarded-for: {address}\r\n").as_bytes()), start + Duration::from_millis(ms))
}

#[test]
fn only_what_the_proxies_wrote_is_read() {
    let real = Ok(ip("198.51.100.7"));
    for forged in ["", "X-Forwarded-For: 203.0.113.1\r\n", "x-forwarded-for:\r\n", "x-forwarded-for: ,,,\r\n", "x-forwarded-for: 1.1.1.1, 2.2.2.2\r\nx-forwarded-for: 3.3.3.3\r\n", "x_forwarded_for: 1.1.1.1\r\n"] {
        // One proxy adds a line; two do; the second appends to the line of the first.
        assert_eq!(visitor(1, HERE, format!("{forged}x-forwarded-for: 198.51.100.7\r\nx-real: 9.9.9.9\r\n").as_bytes()), real, "{forged}");
        assert_eq!(visitor(2, HERE, format!("{forged}X-FORWARDED-FOR: 198.51.100.7\r\nx-forwarded-for:192.0.2.9\t\r\n").as_bytes()), real, "{forged}");
        assert_eq!(visitor(2, NEAR, format!("{forged}x-forwarded-for: 198.51.100.7 ,\t192.0.2.9\r\n").as_bytes()), real, "{forged}");
    }
    // Bytes that are not text cannot hide what follows them.
    assert_eq!(visitor(1, HERE, b"x-forwarded-for: \xff\xfe, 198.51.100.7\r\n"), real);
    // The header of a stranger means nothing.
    assert!(visitor(1, ip("10.0.0.3"), b"x-forwarded-for: 198.51.100.7\r\n").is_err());
    // Missing, too short, not one plain address, and the address of a proxy.
    for bad in [&b""[..], b"x-forwarded-for:\r\n", b"x-forwarded-for: unknown\r\n", b"x-forwarded-for: 198.51.100.7:443\r\n", b"x-forwarded-for: 198.51.100.7,\r\n",
        b"x-forwarded-for: 198.51.100\r\n", b"x-forwarded-for: \xff\r\n", b"x-forwarded-for: 127.0.0.1\r\n", b"x-forwarded-for: ::ffff:127.0.0.1\r\n", b"x-forwarded-for: ::1\r\n", b"x-forwarded-for: 10.0.0.2\r\n"] {
        assert!(visitor(1, HERE, bad).is_err(), "{}", bad.escape_ascii());
    }
    assert!(visitor(2, HERE, b"x-forwarded-for: 198.51.100.7\r\n").is_err());
}

#[test]
fn an_address_has_a_burst_and_a_rate() {
    let (l, start) = (Limit::new(10, 5, proxy(1)), Instant::now());
    let passed = |address: &str, ms: u64| (0..50).filter(|_| asks(&l, address, start, ms)).count();
    assert_eq!(passed("198.51.100.7", 0), 5);
    // Refused requests cost nothing: one more every six seconds, and never more than the burst.
    assert_eq!((passed("198.51.100.7", 5_999), passed("198.51.100.7", 6_000), passed("198.51.100.7", 18_000)), (0, 1, 2));
    assert_eq!(passed("198.51.100.8", 18_000), 5);
    assert_eq!(passed("198.51.100.7", 3_600_000), 5);
    // IPv4 inside IPv6 is the same visitor, and so is all of a /64.
    assert_eq!((passed("192.0.2.1", 0), passed("::ffff:192.0.2.1", 0)), (5, 0));
    assert_eq!((passed("2001:db8:1:2::1", 0), passed("2001:db8:1:2:ffff:ffff:ffff:ffff", 0), passed("2001:db8:1:3::1", 0)), (5, 0, 5));
}

#[test]
fn a_crowd_locks_nobody_out_and_does_not_free_who_is_over_the_limit() {
    let (l, start) = (Limit::new(10, 5, proxy(1)), Instant::now());
    while asks(&l, "198.51.100.7", start, 0) {}
    // Far more addresses than slots, at the same moment. Each is somebody's first request.
    for n in 0..5000u32 { assert!(asks(&l, &Ipv4Addr::from(0x0b00_0000 + n).to_string(), start, 1), "{n}"); }
    for n in 0..5000u128 { assert!(asks(&l, &Ipv6Addr::from(0x2001_0db8 << 96 | n << 64).to_string(), start, 2), "{n}"); }
    assert!(!asks(&l, "198.51.100.7", start, 3));
}

#[test]
fn unreadable_addresses_share_one_limit_and_are_not_logged_each() {
    let (l, start) = (Limit::new(10, 5, proxy(1)), Instant::now());
    assert_eq!((0..50).filter(|n| asks(&l, ["", "unknown", "127.0.0.1"][n % 3], start, 0)).count(), 5);
    assert!(l.table.lock().unwrap().said == Some(start));
    asks(&l, "", start, 59_999);
    assert!(l.table.lock().unwrap().said == Some(start));
    asks(&l, "", start, 60_000);
    assert!(l.table.lock().unwrap().said > Some(start));
    // They do not use up what the others have.
    assert!(asks(&l, "198.51.100.7", start, 0));
}

#[test]
fn random_headers_never_give_an_address_of_the_visitors_choice() {
    let mut seed = 11u64;
    let mut below = |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 8) as usize % n };
    let bits: [&[u8]; 13] = [b"203.0.113.9", b",", b", ", b" ", b"\t", b"\r\nx-forwarded-for: ", b"\r\nX-Forwarded-For:", b"::1", b"\xff", b":", b"\"", b"unknown", b"203.0.113.9:80"];
    for _ in 0..5_000 {
        let mut h = b"x-forwarded-for: ".to_vec();
        for _ in 0..below(12) { h.extend_from_slice(bits[below(bits.len())]); }
        // What nginx and Caddy do to one line, and what HAProxy adds.
        h.extend_from_slice([&b", 198.51.100.7\r\n"[..], b"\r\nx-forwarded-for: 198.51.100.7\r\n"][below(2)]);
        assert_eq!(visitor(1, HERE, &h), Ok(ip("198.51.100.7")), "{}", h.escape_ascii());
    }
}
