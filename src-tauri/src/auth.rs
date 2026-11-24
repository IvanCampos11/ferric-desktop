//! Client token storage in the OS keychain (Keychain on macOS, Credential
//! Manager on Windows, Secret Service on Linux). One entry per server URL.

use keyring::Entry;

use crate::error::Result;

const SERVICE: &str = "dev.ferric.desktop";

fn entry(server: &str) -> Result<Entry> {
    Ok(Entry::new(SERVICE, server)?)
}

pub fn load(server: &str) -> Result<Option<String>> {
    match entry(server)?.get_password() {
        Ok(token) => Ok(Some(token)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn save(server: &str, token: &str) -> Result<()> {
    Ok(entry(server)?.set_password(token)?)
}

pub fn delete(server: &str) -> Result<()> {
    match entry(server)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
