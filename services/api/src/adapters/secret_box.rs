//! Keys derived from the master key, and AES-256-GCM for secret columns.
//!
//! A saved API key is sealed in its column: AES-GCM with a key of its own purpose (HKDF from the
//! master key), and bound to its row by the associated data, so a value copied to another
//! provider or URL no longer opens. The layout is the Python api's, so databases move between
//! the two: `0x01 | nonce (12) | ciphertext + tag (16)`.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key};
use hkdf::Hkdf;
use rand::Rng;
use sha2::Sha256;

const VERSION: u8 = 1;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;

/// A sealed value that cannot be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SecretBoxError {
    /// Too short, or not this layout's version.
    #[error("not a sealed value")]
    NotSealed,
    /// Another key, another context (row), or damaged data.
    #[error("wrong key or context, or damaged data")]
    CannotOpen,
}

/// A 256-bit key for one purpose (`"columns"`), from the master key: HKDF-SHA256 without a salt,
/// info `voice-tutor/<purpose>`.
///
/// # Panics
/// Never: 32 bytes is a valid HKDF-SHA256 output length.
#[must_use]
pub fn derive_key(master: &[u8; 32], purpose: &str) -> [u8; 32] {
    let mut key = [0; 32];
    Hkdf::<Sha256>::new(None, master)
        .expand(format!("voice-tutor/{purpose}").as_bytes(), &mut key)
        .expect("32 bytes is a valid HKDF-SHA256 length");
    key
}

/// AES-256-GCM with one key.
pub struct SecretBox {
    cipher: Aes256Gcm,
}

impl std::fmt::Debug for SecretBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretBox { .. }")
    }
}

impl SecretBox {
    #[must_use]
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            cipher: Aes256Gcm::new(&Key::<Aes256Gcm>::from(key)),
        }
    }

    /// `0x01 | nonce | ciphertext + tag`, with a fresh random nonce. `context` (the row's
    /// identity) is authenticated: [`SecretBox::open`] needs the same one.
    ///
    /// # Panics
    /// Never for a `&str`: AES-GCM refuses only messages of 64 GiB or more.
    #[must_use]
    pub fn seal(&self, plaintext: &str, context: &str) -> Vec<u8> {
        let mut nonce = [0; NONCE_BYTES];
        rand::rng().fill_bytes(&mut nonce);
        let payload = Payload {
            msg: plaintext.as_bytes(),
            aad: context.as_bytes(),
        };
        let ciphertext = self
            .cipher
            .encrypt(&nonce.into(), payload)
            .expect("AES-GCM seals any value under 64 GiB");
        let mut sealed = Vec::with_capacity(1 + NONCE_BYTES + ciphertext.len());
        sealed.push(VERSION);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&ciphertext);
        sealed
    }

    /// The plaintext of a value sealed with this key and `context`.
    ///
    /// # Errors
    /// [`SecretBoxError::NotSealed`] for a value too short or of another version;
    /// [`SecretBoxError::CannotOpen`] for another key or context, or damaged data.
    pub fn open(&self, sealed: &[u8], context: &str) -> Result<String, SecretBoxError> {
        if sealed.first() != Some(&VERSION) || sealed.len() < 1 + NONCE_BYTES + TAG_BYTES {
            return Err(SecretBoxError::NotSealed);
        }
        let (nonce, ciphertext) = sealed[1..].split_at(NONCE_BYTES);
        let nonce = <[u8; NONCE_BYTES]>::try_from(nonce).map_err(|_| SecretBoxError::NotSealed)?;
        let payload = Payload {
            msg: ciphertext,
            aad: context.as_bytes(),
        };
        let plaintext = self
            .cipher
            .decrypt(&nonce.into(), payload)
            .map_err(|_| SecretBoxError::CannotOpen)?;
        // Python would crash on bytes that are not UTF-8; here they cannot be opened.
        String::from_utf8(plaintext).map_err(|_| SecretBoxError::CannotOpen)
    }
}
