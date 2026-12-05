//! Per-thread stand-in for the OS keyring so unit tests can drive the keyring path without ever
//! constructing a `keyring::Entry`.

use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Quirk {
    /// Stores and returns only the first line of a secret.
    TruncateAtNewline,
    /// Refuses to write a multi-line secret and keeps whatever it already held.
    RejectMultiline,
    /// Faithful.
    None,
}

struct Fake {
    entries: HashMap<String, String>,
    quirk: Quirk,
}

thread_local! {
    static FAKE: RefCell<Option<Fake>> = const { RefCell::new(None) };
}

pub(super) fn install(quirk: Quirk) {
    FAKE.with(|f| {
        *f.borrow_mut() = Some(Fake {
            entries: HashMap::new(),
            quirk,
        });
    });
}

pub(super) fn installed() -> bool {
    FAKE.with(|f| f.borrow().is_some())
}

pub(super) fn held(key: &str) -> Option<String> {
    FAKE.with(|f| f.borrow().as_ref()?.entries.get(key).cloned())
}

pub(super) fn read(key: &str) -> Option<Result<String, keyring::Error>> {
    FAKE.with(|f| {
        let fake = f.borrow();
        let fake = fake.as_ref()?;
        Some(
            fake.entries
                .get(key)
                .cloned()
                .ok_or(keyring::Error::NoEntry),
        )
    })
}

pub(super) fn write(key: &str, value: &str) -> Option<Result<(), keyring::Error>> {
    FAKE.with(|f| {
        let mut fake = f.borrow_mut();
        let fake = fake.as_mut()?;
        let stored = match fake.quirk {
            Quirk::TruncateAtNewline => value.lines().next().unwrap_or("").to_string(),
            Quirk::RejectMultiline if value.contains('\n') => {
                return Some(Err(keyring::Error::Invalid(
                    "value".into(),
                    "multi-line secrets are not accepted".into(),
                )));
            }
            _ => value.to_string(),
        };
        fake.entries.insert(key.to_string(), stored);
        Some(Ok(()))
    })
}

pub(super) fn delete(key: &str) -> Option<Result<(), keyring::Error>> {
    FAKE.with(|f| {
        let mut fake = f.borrow_mut();
        let fake = fake.as_mut()?;
        Some(
            fake.entries
                .remove(key)
                .map(|_| ())
                .ok_or(keyring::Error::NoEntry),
        )
    })
}
