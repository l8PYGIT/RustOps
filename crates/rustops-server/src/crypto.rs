use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use thiserror::Error;

pub const NONCE_LEN: usize = 24;
pub const KEY_LEN: usize = 32;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("key I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid master key length (expected 32 bytes)")]
    InvalidKeyLength,
    #[error("invalid nonce length (expected 24 bytes)")]
    InvalidNonceLength,
    #[error("AEAD encryption/decryption failed")]
    Aead,
}

#[derive(Clone)]
pub struct SecretsCipher {
    key: [u8; KEY_LEN],
    key_version: i64,
}

impl SecretsCipher {
    pub fn from_bytes(key: [u8; KEY_LEN], key_version: i64) -> Self {
        Self { key, key_version }
    }

    /// Loads a 32-byte key from `path`, or generates and persists one (`0600`) if missing.
    pub fn load_or_create(path: &Path) -> Result<Self, CryptoError> {
        if path.exists() {
            let raw = fs::read(path)?;
            let key: [u8; KEY_LEN] = raw.try_into().map_err(|_| CryptoError::InvalidKeyLength)?;
            return Ok(Self {
                key,
                key_version: 1,
            });
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut key = [0u8; KEY_LEN];
        rand::rngs::OsRng.fill_bytes(&mut key);
        fs::write(path, key)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            key,
            key_version: 1,
        })
    }

    pub fn ephemeral() -> Self {
        let mut key = [0u8; KEY_LEN];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self {
            key,
            key_version: 1,
        }
    }

    pub fn key_version(&self) -> i64 {
        self.key_version
    }

    pub fn encrypt(&self, plaintext: &[u8]) -> Result<(Vec<u8>, [u8; NONCE_LEN]), CryptoError> {
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let mut nonce = [0u8; NONCE_LEN];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let ct = cipher
            .encrypt(XNonce::from_slice(&nonce), plaintext)
            .map_err(|_| CryptoError::Aead)?;
        Ok((ct, nonce))
    }

    pub fn decrypt(&self, ciphertext: &[u8], nonce: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if nonce.len() != NONCE_LEN {
            return Err(CryptoError::InvalidNonceLength);
        }
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        cipher
            .decrypt(XNonce::from_slice(nonce), ciphertext)
            .map_err(|_| CryptoError::Aead)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xchacha20_roundtrip_uses_unique_nonces_and_detects_tampering() {
        let cipher = SecretsCipher::ephemeral();
        let (ct1, n1) = cipher.encrypt(b"db_pass_super_secret").unwrap();
        let (ct2, n2) = cipher.encrypt(b"db_pass_super_secret").unwrap();
        assert_ne!(n1, n2);
        assert_ne!(ct1, ct2);
        assert_eq!(cipher.decrypt(&ct1, &n1).unwrap(), b"db_pass_super_secret");

        let mut tampered = ct1.clone();
        tampered[0] ^= 0xff;
        assert!(cipher.decrypt(&tampered, &n1).is_err());
    }
}
