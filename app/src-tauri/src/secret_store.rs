//! The system's own password store (macOS Keychain, Windows Credential Manager, Linux Secret Service) keeps the one key
//! that encrypts connector sign-ins; see `phdeskai_core::vault`.

use phdeskai_core::vault::KeyStore;
use std::sync::mpsc;
use std::time::Duration;

const SERVICE: &str = "io.github.jahidmunshi99.phdeskai";
const ITEM: &str = "connector-secrets-key";
/// The system may ask the user first ("PhDeskAI wants to use your keychain"): time to answer, then go on without it.
const WAIT: Duration = Duration::from_secs(90);

pub struct SystemStore;

/// On a thread of its own: the Linux client runs its own event loop, which may not start inside the app's.
fn ask<T: Send + 'static>(f: impl FnOnce(keyring::Entry) -> keyring::Result<T> + Send + 'static) -> Result<T, keyring::Error> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(keyring::Entry::new(SERVICE, ITEM).and_then(f));
    });
    rx.recv_timeout(WAIT).unwrap_or_else(|_| Err(keyring::Error::NoStorageAccess("no answer from the password store".into())))
}

impl KeyStore for SystemStore {
    fn get(&self) -> Result<Option<Vec<u8>>, String> {
        match ask(|e| e.get_secret()) {
            Ok(k) => Ok(Some(k)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, key: &[u8]) -> Result<(), String> {
        let key = key.to_vec();
        ask(move |e| e.set_secret(&key)).map_err(|e| e.to_string())
    }
}
