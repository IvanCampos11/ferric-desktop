//! Client token storage in the OS keychain (Keychain on macOS, Credential
//! Manager on Windows, Secret Service on Linux). One entry per server URL.

use keyring_core::api::CredentialStoreApi;
use keyring_core::Entry;

use crate::error::Result;

const SERVICE: &str = "dev.ferric.desktop";

// A store is opened for each call, so a keychain service that was down or
// restarted is picked up the next time.
//
// The service and user names (and on Linux the `target` attribute) must stay as
// they are: they are how tokens saved by earlier versions are found.
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
fn entry(server: &str) -> Result<Entry> {
    let store = dbus_secret_service_keyring_store::Store::new()?;
    let modifiers = std::collections::HashMap::from([("target", "default")]);
    Ok(store.build(SERVICE, server, Some(&modifiers))?)
}

#[cfg(target_os = "macos")]
fn entry(server: &str) -> Result<Entry> {
    let store = apple_native_keyring_store::keychain::Store::new()?;
    Ok(store.build(SERVICE, server, None)?)
}

#[cfg(target_os = "windows")]
fn entry(server: &str) -> Result<Entry> {
    let store = windows_native_keyring_store::Store::new()?;
    Ok(store.build(SERVICE, server, None)?)
}

pub fn load(server: &str) -> Result<Option<String>> {
    match entry(server)?.get_password() {
        Ok(token) => Ok(Some(token)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn save(server: &str, token: &str) -> Result<()> {
    Ok(entry(server)?.set_password(token)?)
}

pub fn delete(server: &str) -> Result<()> {
    match entry(server)?.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
