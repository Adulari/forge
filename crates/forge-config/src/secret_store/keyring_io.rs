//! Raw keyring calls, bounded by the keyring timeout; unit tests swap in a per-thread fake.

use super::{keyring_call, KEYRING_SERVICE};

pub(super) fn kr_read(key: &str) -> Option<Result<String, keyring::Error>> {
    #[cfg(test)]
    if let Some(result) = super::fake_keyring::read(key) {
        return Some(result);
    }
    let key = key.to_string();
    keyring_call("read", move || {
        keyring::Entry::new(KEYRING_SERVICE, &key).and_then(|entry| entry.get_password())
    })
}

pub(super) fn kr_write(key: &str, value: &str) -> Option<Result<(), keyring::Error>> {
    #[cfg(test)]
    if let Some(result) = super::fake_keyring::write(key, value) {
        return Some(result);
    }
    let (key, value) = (key.to_string(), value.to_string());
    keyring_call("write", move || {
        keyring::Entry::new(KEYRING_SERVICE, &key).and_then(|entry| entry.set_password(&value))
    })
}

pub(super) fn kr_delete(key: &str) -> Option<Result<(), keyring::Error>> {
    #[cfg(test)]
    if let Some(result) = super::fake_keyring::delete(key) {
        return Some(result);
    }
    let key = key.to_string();
    keyring_call("delete", move || {
        keyring::Entry::new(KEYRING_SERVICE, &key).and_then(|entry| entry.delete_credential())
    })
}
