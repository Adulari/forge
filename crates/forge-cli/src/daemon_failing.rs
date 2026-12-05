//! A deadman marker for a daemon that keeps failing to start, kept as a plain file beside the store.
//!
//! The unit deliberately retries forever (`StartLimitIntervalSec=0`, so a boot-time network outage
//! cannot park Anywhere in `failed`), which means `OnFailure=` never fires for a transient-looking
//! loop, and the crate that would send a push reads its subscribers from the store, so it is silent
//! exactly when the store is the problem. This marker depends on neither: `forge serve` writes it
//! from its own failure path, `forge service alert` writes it when systemd gives up, and a
//! successful bind clears it. `forge doctor`, the TUI, `forge attach` and the desktop read it.
//!
//! Linux/systemd, launchd and a hand-run `forge serve` all go through the same file, so the signal
//! does not depend on the service manager. Desktop notifications are best effort and fire once per
//! failure episode, after [`NOTIFY_AFTER`] consecutive failed starts.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "daemon-failing.json";
/// Consecutive failed starts before a desktop notification: one failure is a restart in progress,
/// three in a row (about thirty seconds under the unit's `RestartSec=10`) is a loop.
pub(crate) const NOTIFY_AFTER: u32 = 3;
/// A failure this long after the previous one starts a new episode rather than extending it.
const EPISODE_GAP_SECS: u64 = 3600;
const MAX_ERROR_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Marker {
    pub since: u64,
    pub last: u64,
    pub failures: u32,
    pub exit_code: Option<i32>,
    pub error: String,
    #[serde(default)]
    pub notified: bool,
}

pub(crate) fn marker_path() -> Option<PathBuf> {
    forge_config::daemon_state_file(FILE)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn read() -> Option<Marker> {
    read_at(&marker_path()?)
}

fn read_at(path: &Path) -> Option<Marker> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Fold one more failed start into `previous`. Pure so the episode rules are testable.
fn next_marker(previous: Option<Marker>, error: &str, exit_code: Option<i32>, at: u64) -> Marker {
    let error: String = error
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(MAX_ERROR_CHARS)
        .collect();
    match previous.filter(|p| at.saturating_sub(p.last) < EPISODE_GAP_SECS) {
        Some(p) => Marker {
            last: at,
            failures: p.failures.saturating_add(1),
            exit_code,
            error,
            ..p
        },
        None => Marker {
            since: at,
            last: at,
            failures: 1,
            exit_code,
            error,
            notified: false,
        },
    }
}

/// Record a failed start; notifies once when the episode crosses [`NOTIFY_AFTER`]. Best effort:
/// the failure being reported must not be replaced by a failure to report it.
pub(crate) fn record_failure(error: &str, exit_code: Option<i32>) {
    let Some(path) = marker_path() else { return };
    let mut marker = next_marker(read_at(&path), error, exit_code, now());
    let notify = marker.failures >= NOTIFY_AFTER && !marker.notified;
    if notify {
        marker.notified = true;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string(&marker) {
        let _ = std::fs::write(&path, json);
    }
    if notify {
        crate::cli::commands::service_alert::notify_desktop(
            "Forge daemon is failing",
            &describe(&marker),
        );
    }
}

/// The daemon bound its port, so whatever was failing is not failing now.
pub(crate) fn clear() {
    if let Some(path) = marker_path() {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn describe(marker: &Marker) -> String {
    let times = if marker.failures == 1 {
        "1 failed start".to_string()
    } else {
        format!("{} failed starts", marker.failures)
    };
    let code = marker
        .exit_code
        .map(|c| format!(", exit {c}"))
        .unwrap_or_default();
    format!(
        "daemon is failing: {times}{code}, last error: {}. Run `forge doctor`.",
        if marker.error.is_empty() {
            "unknown"
        } else {
            &marker.error
        }
    )
}

/// One line for surfaces that print their own prefix (TUI note, attach error). Only a marker that
/// is still current counts: a failure older than a day with no later start is history.
pub(crate) fn current_line() -> Option<String> {
    let marker = read()?;
    (now().saturating_sub(marker.last) < 24 * 3600).then(|| describe(&marker))
}

/// Failed starts on a marker that is still current, for the TUI statusline chip.
pub(crate) fn current_failures() -> Option<u32> {
    let marker = read()?;
    (now().saturating_sub(marker.last) < 24 * 3600).then_some(marker.failures)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_failures_extend_one_episode() {
        let first = next_marker(None, "store too new\nsecond line", Some(78), 1000);
        assert_eq!((first.failures, first.since), (1, 1000));
        assert_eq!(first.error, "store too new");
        let third = next_marker(
            Some(next_marker(Some(first), "x", Some(1), 1010)),
            "y",
            Some(1),
            1020,
        );
        assert_eq!((third.failures, third.since, third.last), (3, 1000, 1020));
        assert_eq!(third.error, "y");
    }

    #[test]
    fn a_long_gap_starts_a_new_episode_and_rearms_the_notification() {
        let mut old = next_marker(None, "a", None, 1000);
        old.notified = true;
        let fresh = next_marker(Some(old), "b", None, 1000 + EPISODE_GAP_SECS + 1);
        assert_eq!(fresh.failures, 1);
        assert!(!fresh.notified);
    }

    #[test]
    fn the_description_points_at_doctor_and_survives_an_empty_error() {
        let m = next_marker(None, "", Some(78), 5);
        let text = describe(&m);
        assert!(
            text.contains("forge doctor") && text.contains("exit 78"),
            "{text}"
        );
        assert!(text.contains("last error: unknown"), "{text}");
    }

    #[test]
    fn the_marker_round_trips_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let m = next_marker(None, "boom", Some(1), 7);
        std::fs::write(&path, serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(read_at(&path), Some(m));
        assert_eq!(read_at(&dir.path().join("missing.json")), None);
    }
}
