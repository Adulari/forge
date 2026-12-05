//! Remove ONE stored key of a multi-key provider, picked by its masked suffix.

use crate::{secret_store, ConfigError};

/// What [`remove_api_key_by_suffix`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRemoval {
    /// One key was deleted; `remaining` Forge-owned keys are still stored.
    Removed { remaining: usize },
    /// No Forge-owned key ends with the suffix (an env-provided key can't be removed from here).
    NotFound,
    /// More than one stored key ends with the suffix; a longer suffix is needed.
    Ambiguous { matches: usize },
}

/// Delete the single Forge-owned key whose tail equals `suffix` (the `…abcd` fingerprint that
/// `forge auth --list` prints; a leading `…` is accepted). Removing the last key deletes the slot.
///
/// A suffix shorter than 4 characters is refused: it would match keys by chance and the caller is
/// choosing what to destroy.
pub fn remove_api_key_by_suffix(provider: &str, suffix: &str) -> Result<KeyRemoval, ConfigError> {
    let suffix = suffix
        .trim()
        .trim_start_matches('…')
        .trim_start_matches("...");
    if suffix.chars().count() < 4 {
        return Err(ConfigError::Write(
            "a key suffix needs at least 4 characters (the `…abcd` shown by `forge auth <provider> --list`)"
                .into(),
        ));
    }
    let stored = secret_store::get(provider).unwrap_or_default();
    let keys: Vec<&str> = stored
        .split('\n')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .collect();
    let hits = keys.iter().filter(|k| k.ends_with(suffix)).count();
    match hits {
        0 => return Ok(KeyRemoval::NotFound),
        1 => {}
        matches => return Ok(KeyRemoval::Ambiguous { matches }),
    }
    let kept: Vec<&str> = keys.into_iter().filter(|k| !k.ends_with(suffix)).collect();
    if kept.is_empty() {
        secret_store::delete(provider)?;
    } else {
        secret_store::set(provider, &kept.join("\n"))?;
    }
    Ok(KeyRemoval::Removed {
        remaining: kept.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_exactly_the_key_with_that_suffix() {
        let p = "mistral";
        secret_store::set(p, "first-key-AAAA1\nsecond-key-BBBB2\nthird-key-CCCC3").unwrap();
        assert_eq!(
            remove_api_key_by_suffix(p, "…BBB2x").unwrap(),
            KeyRemoval::NotFound
        );
        assert!(
            remove_api_key_by_suffix(p, "…BB2").is_err(),
            "3 chars refused"
        );
        assert_eq!(
            remove_api_key_by_suffix(p, "…BBB2").unwrap(),
            KeyRemoval::Removed { remaining: 2 }
        );
        assert_eq!(
            crate::stored_api_key_fingerprints(p),
            vec!["…AAA1", "…CCC3"]
        );
        secret_store::delete(p).unwrap();
    }

    #[test]
    fn ambiguous_suffix_removes_nothing_and_last_key_deletes_the_slot() {
        let p = "together";
        secret_store::set(p, "one-xxxx-SAME\ntwo-yyyy-SAME").unwrap();
        assert_eq!(
            remove_api_key_by_suffix(p, "SAME").unwrap(),
            KeyRemoval::Ambiguous { matches: 2 }
        );
        assert_eq!(secret_store::get(p).unwrap().lines().count(), 2);
        assert_eq!(
            remove_api_key_by_suffix(p, "y-SAME").unwrap(),
            KeyRemoval::Removed { remaining: 1 }
        );
        assert_eq!(
            remove_api_key_by_suffix(p, "x-SAME").unwrap(),
            KeyRemoval::Removed { remaining: 0 }
        );
        assert!(secret_store::get(p).is_none());
    }
}
