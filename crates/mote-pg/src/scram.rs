//! RFC 7677 SCRAM-SHA-256 and the primitives it needs.
use crate::bad;
use std::io;

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];
const IV: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..64 {
        let x = w[i - 15];
        let y = w[i - 2];
        let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
        let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (k, w) in K.into_iter().zip(w) {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choose = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(s1).wrapping_add(choose).wrapping_add(k).wrapping_add(w);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        (a, b, c, d, e, f, g, h) = (t1.wrapping_add(s0).wrapping_add(majority), a, b, c, d.wrapping_add(t1), e, f, g);
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) { *s = s.wrapping_add(v); }
}

fn digest(mut state: [u32; 8], prefix_len: u64, input: &[u8]) -> [u8; 32] {
    let (blocks, tail) = input.as_chunks::<64>();
    for block in blocks { compress(&mut state, block); }
    let mut last = [0; 128];
    last[..tail.len()].copy_from_slice(tail);
    last[tail.len()] = 0x80;
    let end = if tail.len() < 56 { 64 } else { 128 };
    let bits = (prefix_len + input.len() as u64).wrapping_mul(8);
    last[end - 8..end].copy_from_slice(&bits.to_be_bytes());
    for block in last[..end].as_chunks::<64>().0 { compress(&mut state, block); }
    let mut out = [0; 32];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) { *bytes = word.to_be_bytes(); }
    out
}

/// SHA-256 (FIPS 180-4) of one buffer.
pub fn sha256(input: &[u8]) -> [u8; 32] { digest(IV, 0, input) }

/// HMAC-SHA-256 (RFC 2104). Compare a received code in constant time.
pub fn hmac_sha256(key: &[u8], input: &[u8]) -> [u8; 32] { Hmac::new(key).hash(input) }

struct Hmac { inner: [u32; 8], outer: [u32; 8] }
impl Hmac {
    fn new(key: &[u8]) -> Self {
        let hashed;
        let key = if key.len() > 64 { hashed = sha256(key); &hashed } else { key };
        let mut pad = [0x36; 64];
        for (byte, key) in pad.iter_mut().zip(key) { *byte ^= key; }
        let mut inner = IV;
        compress(&mut inner, &pad);
        for byte in &mut pad { *byte ^= 0x36 ^ 0x5c; }
        let mut outer = IV;
        compress(&mut outer, &pad);
        Self { inner, outer }
    }
    fn hash(&self, input: &[u8]) -> [u8; 32] { digest(self.outer, 64, &digest(self.inner, 64, input)) }
}

fn pbkdf2(key: &[u8], mut salt: Vec<u8>, iterations: u32) -> [u8; 32] {
    salt.extend_from_slice(&1u32.to_be_bytes());
    let mac = Hmac::new(key);
    let mut u = mac.hash(&salt);
    let mut out = u;
    for _ in 1..iterations {
        u = mac.hash(&u);
        for (byte, u) in out.iter_mut().zip(u) { *byte ^= u; }
    }
    out
}

const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let [a, b, d] = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        out.push(B64[(a >> 2) as usize] as char);
        out.push(B64[((a & 3) << 4 | b >> 4) as usize] as char);
        out.push(if c.len() > 1 { B64[((b & 15) << 2 | d >> 6) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { B64[(d & 63) as usize] as char } else { '=' });
    }
    out
}
fn decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (groups, rest) = s.as_bytes().as_chunks::<4>();
    if !rest.is_empty() { return None; }
    let mut groups = groups.iter();
    while let Some(c) = groups.next() {
        let value = |b| B64.iter().position(|&x| x == b).map(|i| i as u8);
        let a = value(c[0])?;
        let b = value(c[1])?;
        out.push(a << 2 | b >> 4);
        if c[2..] == *b"==" && b & 15 == 0 && groups.len() == 0 { break; }
        let d = value(c[2])?;
        out.push(b << 4 | d >> 2);
        if c[3] == b'=' && d & 3 == 0 && groups.len() == 0 { break; }
        out.push(d << 6 | value(c[3])?);
    }
    Some(out)
}

