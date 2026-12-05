//! CPU time of the calling thread, for the tests that budget a hot loop. Wall time on a shared
//! runner measures how long the scheduler kept the thread off a core, not what the code costs.

use std::time::Duration;

#[derive(Clone, Copy)]
pub struct ThreadCpu(Duration);

impl ThreadCpu {
    #[cfg(unix)]
    pub fn now() -> Self {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid out-pointer for the duration of the call.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        assert_eq!(rc, 0, "thread CPU clock unavailable");
        Self(Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    }

    #[cfg(not(unix))]
    pub fn now() -> Self {
        static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        Self(BASE.get_or_init(std::time::Instant::now).elapsed())
    }

    pub fn elapsed(self) -> Duration {
        Self::now().0.saturating_sub(self.0)
    }
}
