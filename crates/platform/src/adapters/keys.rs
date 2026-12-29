// SPDX-License-Identifier: AGPL-3.0-only

//! The index's key material.
//!
//! The design's §14.1 says the per-user key comes from the operating
//! system's keyring and that the key is **never plaintext on disk**. This
//! is the material beside the index that makes that true, and it holds one
//! of two things:
//!
//! * **A random key, protected by the operating system** (the strategy
//!   the design names: DPAPI on Windows, the Keychain on macOS,
//!   `secret-service` on Linux). The key is 32 random bytes; the
//!   operating system encrypts them under the user's own credentials; and
//!   the file on disk is a blob that is useless to anybody else. The
//!   reader does not have to remember a passphrase — the login IS the
//!   key's protection.
//! * **A salt and an iteration count**, and the key is DERIVED from the
//!   passphrase with PBKDF2-HMAC-SHA256. This is the documented fallback
//!   for a machine with no keyring the product can use, and it is the
//!   route the platforms without one take.
//!
//! **The passphrase itself is NEVER written down.** The caller supplies
//! it, the platform does not keep it, and the file holds neither the
//! passphrase nor — on the keyring route — the key.
//!
//! The file says which strategy it holds, so a reader knows what to ask
//! for: the salt, or the operating system.

use std::io;
use std::path::{Path, PathBuf};

use rgy_core::kdf::{DEFAULT_ITERATIONS, SALT_LEN, pbkdf2_sha256};

use crate::adapters::keyring;

/// The file that holds the key material.
pub const KEY_FILE: &str = "key.salt";
/// The magic of that file.
const MAGIC: &[u8; 4] = b"RGYK";
/// The version of that file.
const VERSION: u32 = 2;
/// The header's length: the magic, the version, the strategy and the
/// payload's length.
const HEADER_LEN: usize = 16;

/// How the key is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Derived from a passphrase with PBKDF2-HMAC-SHA256.
    ///
    /// The file holds the salt and the iteration count, and neither is a
    /// secret: the salt makes two indexes with the same passphrase have
    /// different keys, and the iteration count is a cost that can be
    /// raised later.
    Passphrase,
    /// A random key, protected by the operating system.
    ///
    /// The file holds the platform's blob, and the platform is what opens
    /// it — with the user's own credentials, and without asking.
    Keyring,
}

impl Strategy {
    /// The code the file holds.
    fn code(self) -> u32 {
        match self {
            Self::Passphrase => 0,
            Self::Keyring => 1,
        }
    }

    /// The strategy of a code.
    fn from(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Passphrase),
            1 => Some(Self::Keyring),
            _ => None,
        }
    }

    /// The name the reader sees.
    pub fn name(self) -> &'static str {
        match self {
            Self::Passphrase => "a passphrase (PBKDF2-HMAC-SHA256)",
            Self::Keyring => "the operating system's keyring",
        }
    }
}

/// The key material beside an index.
#[derive(Debug, Clone)]
pub struct KeyStore {
    path: PathBuf,
}

impl KeyStore {
    /// The key store beside a root directory.
    pub fn new(root: &Path) -> Self {
        Self {
            path: root.join(KEY_FILE),
        }
    }

    /// The file the key material lives in.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the index has key material at all.
    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// How the key is held, if there is key material.
    pub fn strategy(&self) -> io::Result<Strategy> {
        let bytes = std::fs::read(&self.path)?;
        let (strategy, _) = parse_header(&bytes)?;
        Ok(strategy)
    }

    /// Create the key material, with the key protected by the operating
    /// system.
    ///
    /// This is the route the design names, and it is the one a machine
    /// with a keyring takes: the reader does not have to remember
    /// anything, and the key on disk is the operating system's business.
    ///
    /// Where the operating system keeps ONE key of the product's per user
    /// — the kernel's keyring on Linux — the key it already holds is the
    /// one this index is named with, and a secret is minted only where
    /// there is none to name: the key is 32 random bytes from the system's
    /// entropy source, and never from a counter. A second index that
    /// minted its own took the key from under the first — MEASURED on the
    /// CachyOS box on 2026-12-25, and `keyring.rs` says how.
    pub fn create_with_a_keyring(&self) -> io::Result<()> {
        let blob = match keyring::held() {
            Some(blob) => blob,
            None => {
                let mut secret = [0u8; 32];
                if !crate::adapters::ids::random_bytes(&mut secret) {
                    return Err(io::Error::other(
                        "the system's entropy source did not answer",
                    ));
                }
                keyring::protect(&secret).map_err(io::Error::other)?
            }
        };
        self.write(Strategy::Keyring, &blob)
    }

