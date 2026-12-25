//! A versioned envelope for secrets at rest.
use ring::{aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey}, rand::{SecureRandom, SystemRandom}};

const VERSION: u8 = 1;

/// Encrypts and authenticates a secret with AES-256-GCM and a fresh random nonce.
/// Use a random application key kept outside the database. Change it before 2^32 seals.
/// Panics if OS randomness is unavailable or the plaintext exceeds the algorithm's limit.
pub fn seal(key: &[u8; 32], context: &[u8], plain: &[u8]) -> Vec<u8> {
    let mut nonce = [0; 12];
    SystemRandom::new().fill(&mut nonce).expect("OS randomness for seal");
    let mut output = Vec::with_capacity(1 + nonce.len() + plain.len() + AES_256_GCM.tag_len());
    output.push(VERSION);
    output.extend_from_slice(&nonce);
    let start = output.len();
    output.extend_from_slice(plain);
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte AES key"));
    let tag = key.seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(context), &mut output[start..]).expect("plaintext within AES-GCM limit");
    output.extend_from_slice(tag.as_ref());
    output
}

/// Opens a sealed secret. The key and context must match those used to seal it.
pub fn open(key: &[u8; 32], context: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    let (&version, rest) = sealed.split_first()?;
    if version != VERSION { return None }
    let (nonce, ciphertext) = rest.split_at_checked(12)?;
    if ciphertext.len() < AES_256_GCM.tag_len() { return None }
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let mut plain = ciphertext.to_vec();
    let length = key.open_in_place(nonce, Aad::from(context), &mut plain).ok()?.len();
    plain.truncate(length);
    Some(plain)
}

#[cfg(test)]
#[test]
fn sealed_secrets_authenticate_every_field() {
    let key = [42; 32];
    let context = b"account/17/example";
    for secret in [b"".as_slice(), b"\x00stored secret\xff"] {
        let sealed = seal(&key, context, secret);
        assert_eq!(open(&key, context, &sealed).as_deref(), Some(secret));
        assert_ne!(sealed, seal(&key, context, secret));
        assert!(open(&[43; 32], context, &sealed).is_none());
        assert!(open(&key, b"account/18/example", &sealed).is_none());
        for offset in 0..sealed.len() {
            assert!(open(&key, context, &sealed[..offset]).is_none());
            let mut changed = sealed.clone();
            changed[offset] ^= 1;
            assert!(open(&key, context, &changed).is_none());
        }
    }
}