unsafe extern "C" {
    fn getrandom(buf: *mut std::ffi::c_void, len: usize, flags: u32) -> isize;
}
const GRND_NONBLOCK: u32 = 1;

pub(crate) struct Scram { first: String, nonce: String }
impl Scram {
    pub(crate) fn new() -> io::Result<Self> {
        let mut nonce = [0; 18];
        let mut left = &mut nonce[..];
        while !left.is_empty() {
            // SAFETY: the kernel writes at most left.len() bytes to the live mutable slice.
            let n = unsafe { getrandom(left.as_mut_ptr().cast(), left.len(), GRND_NONBLOCK) };
            if n < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted { continue; }
                return Err(error);
            }
            if n == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
            left = &mut left[n as usize..];
        }
        Ok(Self::with_nonce("", encode(&nonce)))
    }
    fn with_nonce(user: &str, nonce: String) -> Self {
        Self { first: format!("n,,n={user},r={nonce}"), nonce }
    }
    pub(crate) fn first(&self) -> &[u8] { self.first.as_bytes() }
    pub(crate) fn respond(self, password: &str, challenge: &[u8]) -> io::Result<(String, [u8; 32])> {
        let text = std::str::from_utf8(challenge).map_err(|_| bad("invalid SCRAM challenge"))?;
        let attrs = attributes(text)?;
        let nonce = attrs[b'r' as usize].filter(|n| n.starts_with(&self.nonce) && n.len() > self.nonce.len())
            .ok_or_else(|| bad("invalid SCRAM server nonce"))?;
        let salt = attrs[b's' as usize].and_then(decode).filter(|s| !s.is_empty()).ok_or_else(|| bad("invalid SCRAM salt"))?;
        let iterations = attrs[b'i' as usize].filter(|s| s.as_bytes().iter().all(u8::is_ascii_digit) && !s.starts_with('0'))
            .and_then(|i| i.parse::<u32>().ok()).filter(|i| (4096..=1_000_000).contains(i))
            .ok_or_else(|| bad("SCRAM iteration count must be between 4096 and 1000000"))?;
        #[cfg(not(feature = "saslprep"))]
        if !password.is_ascii() { return Err(bad("non-ASCII SCRAM passwords require the saslprep feature")); }
        #[cfg(feature = "saslprep")]
        let prepared = stringprep::saslprep(password).unwrap_or_else(|_| password.into());
        #[cfg(feature = "saslprep")]
        let password = prepared.as_ref();
        let salted = Hmac::new(&pbkdf2(password.as_bytes(), salt, iterations));
        let client = salted.hash(b"Client Key");
        let server = salted.hash(b"Server Key");
        let final_bare = format!("c=biws,r={nonce}");
        let transcript = format!("{},{text},{final_bare}", &self.first[3..]);
        let signature = Hmac::new(&sha256(&client)).hash(transcript.as_bytes());
        let proof = std::array::from_fn::<_, 32, _>(|i| client[i] ^ signature[i]);
        Ok((format!("{final_bare},p={}", encode(&proof)), Hmac::new(&server).hash(transcript.as_bytes())))
    }
}

fn attributes(text: &str) -> io::Result<[Option<&str>; 128]> {
    if text.len() > 4096 || !text.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(bad("invalid SCRAM message"));
    }
    let mut attrs = [None; 128];
    for field in text.split(',') {
        let b = field.as_bytes();
        if b.len() < 3 || b[1] != b'=' || !b[0].is_ascii_alphabetic() || b[0] == b'm'
            || attrs[b[0] as usize].replace(&field[2..]).is_some()
        { return Err(bad("invalid or unsupported SCRAM attribute")); }
    }
    Ok(attrs)
}