    /// Whether the key material names a key the operating system no longer
    /// holds.
    ///
    /// Only the keyring route loses a key this way — the passphrase route
    /// derives it again — and a store whose key is gone is one nobody can
    /// open, on any machine. The reader is told so, and the material is
    /// made again over it.
    pub fn gone(&self) -> io::Result<bool> {
        let bytes = std::fs::read(&self.path)?;
        let (strategy, payload) = parse_header(&bytes)?;
        Ok(strategy == Strategy::Keyring && keyring::gone(payload))
    }

    /// Create the key material for the passphrase route: a salt and an
    /// iteration count, and nothing else.
    ///
    /// The salt comes from the operating system's entropy source and never
    /// from a counter: a salt an attacker can predict is a salt that buys
    /// nothing.
    pub fn create_with_a_passphrase(&self) -> io::Result<()> {
        let mut salt = [0u8; SALT_LEN];
        if !crate::adapters::ids::random_bytes(&mut salt) {
            return Err(io::Error::other(
                "the system's entropy source did not answer",
            ));
        }
        let mut payload = Vec::with_capacity(4 + SALT_LEN);
        payload.extend_from_slice(&DEFAULT_ITERATIONS.to_le_bytes());
        payload.extend_from_slice(&salt);
        self.write(Strategy::Passphrase, &payload)
    }

    /// Write the key material.
    pub fn write(&self, strategy: Strategy, payload: &[u8]) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut bytes = Vec::with_capacity(HEADER_LEN + payload.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&strategy.code().to_le_bytes());
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
        std::fs::write(&self.path, &bytes)
    }

    /// The key, however it is held.
    ///
    /// The keyring route needs no passphrase: the operating system opens
    /// the blob with the user's own credentials. The passphrase route needs
    /// one, and refuses without it.
    pub fn key(&self, passphrase: Option<&[u8]>) -> Result<[u8; 32], String> {
        let bytes =
            std::fs::read(&self.path).map_err(|e| format!("cannot read the key material: {e}"))?;
        let (strategy, payload) = parse_header(&bytes).map_err(|e| e.to_string())?;
        match strategy {
            Strategy::Keyring => {
                let secret =
                    keyring::unprotect(payload).map_err(|e| format!("cannot open the key: {e}"))?;
                if secret.len() != 32 {
                    return Err(String::from(
                        "the operating system gave back a key of the wrong length",
                    ));
                }
                let mut key = [0u8; 32];
                key.copy_from_slice(&secret);
                Ok(key)
            }
            Strategy::Passphrase => {
                let passphrase = passphrase.ok_or_else(|| {
                    String::from(
                        "the index's key comes from a passphrase; set RGY_INDEX_PASSPHRASE",
                    )
                })?;
                if payload.len() < 4 + SALT_LEN {
                    return Err(String::from("the key material is too short to be one"));
                }
                let iterations = u32::from_le_bytes(payload[..4].try_into().unwrap_or([0; 4]));
                let salt = &payload[4..4 + SALT_LEN];
                let derived = pbkdf2_sha256(passphrase, salt, iterations, 32);
                let mut key = [0u8; 32];
                key.copy_from_slice(&derived);
                Ok(key)
            }
        }
    }

    /// The iteration count, on the passphrase route.
    pub fn iterations(&self) -> io::Result<u32> {
        let bytes = std::fs::read(&self.path)?;
        let (strategy, payload) = parse_header(&bytes)?;
        if strategy != Strategy::Passphrase || payload.len() < 4 {
            return Ok(0);
        }
        Ok(u32::from_le_bytes(
            payload[..4].try_into().unwrap_or([0; 4]),
        ))
    }
}

