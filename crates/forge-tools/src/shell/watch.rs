//! `shell{background:true, watch:"<pattern>"}`: wake the session the first time a new line of the
//! job's log matches, instead of only when the job exits (Claude Code's Monitor).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use regex::Regex;

use super::background::{self, JobExit, JobExitSink, JobMatch};

const POLL: Duration = Duration::from_millis(500);
const LINE_CHARS: usize = 300;
/// An unterminated line longer than this is matched as it stands rather than buffered further.
const MAX_CARRY: usize = 64 * 1024;

/// A pattern armed against a stream of log bytes. Fires at most once.
pub(super) struct LineWatch {
    re: Regex,
    carry: Vec<u8>,
    armed: bool,
}

impl LineWatch {
    /// `pattern` is a regex; one that does not compile is matched as plain text.
    pub(super) fn new(pattern: &str) -> Self {
        let re = Regex::new(pattern)
            .or_else(|_| Regex::new(&regex::escape(pattern)))
            .expect("an escaped literal is a valid regex");
        Self {
            re,
            carry: Vec::new(),
            armed: true,
        }
    }

    /// Feed newly appended log bytes; the first complete line that matches comes back (bounded to
    /// [`LINE_CHARS`]). Later matches are swallowed, so one registration is one wake.
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Option<String> {
        if !self.armed {
            return None;
        }
        self.carry.extend_from_slice(bytes);
        while let Some(end) = self.carry.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.carry.drain(..=end).collect();
            if let Some(hit) = self.check(&line) {
                return Some(hit);
            }
        }
        if self.carry.len() > MAX_CARRY {
            let line = std::mem::take(&mut self.carry);
            return self.check(&line);
        }
        None
    }

    fn check(&mut self, line: &[u8]) -> Option<String> {
        let text = String::from_utf8_lossy(line);
        let text = text.trim_end_matches(['\n', '\r']);
        if !self.re.is_match(text) {
            return None;
        }
        self.armed = false;
        self.carry.clear();
        Some(forge_types::truncate_ellipsis(text, LINE_CHARS))
    }
}

fn read_from(log: &Path, offset: u64) -> (Vec<u8>, u64) {
    let Ok(mut file) = std::fs::File::open(log) else {
        return (Vec::new(), offset);
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return (Vec::new(), offset);
    }
    let mut buf = Vec::new();
    let _ = file.by_ref().take(256 * 1024).read_to_end(&mut buf);
    let next = offset + buf.len() as u64;
    (buf, next)
}

/// Watch job `pid`'s log until it matches `pattern` or the job ends.
pub(super) fn spawn(
    pid: u32,
    command: String,
    log: PathBuf,
    pattern: String,
    sink: JobExitSink,
    still_running: impl Fn() -> bool + Send + 'static,
) {
    tokio::spawn(async move {
        let mut watch = LineWatch::new(&pattern);
        let mut offset = 0u64;
        loop {
            let running = still_running();
            let path = log.clone();
            let Ok((bytes, next)) =
                tokio::task::spawn_blocking(move || read_from(&path, offset)).await
            else {
                return;
            };
            offset = next;
            if let Some(line) = watch.feed(&bytes) {
                let tail = background::tail(&log, 8).unwrap_or_default();
                sink(JobExit {
                    pid,
                    command,
                    code: 0,
                    tail,
                    matched: Some(JobMatch { pattern, line }),
                });
                return;
            }
            if !running && bytes.is_empty() {
                return;
            }
            tokio::time::sleep(POLL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_once_on_the_first_matching_complete_line() {
        let mut w = LineWatch::new("ready|listening");
        assert_eq!(w.feed(b"compiling\nstill going\n"), None);
        assert_eq!(
            w.feed(b"server listening on 8080\nready again\n")
                .as_deref(),
            Some("server listening on 8080")
        );
        assert_eq!(w.feed(b"ready\n"), None, "one wake per registration");
    }

    #[test]
    fn a_line_split_across_reads_is_joined_and_a_partial_line_waits() {
        let mut w = LineWatch::new("ERROR");
        assert_eq!(w.feed(b"all fi"), None);
        assert_eq!(w.feed(b"ne\nERR"), None, "partial line is not matched yet");
        assert_eq!(w.feed(b"OR: boom\n").as_deref(), Some("ERROR: boom"));
    }

    #[test]
    fn an_invalid_regex_matches_as_plain_text_and_long_lines_are_bounded() {
        let mut w = LineWatch::new("[oops");
        let long = format!("x [oops {}\n", "y".repeat(1000));
        let hit = w.feed(long.as_bytes()).unwrap();
        assert!(hit.chars().count() <= LINE_CHARS + 1, "{}", hit.len());
        assert!(hit.starts_with("x [oops"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_real_job_wakes_on_its_matching_line_before_it_exits() {
        use std::sync::{Arc, Mutex};
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap().to_string();
        let got: Arc<Mutex<Vec<JobExit>>> = Arc::default();
        let sink_got = got.clone();
        let sink: JobExitSink = Arc::new(move |e| sink_got.lock().unwrap().push(e));
        let out = background::scope_job_exit_sink(sink, async {
            background::start_background(
                "echo warming; sleep 1; echo server READY now; sleep 1; echo READY again",
                &cwd,
                Some(dir.path()),
                &crate::sandbox::SandboxPolicy::default(),
                Some("READY"),
            )
            .await
        })
        .await;
        assert!(out.contains("started background job"), "{out}");
        for _ in 0..40 {
            if got.lock().unwrap().iter().any(|e| e.matched.is_some()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let events = got.lock().unwrap();
        let hit = events
            .iter()
            .find_map(|e| e.matched.as_ref())
            .expect("a match wake");
        assert_eq!(hit.line, "server READY now");
        assert_eq!(hit.pattern, "READY");
    }
}
