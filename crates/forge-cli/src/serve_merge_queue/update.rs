//! The queue head's git work: merge `origin/<base>` into the PR branch in the session's own
//! worktree, resolve changelog-only conflicts, run the project's verification, push.
//!
//! The merge commit is made by the worktree's configured git identity. `gh pr update-branch`
//! is never used: its commits are authored by github-actions[bot], which parks CI at
//! `action_required` and deadlocks the PR.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::changelog::{is_changelog_path, resolve, Resolution};

const VERIFY_TIMEOUT: Duration = Duration::from_secs(900);
const TAIL_BYTES: usize = 3000;

/// One verification command, from the project's actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Verify {
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) cwd: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Contains the base and everything is pushed; PR Watch carries on.
    UpToDate,
    /// Not now (dirty tree, fetch failed); try again on a later tick.
    Wait(String),
    /// Out of the queue until the branch moves, no turn needed.
    Skip(String),
    /// Out of the queue until the branch moves, and the session is told what to do.
    Handoff {
        reason: String,
        paths: Vec<String>,
        prompt: String,
    },
    Pushed {
        head: String,
        merged: bool,
        resolved: Vec<String>,
        verified: Vec<String>,
    },
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

fn git(root: &Path, args: &[&str]) -> Out {
    let networked = matches!(args.first(), Some(&("fetch" | "push" | "pull")));
    let mut command = if networked {
        forge_core::git_guard::network_command()
    } else {
        forge_core::git_guard::command(true)
    };
    let result = command
        .arg("-C")
        .arg(root)
        .args(forge_core::git_guard::with_diff_flags(args))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .stdin(Stdio::null())
        .output();
    match result {
        Ok(o) => Out {
            ok: o.status.success(),
            stdout: String::from_utf8_lossy(&o.stdout).trim_end().to_string(),
            stderr: String::from_utf8_lossy(&o.stderr).trim().to_string(),
        },
        Err(e) => Out {
            ok: false,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

fn merge_in_progress(root: &Path) -> bool {
    git(root, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).ok
}

fn abort_merge(root: &Path) {
    if merge_in_progress(root) {
        git(root, &["merge", "--abort"]);
    }
}

/// The marker the update step keeps in the worktree's git dir while its own `git merge` runs.
/// A `MERGE_HEAD` with the marker beside it was left by a daemon that died mid-update; one
/// without it is somebody's own merge (the session resolving a hand-off) and is never touched.
fn update_marker(root: &Path) -> Option<PathBuf> {
    let path = git(root, &["rev-parse", "--git-path", "forge-update-merge"]);
    if !path.ok || path.stdout.is_empty() {
        return None;
    }
    let path = PathBuf::from(path.stdout);
    Some(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

/// Held while the update step's merge runs; every way out of the step drops it, a crash does not.
struct UpdateMarker(Option<PathBuf>);

impl UpdateMarker {
    fn set(root: &Path) -> Self {
        let path = update_marker(root);
        if let Some(path) = &path {
            let _ = std::fs::write(path, "");
        }
        Self(path)
    }
}

impl Drop for UpdateMarker {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Roll back a merge a crashed update left behind. `Some(note)` when it did, so the caller can
/// say so and try the step again on the next tick.
pub(crate) fn recover_interrupted_update(root: &Path) -> Option<String> {
    let marker = update_marker(root)?;
    if !marker.exists() {
        return None;
    }
    let had_merge = merge_in_progress(root);
    abort_merge(root);
    if merge_in_progress(root) {
        return Some("an interrupted update could not be rolled back".into());
    }
    let _ = std::fs::remove_file(&marker);
    had_merge.then(|| "rolled back an interrupted update; retrying".to_string())
}

fn tail(text: &str) -> String {
    if text.len() <= TAIL_BYTES {
        return text.to_string();
    }
    let mut start = text.len() - TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

/// The last lines of a failing command, on one line, for the queue row's reason.
fn reason_tail(output: &str) -> String {
    const LINES: usize = 3;
    const CHARS: usize = 240;
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let joined = lines[lines.len().saturating_sub(LINES)..].join(" | ");
    if joined.chars().count() <= CHARS {
        return joined;
    }
    let keep: String = joined
        .chars()
        .skip(joined.chars().count() - CHARS)
        .collect();
    format!("...{keep}")
}

fn conflict_prompt(base: &str, paths: &[String]) -> String {
    format!(
        "Merge queue: this pull request is next to land, but `origin/{base}` conflicts with the \
         branch in:\n{}\n\nRun `git fetch origin && git merge origin/{base}` in this worktree, \
         resolve those paths by hand (keep both sides' intent, leave no conflict markers), run \
         the relevant checks, commit, and push with a normal `git push`. Never force-push and \
         never use `gh pr update-branch`. The queue carries on with the other pull requests \
         meanwhile and takes this one back once you push.",
        paths
            .iter()
            .map(|p| format!("- {p}"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

fn verify_prompt(name: &str, output: &str) -> String {
    format!(
        "Merge queue: this branch now contains the latest base, but the verification `{name}` \
         fails on the merged result (the merge commit is local and not pushed):\n\n{}\n\nFix it \
         in this worktree, commit, and push with a normal `git push`. Never force-push. The \
         queue carries on with the other pull requests meanwhile and takes this one back once \
         you push.",
        tail(output)
    )
}

fn ci_prompt(failure: &str) -> String {
    format!(
        "Merge queue: this branch now contains the latest base, but the repository's own CI plan \
         fails locally on the merged result (the merge commit is local and not pushed):\n\n{failure}\n\n\
         Fix it in this worktree, commit, and push with a normal `git push`. Never force-push. The \
         queue carries on with the other pull requests meanwhile and takes this one back once you \
         push."
    )
}

/// Resolve the unmerged paths of an in-progress merge, or say which ones cannot be resolved.
fn resolve_changelogs(root: &Path, paths: &[String]) -> Result<(), Vec<String>> {
    let mut unresolved = Vec::new();
    for path in paths {
        let raw = |n: u8| -> Option<String> {
            let out = forge_core::git_guard::command(false)
                .arg("-C")
                .arg(root)
                .args(["show", &format!(":{n}:{path}")])
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let (Some(base), Some(ours), Some(theirs)) = (raw(1), raw(2), raw(3)) else {
            unresolved.push(path.clone());
            continue;
        };
        match resolve(&base, &ours, &theirs) {
            Resolution::Merged(text) => {
                let target: PathBuf = root.join(path);
                if std::fs::write(&target, text).is_err() || !git(root, &["add", "--", path]).ok {
                    unresolved.push(path.clone());
                }
            }
            Resolution::Refused(_) => unresolved.push(path.clone()),
        }
    }
    if unresolved.is_empty() {
        Ok(())
    } else {
        Err(unresolved)
    }
}

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    })
}

fn run_verify(root: &Path, v: &Verify) -> Result<(), String> {
    run_verify_within(root, v, VERIFY_TIMEOUT)
}

fn run_verify_within(root: &Path, v: &Verify, timeout: Duration) -> Result<(), String> {
    let dir = v
        .cwd
        .as_deref()
        .map_or_else(|| root.to_path_buf(), |c| root.join(c));
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&v.command)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start: {e}"))?;
    // Drained while the child runs: a full pipe buffer (~64 KiB) would block it forever.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&stderr));
    Err(text)
}

/// Bring the checked-out PR branch up to `origin/<base>` and push it. Blocking.
pub(crate) fn run_step(root: &Path, base: &str, verify: &[Verify]) -> Step {
    let branch = git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if !branch.ok || branch.stdout.is_empty() {
        return Step::Skip("the session is on a detached HEAD".into());
    }
    let branch = branch.stdout;
    if branch == base {
        return Step::Skip(format!("the session is on the base branch {base}"));
    }
    if let Some(note) = recover_interrupted_update(root) {
        return Step::Wait(note);
    }
    if merge_in_progress(root) {
        return Step::Wait("a merge is already in progress in the worktree".into());
    }
    if !git(root, &["status", "--porcelain", "--untracked-files=no"])
        .stdout
        .is_empty()
    {
        return Step::Wait("the worktree has uncommitted changes".into());
    }
    let fetch = git(root, &["fetch", "--quiet", "origin"]);
    if !fetch.ok {
        return Step::Wait(format!("git fetch failed: {}", fetch.stderr));
    }
    let origin_base = format!("origin/{base}");
    let needs_merge = !git(root, &["merge-base", "--is-ancestor", &origin_base, "HEAD"]).ok;
    let remote_branch = format!("origin/{branch}..HEAD");
    let unpushed = git(root, &["rev-list", "--count", &remote_branch])
        .stdout
        .parse::<u64>()
        .map_or(true, |n| n > 0);
    if !needs_merge && !unpushed {
        return Step::UpToDate;
    }

    let mut resolved = Vec::new();
    if needs_merge {
        let _marker = UpdateMarker::set(root);
        let merge = git(root, &["merge", "--no-edit", &origin_base]);
        if !merge.ok {
            let unmerged: Vec<String> = git(root, &["diff", "--name-only", "--diff-filter=U"])
                .stdout
                .lines()
                .map(str::to_string)
                .collect();
            if unmerged.is_empty() {
                abort_merge(root);
                let detail = if merge.stderr.is_empty() {
                    merge.stdout
                } else {
                    merge.stderr
                };
                if detail.contains("tell me who you are") || detail.contains("empty ident") {
                    return Step::Skip("git user.name/user.email are not configured".into());
                }
                return Step::Wait(format!("git merge failed: {detail}"));
            }
            let hard: Vec<String> = unmerged
                .iter()
                .filter(|p| !is_changelog_path(p))
                .cloned()
                .collect();
            let blocked = if hard.is_empty() {
                resolve_changelogs(root, &unmerged)
                    .err()
                    .unwrap_or_default()
            } else {
                hard
            };
            if !blocked.is_empty() {
                abort_merge(root);
                return Step::Handoff {
                    reason: format!("conflicts in {}", blocked.join(", ")),
                    prompt: conflict_prompt(base, &blocked),
                    paths: blocked,
                };
            }
            resolved = unmerged;
            let commit = git(root, &["commit", "--no-edit"]);
            if !commit.ok {
                abort_merge(root);
                return Step::Skip(format!("committing the merge failed: {}", commit.stderr));
            }
        }
    }

    let mut verified = Vec::new();
    for v in verify {
        if let Err(output) = run_verify(root, v) {
            let tail = reason_tail(&output);
            return Step::Handoff {
                reason: if tail.is_empty() {
                    format!("verification `{}` failed", v.name)
                } else {
                    format!("verification `{}` failed: {tail}", v.name)
                },
                paths: Vec::new(),
                prompt: verify_prompt(&v.name, &output),
            };
        }
        verified.push(v.name.clone());
    }

    if let Some(failure) = crate::ci_run::push_blocker(root) {
        return Step::Handoff {
            reason: "the repository's CI fails locally on the merged result".into(),
            paths: Vec::new(),
            prompt: ci_prompt(&failure),
        };
    }

    let refspec = format!("HEAD:refs/heads/{branch}");
    let push = git(root, &["push", "--quiet", "origin", &refspec]);
    if !push.ok {
        return Step::Skip(format!("push was refused: {}", push.stderr));
    }
    Step::Pushed {
        head: git(root, &["rev-parse", "HEAD"]).stdout,
        merged: needs_merge,
        resolved,
        verified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_output_larger_than_a_pipe_buffer_does_not_hang() {
        let dir = tempfile::tempdir().unwrap();
        let v = Verify {
            name: "Verify".into(),
            command: "yes line | head -n 20000; yes err | head -n 20000 >&2; exit 1".into(),
            cwd: None,
        };
        let started = Instant::now();
        let err = run_verify_within(dir.path(), &v, Duration::from_secs(20)).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(20), "{err}");
        assert!(!err.starts_with("timed out"), "{err}");
        assert!(err.trim_end().ends_with("err"), "{}", tail(&err));
        assert_eq!(err.matches("line\n").count(), 20000);
    }

    #[cfg(unix)]
    #[test]
    fn a_hostile_repository_config_runs_nothing_but_commit_hooks_still_run() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, marker) = crate::serve_git::test_support::hostile_repo();
        let root = dir.path();
        assert!(git(root, &["status", "--porcelain"]).ok);
        let diff = git(root, &["diff", "--name-only", "--diff-filter=U"]);
        assert!(diff.ok, "{}", diff.stderr);
        assert!(
            !marker.exists(),
            "git ran a program from the repository config"
        );

        let hook = root.join(".git/hooks/pre-commit");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\ntouch {}\n", root.join("HOOK").display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(git(root, &["add", "a.txt"]).ok);
        let commit = git(root, &["commit", "-qm", "two"]);
        assert!(commit.ok, "{}", commit.stderr);
        assert!(root.join("HOOK").exists(), "commit must still run its hook");
    }
}