/// The strategy and the payload of a key file.
fn parse_header(bytes: &[u8]) -> io::Result<(Strategy, &[u8])> {
    if bytes.len() < HEADER_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the key file is too short to be one",
        ));
    }
    if &bytes[0..4] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the key file is not this program's",
        ));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap_or([0; 4]));
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the key file's version is not this one",
        ));
    }
    let strategy = Strategy::from(u32::from_le_bytes(
        bytes[8..12].try_into().unwrap_or([0; 4]),
    ))
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the key file's strategy is not one this program knows",
        )
    })?;
    let length = u32::from_le_bytes(bytes[12..16].try_into().unwrap_or([0; 4])) as usize;
    let end = HEADER_LEN
        .checked_add(length)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the key file is truncated"))?;
    if bytes.len() < end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the key file is truncated",
        ));
    }
    Ok((strategy, &bytes[HEADER_LEN..end]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("rgy-keys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_fresh_store_has_no_key_material() {
        let root = scratch("fresh");
        let store = KeyStore::new(&root);
        assert!(!store.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_key_material_round_trips() {
        let root = scratch("round");
        let store = KeyStore::new(&root);
        store.create_with_a_passphrase().unwrap();
        assert!(store.exists());
        assert_eq!(store.strategy().unwrap(), Strategy::Passphrase);
        assert_eq!(store.iterations().unwrap(), DEFAULT_ITERATIONS);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn two_stores_have_different_salts() {
        let one = KeyStore::new(&scratch("one"));
        let two = KeyStore::new(&scratch("two"));
        one.create_with_a_passphrase().unwrap();
        two.create_with_a_passphrase().unwrap();
        assert_ne!(
            one.key(Some(b"pass")).unwrap(),
            two.key(Some(b"pass")).unwrap()
        );
        let _ = std::fs::remove_dir_all(one.path().parent().unwrap());
        let _ = std::fs::remove_dir_all(two.path().parent().unwrap());
    }

    #[test]
    fn the_same_passphrase_gives_the_same_key() {
        let root = scratch("same");
        let store = KeyStore::new(&root);
        store.create_with_a_passphrase().unwrap();
        let a = store.key(Some(b"the passphrase")).unwrap();
        let b = store.key(Some(b"the passphrase")).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, store.key(Some(b"another passphrase")).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_passphrase_route_refuses_without_a_passphrase() {
        let root = scratch("nopass");
        let store = KeyStore::new(&root);
        store.create_with_a_passphrase().unwrap();
        let answer = store.key(None);
        assert!(
            answer.is_err(),
            "the key must not come without a passphrase"
        );
        assert!(
            answer.unwrap_err().contains("RGY_INDEX_PASSPHRASE"),
            "the error must say what is missing"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The keyring route: the key comes from the operating system, and
    /// the file on disk is not the key.
    #[cfg(windows)]
    #[test]
    fn the_keyring_route_needs_no_passphrase() {
        let root = scratch("keyring");
        let store = KeyStore::new(&root);
        store.create_with_a_keyring().unwrap();
        assert_eq!(store.strategy().unwrap(), Strategy::Keyring);

        // The key opens without a passphrase: the login is the protection.
        let key = store.key(None).expect("the keyring opens the key");
        assert_eq!(key.len(), 32);
        assert_eq!(key, store.key(None).unwrap());

        // And the file does not hold the key.
        let bytes = std::fs::read(store.path()).unwrap();
        assert!(
            !bytes.windows(32).any(|w| *w == key),
            "the key is in the key file"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_that_is_not_a_key_file_is_refused() {
        let root = scratch("wrong");
        std::fs::write(root.join(KEY_FILE), b"not a key file at all").unwrap();
        let store = KeyStore::new(&root);
        assert!(store.strategy().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_truncated_key_file_is_refused() {
        let root = scratch("truncated");
        let store = KeyStore::new(&root);
        store.write(Strategy::Passphrase, &[0u8; 8]).unwrap();
        let bytes = std::fs::read(store.path()).unwrap();
        std::fs::write(store.path(), &bytes[..8]).unwrap();
        assert!(store.strategy().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A key file that names a key the kernel no longer holds is gone.
    ///
    /// The reboot's shape, without one: the kernel's keyring is memory,
    /// and the id the file carries names nothing after the next boot.
    /// `i32::MAX` is a serial the kernel handed out for nobody — MEASURED
    /// on the CachyOS box on 2026-12-25: its description answered `Required
    /// key not available` — and the file is written by hand, so the
    /// product's own key is neither made nor touched.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_key_file_naming_a_key_the_kernel_no_longer_holds_is_gone() {
        let root = scratch("gone");
        let store = KeyStore::new(&root);
        store
            .write(Strategy::Keyring, &i32::MAX.to_le_bytes())
            .unwrap();
        assert!(
            store.gone().unwrap(),
            "a keyring key the kernel holds nothing under is gone"
        );
        store.write(Strategy::Passphrase, &[0u8; 40]).unwrap();
        assert!(!store.gone().unwrap(), "the passphrase route loses no key");
        let other_root = scratch("no-file");
        let other = KeyStore::new(&other_root);
        assert!(other.gone().is_err(), "and no file is no answer");
        let _ = std::fs::remove_dir_all(&root);
        // Both folders, on the way out: this one was left in the temporary
        // directory by every run of the suite.
        let _ = std::fs::remove_dir_all(&other_root);
    }
}
