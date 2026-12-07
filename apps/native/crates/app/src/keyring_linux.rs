//! The account session and provider keys in the desktop keyring (the
//! freedesktop Secret Service: GNOME Keyring, KWallet, KeePassXC; the secret
//! portal inside Flatpak), as macOS keeps them in the login Keychain. Items
//! are found by service and account (the Keychain's generic-password
//! attributes) plus the profile, so a development profile never reads the
//! person's own account. An item still in the profile's owner-only file
//! (`cloud/secrets/`, earlier Linux builds) moves into the keyring the first
//! time it is read and its file is removed. With no keyring on the session bus
//! the file stays the store, and `fell_back` says so once for the Error Log.
use crate::cloud::{Items, ProfileItems};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const APPLICATION: &str = "com.trypowermove.Powermove";

/// Why the keyring couldn't answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// No Secret Service (or portal) on this session.
    Unavailable,
    /// The keyring is there but refused (locked and the prompt dismissed, …).
    Failed(String),
}

/// A secret store addressed by attributes.
pub trait SecretStore: Send {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, StoreError>;
    fn write(&mut self, service: &str, account: &str, bytes: &[u8]) -> Result<(), StoreError>;
    fn delete(&mut self, service: &str, account: &str) -> Result<(), StoreError>;
}

static FELL_BACK: AtomicBool = AtomicBool::new(false);
static NOTED: AtomicBool = AtomicBool::new(false);

/// True once (for the Error Log) after a secret was kept in the profile file
/// because the keyring couldn't take it.
pub fn take_fallback_note() -> bool {
    FELL_BACK.load(Ordering::Acquire) && !NOTED.swap(true, Ordering::AcqRel)
}
fn fell_back() {
    FELL_BACK.store(true, Ordering::Release);
}

/// The keyring first, the profile's owner-only files as the migration source
/// and the fallback. `Items::read` takes `&self`, so a move into the keyring
/// on read goes through the locks.
pub struct KeyringItems<S: SecretStore> {
    store: std::sync::Mutex<S>,
    file: std::sync::Mutex<Box<dyn Items>>,
}
impl<S: SecretStore> KeyringItems<S> {
    pub fn with_store(store: S, file: Box<dyn Items>) -> Self {
        Self {
            store: std::sync::Mutex::new(store),
            file: std::sync::Mutex::new(file),
        }
    }
}
impl KeyringItems<SecretService> {
    pub fn new(profile: &Path) -> Box<dyn Items> {
        let file = Box::new(ProfileItems::new(profile));
        // The profile file only, as before (headless hosts, CI, a desktop
        // whose keyring should never be asked).
        if std::env::var_os("PM_NATIVE_SECRET_STORE").is_some_and(|v| v == "file") {
            return file;
        }
        Box::new(Self::with_store(SecretService::new(profile), file))
    }
}
impl<S: SecretStore> Items for KeyringItems<S> {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        match store.read(service, account) {
            Ok(Some(bytes)) => Ok(Some(bytes)),
            Ok(None) => {
                let Some(bytes) = file.read(service, account)? else {
                    return Ok(None);
                };
                // An earlier build's plaintext item moves into the keyring.
                if store.write(service, account, &bytes).is_ok() {
                    let _ = file.delete(service, account);
                }
                Ok(Some(bytes))
            }
            Err(_) => {
                fell_back();
                file.read(service, account)
            }
        }
    }
    fn write(&mut self, service: &str, account: &str, bytes: &[u8]) -> Result<(), String> {
        let store = self.store.get_mut().unwrap_or_else(|e| e.into_inner());
        let file = self.file.get_mut().unwrap_or_else(|e| e.into_inner());
        match store.write(service, account, bytes) {
            Ok(()) => {
                // The keyring holds it now: no plaintext copy stays behind.
                let _ = file.delete(service, account);
                Ok(())
            }
            Err(_) => {
                fell_back();
                file.write(service, account, bytes)
            }
        }
    }
    fn delete(&mut self, service: &str, account: &str) -> Result<(), String> {
        let store = self.store.get_mut().unwrap_or_else(|e| e.into_inner());
        let file = self.file.get_mut().unwrap_or_else(|e| e.into_inner());
        let removed = file.delete(service, account);
        match store.delete(service, account) {
            Ok(()) | Err(StoreError::Unavailable) => removed,
            Err(StoreError::Failed(e)) => removed.and(Err(e)),
        }
    }
}

