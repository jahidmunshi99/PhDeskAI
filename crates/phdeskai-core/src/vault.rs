//! Secrets at rest: connector sign-ins, header and environment values are encrypted with a key that the system's own
//! password store keeps (macOS Keychain, Windows Credential Manager, Linux Secret Service).
//!
//! - Only ONE small item goes into the password store: a random 32-byte key. The secrets stay in PhDeskAI's private
//!   files (0600), sealed with AES-256-GCM. (Windows limits an item to 2,560 bytes: many sign-ins are longer.)
//! - Where no password store answers (a Linux desktop without one) values are stored as before: plain, in the 0600
//!   file. `protected()` tells the window which of the two it is, so it never claims more than is true.
//! - A sealed value is bound to its place (`aad`): it cannot be moved to another connector or name.

use crate::{Error, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use std::sync::{Arc, Mutex};

const PREFIX: &str = "phdk-sealed-1:";
const NONCE: usize = 12;

/// Where the key lives. `get`: None = nothing stored yet; Err = the store cannot be used (locked, refused, missing).
pub trait KeyStore: Send + Sync {
    fn get(&self) -> std::result::Result<Option<Vec<u8>>, String>;
    fn set(&self, key: &[u8]) -> std::result::Result<(), String>;
}

enum State {
    Unasked,
    Ready([u8; 32]),
    /// The password store refused or is missing: not asked again in this run (each ask may show a system prompt).
    Unusable,
}

pub struct Vault {
    keys: Option<Arc<dyn KeyStore>>,
    state: Mutex<State>,
}

pub fn is_sealed(s: &str) -> bool {
    s.starts_with(PREFIX)
}

impl Vault {
    /// No password store: values stay plain (tests, tools).
    pub fn none() -> Self {
        Vault { keys: None, state: Mutex::new(State::Unusable) }
    }

    pub fn new(keys: Arc<dyn KeyStore>) -> Self {
        Vault { keys: Some(keys), state: Mutex::new(State::Unasked) }
    }

    /// The key, made on first use.
    fn key(&self) -> Option<LessSafeKey> {
        let mut st = self.state.lock().unwrap();
        if matches!(*st, State::Unasked) {
            *st = self.keys.as_ref().and_then(|k| load_or_make(k.as_ref())).map_or(State::Unusable, State::Ready);
        }
        match &*st {
            State::Ready(k) => UnboundKey::new(&AES_256_GCM, k).ok().map(LessSafeKey::new),
            _ => None,
        }
    }

    /// Whether secrets saved now are encrypted. Asks the password store the first time.
    pub fn protected(&self) -> bool {
        self.key().is_some()
    }

    /// Encrypts `plain` for the place `aad`. Without a password store it comes back unchanged.
    pub fn seal(&self, plain: &str, aad: &str) -> Result<String> {
        if plain.is_empty() || is_sealed(plain) {
            return Ok(plain.to_string());
        }
        let Some(key) = self.key() else { return Ok(plain.to_string()) };
        let mut nonce = [0u8; NONCE];
        SystemRandom::new().fill(&mut nonce).map_err(|_| Error::msg("no random numbers available"))?;
        let mut buf = plain.as_bytes().to_vec();
        key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut buf).map_err(|_| Error::msg("encryption failed"))?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&buf);
        Ok(format!("{PREFIX}{}", B64.encode(out)))
    }

    /// The value behind `s` (a plain value is returned as it is).
    pub fn open(&self, s: &str, aad: &str) -> std::result::Result<String, Closed> {
        let Some(body) = s.strip_prefix(PREFIX) else { return Ok(s.to_string()) };
        let key = self.key().ok_or(Closed::Locked)?;
        let mut raw = B64.decode(body).map_err(|_| Closed::Lost)?;
        if raw.len() <= NONCE {
            return Err(Closed::Lost);
        }
        let mut data = raw.split_off(NONCE);
        let nonce = Nonce::try_assume_unique_for_key(&raw).map_err(|_| Closed::Lost)?;
        let plain = key.open_in_place(nonce, Aad::from(aad.as_bytes()), &mut data).map_err(|_| Closed::Lost)?;
        String::from_utf8(plain.to_vec()).map_err(|_| Closed::Lost)
    }
}

/// Why a sealed value could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    /// The password store did not give the key: the value may still be good, so it must not be overwritten.
    Locked,
    /// Sealed with another key (a backup from another computer, a reset password store) or damaged.
    Lost,
}

fn load_or_make(k: &dyn KeyStore) -> Option<[u8; 32]> {
    match k.get() {
        Ok(Some(v)) => v.try_into().ok(),
        Ok(None) => {
            let mut key = [0u8; 32];
            SystemRandom::new().fill(&mut key).ok()?;
            k.set(&key).ok()?;
            // Used only once it can really be read back: a store that forgets would lose every sign-in.
            (k.get().ok()??.as_slice() == key).then_some(key)
        }
        Err(_) => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[derive(Default)]
    pub struct Mem {
        pub key: Mutex<Option<Vec<u8>>>,
        pub refuse: bool,
    }
    impl KeyStore for Mem {
        fn get(&self) -> std::result::Result<Option<Vec<u8>>, String> {
            if self.refuse {
                return Err("locked".into());
            }
            Ok(self.key.lock().unwrap().clone())
        }
        fn set(&self, key: &[u8]) -> std::result::Result<(), String> {
            *self.key.lock().unwrap() = Some(key.to_vec());
            Ok(())
        }
    }

    #[test]
    fn sealed_values_open_only_in_their_own_place() {
        let keys = Arc::new(Mem::default());
        let v = Vault::new(keys.clone());
        let s = v.seal("tok-123", "a/Authorization").unwrap();
        assert!(is_sealed(&s) && !s.contains("tok-123"));
        assert_ne!(s, v.seal("tok-123", "a/Authorization").unwrap(), "a new nonce each time");
        assert_eq!(v.open(&s, "a/Authorization").unwrap(), "tok-123");
        assert_eq!(v.open(&s, "b/Authorization"), Err(Closed::Lost));
        // The next start reads the same key back.
        assert_eq!(Vault::new(keys).open(&s, "a/Authorization").unwrap(), "tok-123");
        // Another computer's key does not open it.
        assert_eq!(Vault::new(Arc::new(Mem::default())).open(&s, "a/Authorization"), Err(Closed::Lost));
    }

    #[test]
    fn without_a_password_store_values_stay_as_before() {
        for v in [Vault::none(), Vault::new(Arc::new(Mem { refuse: true, ..Default::default() }))] {
            assert!(!v.protected());
            assert_eq!(v.seal("x", "a").unwrap(), "x");
            assert_eq!(v.open("x", "a").unwrap(), "x");
            assert_eq!(v.open("phdk-sealed-1:AAAA", "a"), Err(Closed::Locked));
        }
    }
}
