//! Keeps a whole-file scan of the store from filling the page cache.
//!
//! `PRAGMA quick_check` at daemon start reads every page of a multi-gigabyte store. The kernel
//! keeps those pages as clean file cache, and a service's cgroup is charged for them, so a daemon
//! holding 100 MB of heap showed a 2.2-2.9 GB "memory peak" on every start. The cache is
//! reclaimable but it evicts other programs' pages first, so a scan that is read once should not
//! leave it behind. [`ScanGuard`] drops the scanned files' clean pages while the scan runs.

use std::path::{Path, PathBuf};

#[cfg(unix)]
mod imp {
    use super::*;
    use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
    use std::time::Duration;

    const TRIM_EVERY: Duration = Duration::from_millis(100);

    pub struct ScanGuard {
        stop: Option<Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
        paths: Vec<PathBuf>,
    }

    pub fn drop_cached(path: &Path) {
        use std::os::fd::AsRawFd;
        if let Ok(file) = std::fs::File::open(path) {
            // SAFETY: advisory call on a descriptor this function owns; it never changes content.
            unsafe {
                libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
            }
        }
    }

    pub fn start(paths: Vec<PathBuf>) -> ScanGuard {
        let (stop, stopped) = channel::<()>();
        let watched = paths.clone();
        let thread = std::thread::Builder::new()
            .name("store-scan-trim".into())
            .spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(TRIM_EVERY) {
                    watched.iter().for_each(|p| drop_cached(p));
                }
            })
            .ok();
        ScanGuard {
            stop: Some(stop),
            thread,
            paths,
        }
    }

    impl Drop for ScanGuard {
        fn drop(&mut self) {
            drop(self.stop.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            self.paths.iter().for_each(|p| drop_cached(p));
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use super::*;

    pub struct ScanGuard;

    pub fn drop_cached(_path: &Path) {}

    pub fn start(_paths: Vec<PathBuf>) -> ScanGuard {
        ScanGuard
    }
}

pub use imp::ScanGuard;

/// Drop the clean cached pages of `db` and its `-wal` while the returned guard lives, and once more
/// when it is dropped.
pub fn trim_while_scanning(db: &Path) -> ScanGuard {
    let mut wal = db.as_os_str().to_os_string();
    wal.push("-wal");
    imp::start(vec![db.to_path_buf(), PathBuf::from(wal)])
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;

    fn resident_pages(path: &Path) -> usize {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open(path).unwrap();
        let len = file.metadata().unwrap().len() as usize;
        // SAFETY: a private read-only mapping, unmapped before returning; mincore only reads state.
        unsafe {
            let map = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            );
            assert_ne!(map, libc::MAP_FAILED);
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let mut vec = vec![0u8; len.div_ceil(page)];
            assert_eq!(libc::mincore(map, len, vec.as_mut_ptr().cast()), 0);
            libc::munmap(map, len);
            vec.iter().filter(|b| **b & 1 == 1).count()
        }
    }

    fn on_tmpfs(path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: statfs fills the zeroed struct for a valid NUL-terminated path.
        unsafe {
            let mut st: libc::statfs = std::mem::zeroed();
            libc::statfs(c.as_ptr(), &mut st) == 0 && st.f_type as i64 == 0x0102_1994
        }
    }

    #[test]
    fn scanned_file_does_not_stay_in_the_page_cache() {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let db = dir.path().join("scan.db");
        let mut file = std::fs::File::create(&db).unwrap();
        file.write_all(&vec![7u8; 16 << 20]).unwrap();
        file.sync_all().unwrap();
        drop(file);
        if on_tmpfs(&db) {
            return;
        }
        let _ = std::fs::read(&db).unwrap();
        let before = resident_pages(&db);
        assert!(before > 1000, "the read should have cached the file");
        {
            let _guard = trim_while_scanning(&db);
            let _ = std::fs::read(&db).unwrap();
        }
        let after = resident_pages(&db);
        assert!(
            after < before / 10,
            "{after} of {before} pages still cached"
        );
    }

    #[test]
    fn guard_stops_promptly_and_tolerates_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        drop(trim_while_scanning(&dir.path().join("absent.db")));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}
