//! Shutdown ordering. Once the event loop is going down (`app.exit`), tao's Windows runner is in
//! its terminal `Destroyed` state and any window message it still has to dispatch panics with
//! "cannot move state from Destroyed" (#1856). Native objects that own a window on the loop thread
//! (tray icon, global-shortcut hook) are therefore removed while the loop can still run, and
//! background tasks stop touching the app handle once `begin_exit` has been called.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Runtime};
use tauri_plugin_global_shortcut::GlobalShortcutExt;

static EXITING: AtomicBool = AtomicBool::new(false);

pub fn is_exiting() -> bool {
    EXITING.load(Ordering::Acquire)
}

/// Marks the process as shutting down and tears down the native windows Forge created itself.
/// Idempotent: `ExitRequested` and `Exit` both call it.
pub fn begin_exit<R: Runtime>(app: &AppHandle<R>) {
    if EXITING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = app.global_shortcut().unregister_all();
    crate::tray::remove(app);
}

/// A close that is not an explicit quit parks Forge in the tray instead of exiting. `code` is
/// `Some` only for `AppHandle::exit`, which is every real quit path.
pub fn should_park_in_tray(code: Option<i32>, tray_installed: bool, exiting: bool) -> bool {
    code.is_none() && tray_installed && !exiting
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_codeless_exit_with_a_tray_parks() {
        assert!(should_park_in_tray(None, true, false));
        assert!(!should_park_in_tray(Some(0), true, false));
        assert!(!should_park_in_tray(None, false, false));
    }

    #[test]
    fn nothing_parks_once_shutdown_has_begun() {
        assert!(!should_park_in_tray(None, true, true));
    }
}