/// The Secret Service through `oo7` (D-Bus, or the secret portal when
/// sandboxed), blocking: callers are service workers, as the Keychain's are.
pub struct SecretService {
    profile: String,
}
impl SecretService {
    pub fn new(profile: &Path) -> Self {
        Self {
            profile: profile.to_string_lossy().into_owned(),
        }
    }
    fn attributes<'a>(&'a self, service: &'a str, account: &'a str) -> [(&'a str, &'a str); 4] {
        [
            ("application", APPLICATION),
            ("profile", &self.profile),
            ("service", service),
            ("account", account),
        ]
    }
}
fn keyring() -> Result<&'static oo7::Keyring, StoreError> {
    static KEYRING: std::sync::OnceLock<oo7::Keyring> = std::sync::OnceLock::new();
    if let Some(keyring) = KEYRING.get() {
        return Ok(keyring);
    }
    // Secret Service is D-Bus activated and can appear after Powermove starts
    // (a desktop keyring starting with the session, or a person unlocking it
    // later). Cache a working connection, but never cache its earlier absence.
    let keyring = futures_lite::future::block_on(oo7::Keyring::new()).map_err(|_| StoreError::Unavailable)?;
    let _ = KEYRING.set(keyring);
    KEYRING.get().ok_or(StoreError::Unavailable)
}
fn failed(e: oo7::Error) -> StoreError {
    StoreError::Failed(format!("The keyring refused ({e})"))
}
impl SecretStore for SecretService {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let keyring = keyring()?;
        futures_lite::future::block_on(async {
            let items = keyring
                .search_items(&self.attributes(service, account))
                .await
                .map_err(failed)?;
            let Some(item) = items.into_iter().next() else {
                return Ok(None);
            };
            if item.is_locked().await.map_err(failed)? {
                item.unlock().await.map_err(failed)?;
            }
            Ok(Some(item.secret().await.map_err(failed)?.to_vec()))
        })
    }
    fn write(&mut self, service: &str, account: &str, bytes: &[u8]) -> Result<(), StoreError> {
        let keyring = keyring()?;
        let label = format!("Powermove: {service}");
        futures_lite::future::block_on(async {
            keyring.unlock().await.map_err(failed)?;
            keyring
                .create_item(
                    &label,
                    &self.attributes(service, account),
                    bytes.to_vec(),
                    true,
                )
                .await
                .map_err(failed)
        })
    }
    fn delete(&mut self, service: &str, account: &str) -> Result<(), StoreError> {
        let keyring = keyring()?;
        futures_lite::future::block_on(keyring.delete(&self.attributes(service, account)))
            .map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Memory {
        items: HashMap<(String, String), Vec<u8>>,
        unavailable: bool,
    }
    impl SecretStore for Memory {
        fn read(&self, s: &str, a: &str) -> Result<Option<Vec<u8>>, StoreError> {
            if self.unavailable {
                return Err(StoreError::Unavailable);
            }
            Ok(self.items.get(&(s.into(), a.into())).cloned())
        }
        fn write(&mut self, s: &str, a: &str, b: &[u8]) -> Result<(), StoreError> {
            if self.unavailable {
                return Err(StoreError::Unavailable);
            }
            self.items.insert((s.into(), a.into()), b.to_vec());
            Ok(())
        }
        fn delete(&mut self, s: &str, a: &str) -> Result<(), StoreError> {
            if self.unavailable {
                return Err(StoreError::Unavailable);
            }
            self.items.remove(&(s.into(), a.into()));
            Ok(())
        }
    }
    fn profile() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn writes_go_to_the_keyring_and_remove_the_plaintext_file() {
        let dir = profile();
        let mut legacy = ProfileItems::new(dir.path());
        legacy.write("svc", "acct", b"old").unwrap();
        let mut items =
            KeyringItems::with_store(Memory::default(), Box::new(ProfileItems::new(dir.path())));
        items.write("svc", "acct", b"new").unwrap();
        assert_eq!(
            items.read("svc", "acct").unwrap().as_deref(),
            Some(&b"new"[..])
        );
        assert_eq!(legacy.read("svc", "acct").unwrap(), None);
    }

    #[test]
    fn a_profile_file_moves_into_the_keyring() {
        let dir = profile();
        ProfileItems::new(dir.path())
            .write("svc", "acct", b"tok")
            .unwrap();
        let mut items =
            KeyringItems::with_store(Memory::default(), Box::new(ProfileItems::new(dir.path())));
        assert_eq!(
            items.read("svc", "acct").unwrap().as_deref(),
            Some(&b"tok"[..])
        );
        assert_eq!(items.store.get_mut().unwrap().items.len(), 1);
        assert_eq!(
            ProfileItems::new(dir.path()).read("svc", "acct").unwrap(),
            None
        );
        assert_eq!(
            items.read("svc", "acct").unwrap().as_deref(),
            Some(&b"tok"[..])
        );
    }

    #[test]
    fn without_a_keyring_the_profile_file_is_the_store() {
        let dir = profile();
        let store = Memory {
            unavailable: true,
            ..Default::default()
        };
        let mut items = KeyringItems::with_store(store, Box::new(ProfileItems::new(dir.path())));
        items.write("svc", "acct", b"tok").unwrap();
        assert_eq!(
            ProfileItems::new(dir.path())
                .read("svc", "acct")
                .unwrap()
                .as_deref(),
            Some(&b"tok"[..])
        );
        assert_eq!(
            items.read("svc", "acct").unwrap().as_deref(),
            Some(&b"tok"[..])
        );
        assert!(take_fallback_note());
        assert!(!take_fallback_note());
        items.delete("svc", "acct").unwrap();
        assert_eq!(items.read("svc", "acct").unwrap(), None);
    }

    #[test]
    fn delete_clears_the_keyring_and_the_file() {
        let dir = profile();
        ProfileItems::new(dir.path())
            .write("svc", "acct", b"file")
            .unwrap();
        let mut items =
            KeyringItems::with_store(Memory::default(), Box::new(ProfileItems::new(dir.path())));
        items
            .store
            .get_mut()
            .unwrap()
            .write("svc", "acct", b"ring")
            .unwrap();
        items.delete("svc", "acct").unwrap();
        assert_eq!(items.read("svc", "acct").unwrap(), None);
    }

    /// Live GNOME Keyring validation: run explicitly with the session bus in
    /// the environment (`--ignored`). Not part of the suite: CI and headless
    /// hosts have no keyring.
    #[test]
    #[ignore]
    fn live_secret_service_round_trip() {
        let dir = profile();
        let mut service = SecretService::new(dir.path());
        let bytes = b"live-round-trip";
        service.write("validation", "live", bytes).expect("write");
        assert_eq!(
            service.read("validation", "live").expect("read").as_deref(),
            Some(&bytes[..])
        );
        service.delete("validation", "live").expect("delete");
        assert_eq!(service.read("validation", "live").expect("read2"), None);
    }
}