pub(crate) fn verify(expected: [u8; 32], response: &[u8]) -> io::Result<()> {
    let text = std::str::from_utf8(response).map_err(|_| bad("invalid SCRAM final message"))?;
    let attrs = attributes(text)?;
    if attrs[b'e' as usize].is_some() { return Err(bad("SCRAM authentication refused by server")); }
    let got: [u8; 32] = attrs[b'v' as usize].and_then(decode).and_then(|v| v.try_into().ok())
        .ok_or_else(|| bad("invalid SCRAM server signature"))?;
    let different = got.into_iter().zip(expected).fold(0, |diff, (a, b)| std::hint::black_box(diff | (a ^ b)));
    if different != 0 { return Err(bad("SCRAM server signature mismatch")); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: [u8; 32]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

    #[test]
    fn fips_180_4() {
        assert_eq!(hex(sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    }

    #[test]
    fn rfc_4231() {
        assert_eq!(hex(hmac_sha256(&[0x0b; 20], b"Hi There")), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(hex(hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First")), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    }

    /// The server's side of RFC 5802, which knows only the stored keys.
    #[test]
    fn a_server_accepts_the_proof_and_only_its_signature_is_accepted() {
        crate::fuzz::cases(3, |r| {
            let password: String = (0..1 + r.below(90)).map(|_| (0x21 + r.below(94)) as u8 as char).collect();
            let salt: Vec<u8> = (0..1 + r.below(70)).map(|_| r.next() as u8).collect();
            let client = Scram::new().unwrap();
            let first = client.first.clone();
            let challenge = format!("{}server,s={},i=4096", &first[6..], encode(&salt));
            let (reply, signature) = client.respond(&password, challenge.as_bytes()).unwrap();
            let salted = Hmac::new(&pbkdf2(password.as_bytes(), salt, 4096));
            let (stored, server) = (sha256(&salted.hash(b"Client Key")), salted.hash(b"Server Key"));
            let (bare, proof) = reply.rsplit_once(",p=").unwrap();
            let transcript = format!("{},{challenge},{bare}", &first[3..]);
            let expected = Hmac::new(&stored).hash(transcript.as_bytes());
            let key: Vec<u8> = decode(proof).unwrap().iter().zip(expected).map(|(a, b)| a ^ b).collect();
            assert_eq!(sha256(&key), stored);
            let ours = format!("v={}", encode(&Hmac::new(&server).hash(transcript.as_bytes())));
            verify(signature, ours.as_bytes()).unwrap();
            for _ in 0..200 {
                let mut other = ours.clone().into_bytes();
                r.mutate(&mut other, b"v=,eABCabc019+/");
                // An extension after the signature is allowed, a different signature is not.
                assert!(other.starts_with(ours.as_bytes()) || verify(signature, &other).is_err(), "{:?}", String::from_utf8_lossy(&other));
            }
        });
    }

    #[test]
    fn mutated_challenges_are_answered_or_refused() {
        crate::fuzz::cases(2000, |r| {
            let client = Scram::with_nonce("", "abc".into());
            // One below the lowest count accepted, so that only a mutation reaches the slow part.
            let mut challenge = b"r=abcdef,s=QSXCR+Q6sek8bf92,i=4095".to_vec();
            r.mutate(&mut challenge, b",=rsim+/A09");
            if challenge.windows(2).any(|w| w == b"i=") && challenge.len() > 34 && String::from_utf8_lossy(&challenge).rsplit("i=").next().is_some_and(|n| n.len() > 4) { return }
            if let Ok((reply, _)) = client.respond("pencil", &challenge) { assert!(reply.starts_with("c=biws,r=abc")); }
        });
        for bad in ["r=abc,s=QQ==,i=4096", "r=xbcd,s=QQ==,i=4096", "r=abcd,s=,i=4096", "r=abcd,s=Q,i=4096", "r=abcd,s=QQ==,i=4095", "r=abcd,s=QQ==,i=1000001", "r=abcd,s=QQ==,i=99999999999", "r=abcd,s=QQ==,i=+4096", "r=abcd,r=abcd,s=QQ==,i=4096", "m=x,r=abcd,s=QQ==,i=4096", "r=abcd,s=QQ==", ""] {
            assert!(Scram::with_nonce("", "abc".into()).respond("p", bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn rfc_7677() {
        let client = Scram::with_nonce("user", "rOprNGfwEbeRWgbNEkqO".into());
        let (proof, signature) = client.respond("pencil", b"r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096").unwrap();
        assert_eq!(proof, "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=");
        verify(signature, b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").unwrap();
        assert!(verify(signature, b"v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").is_err());
        assert!(verify(signature, b"v=x===").is_err());
    }
}
