// SPDX-License-Identifier: MPL-2.0
//! Symmetric encryption of what we store (ADR 0023) and back up (ADR 0020):
//! Argon2id from a passphrase, XChaCha20-Poly1305 with a random nonce for
//! every object, HMAC-SHA-256 for names and derived keys.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const NONCE: usize = 24;
const TAG: usize = 16;
/// How much longer a sealed object is than what it holds.
pub const OVERHEAD: usize = NONCE + TAG;

/// A 256-bit secret, wiped when dropped and never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(Zeroizing<[u8; 32]>);

impl Key {
    pub fn random() -> Self {
        Self(Zeroizing::new(random()))
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        Some(Self(Zeroizing::new(bytes.try_into().ok()?)))
    }

    pub fn from_hex(s: &str) -> Option<Self> {
        Self::from_slice(&Zeroizing::new(hex::decode(s).ok()?))
    }

    pub fn to_hex(&self) -> Zeroizing<String> {
        Zeroizing::new(hex::encode(*self.0))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// A key for one purpose, so that no key is used for two.
    pub fn derive(&self, purpose: &str) -> Self {
        Self(Zeroizing::new(hmac(self, purpose.as_bytes())))
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

/// Bytes from the operating system's generator. Without one there is nothing
/// safe left to do, so its failure is fatal.
pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    getrandom::fill(&mut out).expect("the operating system has no random number generator");
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KdfParams {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
    pub salt: Vec<u8>,
}

impl KdfParams {
    pub fn fresh() -> Self {
        Self { memory_kib: 64 * 1024, iterations: 3, parallelism: 1, salt: random::<16>().to_vec() }
    }
}

/// A key from a passphrase. None if the parameters are out of range: they are
/// read from files, so they may be damaged or hostile.
pub fn argon2id(passphrase: &str, p: &KdfParams) -> Option<Key> {
    const MAX_MEMORY_KIB: u32 = 1024 * 1024;
    if p.memory_kib > MAX_MEMORY_KIB || p.iterations > 100 {
        return None;
    }
    let params = argon2::Params::new(p.memory_kib, p.iterations, p.parallelism, Some(32)).ok()?;
    let mut key = Zeroizing::new([0u8; 32]);
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), &p.salt, &mut *key)
        .ok()?;
    Some(Key(key))
}

/// nonce (24) || ciphertext || tag (16), bound to `ad` (the object's name).
pub fn seal(key: &Key, plain: &[u8], ad: &[u8]) -> Vec<u8> {
    let nonce = random::<NONCE>();
    let sealed = cipher(key)
        .encrypt(&XNonce::from(nonce), Payload { msg: plain, aad: ad })
        .expect("XChaCha20-Poly1305 only fails past 256 GiB");
    [&nonce[..], &sealed].concat()
}

/// None if the key, the name or a single byte is wrong.
pub fn open(key: &Key, sealed: &[u8], ad: &[u8]) -> Option<Vec<u8>> {
    let (nonce, body) = sealed.split_first_chunk::<NONCE>()?;
    cipher(key).decrypt(&XNonce::from(*nonce), Payload { msg: body, aad: ad }).ok()
}

pub fn hmac(key: &Key, data: &[u8]) -> [u8; 32] {
    hmac_bytes(key.as_bytes(), data)
}

/// With a key of any length, as other protocols have it.
pub fn hmac_bytes(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn cipher(key: &Key) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(&(*key.as_bytes()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_refuses_anything_changed() {
        let key = Key::random();
        let sealed = seal(&key, b"plain", b"name");
        assert_eq!(sealed.len(), 5 + OVERHEAD);
        assert_eq!(open(&key, &sealed, b"name").unwrap(), b"plain");
        assert_ne!(seal(&key, b"plain", b"name"), sealed, "the nonce is fresh every time");
        assert!(open(&key, &sealed, b"other").is_none());
        assert!(open(&Key::random(), &sealed, b"name").is_none());
        assert!(open(&key, &sealed[..10], b"name").is_none());
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(open(&key, &bad, b"name").is_none(), "byte {i}");
        }
    }

    #[test]
    fn hmac_matches_another_implementation() {
        // Computed with Python's hmac module.
        let key = Key::from_slice(&[0x0b; 32]).unwrap();
        assert_eq!(hex::encode(hmac(&key, b"Hi There")), HMAC_HI_THERE);
    }
    const HMAC_HI_THERE: &str = "198a607eb44bfbc69903a0f1cf2bbdc5ba0aa3f3d9ae3c1c7a3b1696a0b68cf7";

    #[test]
    fn passphrase_keys_depend_on_everything() {
        let p = KdfParams { memory_kib: 64, iterations: 1, ..KdfParams::fresh() };
        let k = argon2id("correct horse", &p).unwrap();
        assert!(k == argon2id("correct horse", &p).unwrap());
        assert!(k != argon2id("wrong horse", &p).unwrap());
        let other_salt = KdfParams { salt: vec![7; 16], ..p.clone() };
        assert!(k != argon2id("correct horse", &other_salt).unwrap());
        let hostile = KdfParams { memory_kib: u32::MAX, ..p };
        assert!(argon2id("x", &hostile).is_none());
    }

    #[test]
    fn keys_are_not_printed() {
        assert_eq!(format!("{:?}", Key::random()), "Key(..)");
        let k = Key::random();
        assert!(Key::from_hex(&k.to_hex()).unwrap() == k);
        assert!(Key::from_hex("abcd").is_none());
    }
}
