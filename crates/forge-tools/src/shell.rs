//! The `shell` tool: run a non-interactive command via the OS shell (`sh -c` on Unix, `cmd /C`
//! on Windows), capture stdout/stderr and the exit code, with a timeout that kills the whole
//! process group. Safety (allow/ask/deny, the catastrophic denylist, secret reads) is enforced
//! upstream by the permission broker (`forge-core::permission`) against the rule engine — this
//! tool only executes.
//!
//! Non-interactive only: stdin is null, no TTY. Model-facing output is ANSI-stripped and
//! truncated to a token budget; the true byte size is reported.
//!
//! PTY mode (opt-in via `"pty": true`): the command runs under a pseudo-terminal so
//! `isatty(1)` returns true. Useful for programs that detect a TTY and change their output
//! format (e.g. colour output, progress bars). Stdin is still closed (EOF) so interactive
//! prompts reading stdin exit rather than hanging. Combined stdout+stderr is captured from
//! the PTY master (the OS merges them). The Landlock sandbox does NOT apply to PTY-spawned
//! commands (portable-pty owns the spawn and does not expose a `pre_exec` hook); this is a
//! known V1 limitation documented in the shell-sandbox doc.
//!
//! Note: the catastrophic denylist patterns are still POSIX-oriented (`rm -rf`, secret-file
//! reads); Windows-specific dangerous-command patterns are a follow-up (known-issues.md).
//!
//! Long-lived processes (`"background": true`) are the exception to the group kill: they are
//! spawned into their own session and logged to a file, so they outlive the call — and the
//! `shell_job` tool lists, tails, and stops them. See [`background`].
//!
//! Deferred to follow-ups (see docs/features/shell-tool.md): live output streaming to the
//! TUI (`ToolOutputDelta`/`ToolEnd`), session-remembered allows, and the rich command-context
//! permission prompt.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use forge_types::SideEffect;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::sandbox::{self, SandboxPolicy};
use crate::{Tool, ToolError};
mod autobackground;
mod background;
mod group;
mod inline;
mod job_view;
mod job_wait;
mod live;
pub use job_view::{job_tail, job_views, stop_job, JobView};
pub use live::{scope_live_tail, LiveTail, LIVE_TAIL_LINES};
mod poll;
mod proc_util;
mod survivors;
mod wait;
mod watch;
pub use background::{scope_job_exit_sink, JobExit, JobExitSink, JobMatch};
use poll::{run_poll, watched_jobs, PollJobs};
use wait::refuse_fixed_wait;
mod preview;
pub use preview::{
    reap_orphan_tunnels, set_preview_settings, PreviewSettings, ReapReason, ReapReport,
    ReapedTunnel, TunnelRecord,
};
mod preview_links;
pub use preview_links::live_preview_urls;
mod pty;
mod rtk;
pub use background::{ShellJobTool, JOB_HINT};
pub use rtk::RtkRewriter;
mod batch;
mod capture;
pub(crate) mod output;
use capture::{read_capped, SharedCapture};
pub(crate) use group::{kill_process_group, put_in_own_process_group};
use group::{terminate, GroupKillOnDrop};
use output::{render_streams, stream_text, truncate_for_model};

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
/// Max wall-clock a single `poll_until_exit_zero` call may run before yielding a resumable
/// "call again" result. Kept well under the ~120s MCP/bridge request cap so one poll call is
/// never killed mid-flight — the model just resumes waiting by calling again. This is what lets
/// Forge wait out a multi-minute external job (CI run, release build) that no single blocking
/// command could outlast.
const POLL_MAX_BUDGET_SECS: u64 = 100;
/// Default gap between poll attempts when `poll_interval_secs` is not given.
const DEFAULT_POLL_INTERVAL_SECS: u64 = 5;
/// Bytes captured per stream before we stop reading (memory bound).
const CAPTURE_CAP: usize = 1 << 20; // 1 MiB
/// Bytes of combined output handed back to the model (token budget).
const MODEL_BUDGET: usize = 64 * 1024;
/// Grace period between SIGTERM and SIGKILL on timeout (Unix process-group kill).
#[cfg(unix)]
const KILL_GRACE: Duration = Duration::from_secs(2);
/// Max wall-clock to wait for the stdout/stderr reader tasks to drain after the process exits.
/// A backgrounded grandchild can inherit the pipe and keep it open after `sh` exits (e.g.
/// `(sleep 30 &) ; echo done`), so the readers never hit EOF — this bounds that wait so a leaked
/// pipe can't stall the agent turn forever. Mirrors the PTY path's reader-drain guard.
const READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct ShellTool {
    pub policy: SandboxPolicy,
    workspace: Option<std::path::PathBuf>,
    /// RTK output compaction (`shell/rtk.rs`); `None` = run every command as written.
    rtk: Option<RtkRewriter>,
}

impl ShellTool {
    pub fn with_policy(policy: SandboxPolicy) -> Self {
        Self {
            policy,
            workspace: None,
            rtk: None,
        }
    }

    pub fn with_policy_in_workspace(policy: SandboxPolicy, workspace: &std::path::Path) -> Self {
        Self {
            policy,
            workspace: Some(workspace.to_path_buf()),
            rtk: None,
        }
    }

    pub fn in_workspace(workspace: &std::path::Path) -> Self {
        Self {
            policy: SandboxPolicy::default(),
            workspace: Some(workspace.to_path_buf()),
            rtk: None,
        }
    }

    /// Route eligible commands through RTK (see [`RtkRewriter`]).
    pub fn with_rtk(mut self, rtk: Option<RtkRewriter>) -> Self {
        self.rtk = rtk;
        self
    }

    pub fn rtk_enabled(&self) -> bool {
        self.rtk.is_some()
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }
    fn description(&self) -> &str {
        "Run a non-interactive shell command in the project (`sh -c` on Unix, `cmd /C` on \
         Windows) and return its exit code and combined output. No TTY by default (commands \
         that block on input fail fast); set `pty: true` to run under a pseudo-terminal so \
         tty-detecting programs see isatty=true — stdin is still closed so prompts get EOF. \
         Prefer read_file/search/glob/list_dir over cat/grep/find/ls, and edit_file/multi_edit/ \
         write_file over sed/awk/perl -i/heredoc redirects: they are cheaper, exact, and keep the \
         change reviewable. Args: command (or commands), cwd \
         (default \".\"), timeout_secs (default 120, max 600), pty (default false). To WAIT for a \
         long external job (CI run / release build / remote job that takes minutes), set \
         poll_until_exit_zero:true — the call re-runs `command` every poll_interval_secs until it \
         exits 0, yielding a resumable 'call again' result if still not ready; call it repeatedly \
         until ready instead of one long blocking watch (which gets killed at the timeout). NEVER \
         wait with a fixed `sleep N` (30s or more is refused): poll for the condition so you \
         return the moment it holds. \
         To start something that must KEEP RUNNING after the call returns (emulator, dev server, \
         tunnel, daemon), set background:true — a normal call SIGKILLs everything it started when \
         it returns, and `nohup`/`&` do NOT survive that. A background job returns a job id \
         immediately and is then managed with the `shell_job` tool. \
         Keep verification status trustworthy: run checks separately or join them with `&&`; avoid \
         masking failures behind `;`, `||`, or a pipeline into head/tail/tee without explicit \
         pipe-failure handling. Batch work to save round trips: several related commands that \
         should run in order go in ONE call as `commands: [...]` (each keeps its own exit code); \
         independent read-only probes go as parallel shell calls in one response; a long or \
         repeated multi-step procedure goes in a script file you write once and then run."
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Shell
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "POSIX sh -c command line. Required unless `commands` is given." },
                "commands": { "type": "array", "items": { "type": "string" }, "maxItems": 20, "description": "Command lines to run IN ORDER (instead of `command`); write newlines and tabs inside them as \\n and \\t. E.g. [\"cargo build\", \"cargo test -p x\", \"git status --short\"]. Each runs like a separate call (own exit code, own timeout) and the result has one section per command. Stops at the first failure unless stop_on_error is false. Not combinable with background, pty or poll mode." },
                "stop_on_error": { "type": "boolean", "description": "With `commands`: stop at the first command that fails (default true)." },
                "cwd": { "type": "string", "description": "Working directory; defaults to the project root." },
                "timeout_secs": { "type": "integer", "minimum": 1, "description": "Default 120; clamped to 600. In poll mode this is the per-call budget, clamped to 100s." },
                "pty": { "type": "boolean", "description": "Run under a pseudo-terminal so interactive/tty-detecting programs work (default false). Stdin is still closed (EOF) so prompts won't hang forever. Refused when the shell sandbox is enabled (the PTY path can't be confined by Landlock)." },
                "poll_until_exit_zero": { "type": "boolean", "description": "Poll mode (default false): re-run command every poll_interval_secs until it exits 0 or the per-call budget elapses. On budget exhaustion returns a resumable 'call again to keep waiting' result (NOT a killed timeout). Use to wait for a long external job (CI/release build); call repeatedly until ready. Not supported with pty:true." },
                "poll_interval_secs": { "type": "integer", "minimum": 1, "description": "Gap between poll attempts in poll mode (default 5, max 60)." },
                "background": { "type": "boolean", "description": "Start the command as a long-lived background job (default false) and return immediately with its job id. The job runs in its own session with output on a log file, so it survives this call, later calls, and Forge itself — use it for anything that must keep running (emulator, dev server, tunnel, daemon). Manage it with the `shell_job` tool. Not supported with pty or poll mode." },
                "watch": { "type": "string", "description": "With background:true only: a regex (or plain text) that wakes you with the matching line the first time a new line of the job's output matches it, in addition to the wake on exit (once per call, e.g. \"listening on|ERROR\")." }
            }
        })
    }
    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        self.run_full(args).await.map(|run| run.model)
    }

    async fn run_full(&self, args: &Value) -> Result<crate::ToolRun, ToolError> {
        // The session's live binding wins over the root captured at construction: a session that
        // moved into a worktree must run there, not be refused for leaving its starting root.
        let workspace = background::bound_workspace().or_else(|| self.workspace.clone());
        let cwd = args
            .get("cwd")
            .and_then(Value::as_str)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                workspace
                    .clone()
                    .unwrap_or_else(|| std::path::PathBuf::from("."))
            });
        let cwd = if cwd.is_absolute() {
            cwd
        } else if let Some(workspace) = &workspace {
            workspace.join(cwd)
        } else {
            cwd
        };
        if let Some(workspace) = &workspace {
            let canonical = cwd.canonicalize().unwrap_or_else(|_| cwd.clone());
            if !canonical.starts_with(workspace) {
                return Err(ToolError::Failed(format!(
                    "cwd '{}' resolves outside the session workspace",
                    cwd.display()
                )));
            }
        }
        let cwd = cwd.display().to_string();
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS);
        let use_pty = args.get("pty").and_then(Value::as_bool).unwrap_or(false);
        if let Some(message) = batch::conflicting_args(args, use_pty) {
            return Err(ToolError::BadArgs(message.to_string()));
        }
        if let Some(list) = batch::batch_arg(args) {
            if let Some(refusal) = list
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find_map(refuse_fixed_wait)
            {
                return Err(ToolError::Failed(refusal));
            }
            let single_only = ["background", "pty", "poll_until_exit_zero"]
                .into_iter()
                .find(|key| args.get(*key).and_then(Value::as_bool).unwrap_or(false));
            if let Some(key) = single_only {
                return Ok(crate::ToolRun::from(format!(
                    "shell: {key}:true is not supported with `commands` — run that command on its \
                     own call."
                )));
            }
            let commands = match batch::batch_commands(list) {
                Ok(commands) => commands,
                Err(message) => return Ok(crate::ToolRun::from(message)),
            };
            let stop_on_error = args
                .get("stop_on_error")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            return Ok(self
                .run_batch(commands, &cwd, timeout_secs, stop_on_error)
                .await);
        }
        let Some(command) = batch::command_arg(args) else {
            return Err(ToolError::BadArgs(
                "shell: pass `command`, or a non-empty `commands` list".to_string(),
            ));
        };
        // The PTY path can't carry the Landlock sandbox (portable-pty owns the spawn). Refuse pty
        // when the sandbox is on, otherwise it's a trivial escape hatch (always pass pty:true).
        if use_pty && self.policy.enabled {
            return Ok(crate::ToolRun::from(
                "shell: pty:true is disabled while the shell sandbox is enabled (the PTY path \
                 cannot be confined by Landlock). Re-run without pty."
                    .to_string(),
            ));
        }
        if args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            if use_pty {
                return Ok(crate::ToolRun::from(
                    "shell: background:true is not supported with pty:true — a job that \
                           outlives the call has no terminal to attach to."
                        .to_string(),
                ));
            }
            return Ok(crate::ToolRun::from(
                background::start_background(
                    command,
                    &cwd,
                    workspace.as_deref(),
                    &self.policy,
                    args.get("watch")
                        .and_then(Value::as_str)
                        .filter(|w| !w.is_empty()),
                )
                .await,
            ));
        }
        let poll = args
            .get("poll_until_exit_zero")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !poll {
            if let Some(refusal) = refuse_fixed_wait(command) {
                return Err(ToolError::Failed(refusal));
            }
        }
        if poll {
            if use_pty {
                return Ok(crate::ToolRun::from(
                    "shell: poll_until_exit_zero is not supported with pty:true — \
                           re-run without pty."
                        .to_string(),
                ));
            }
            let interval = args
                .get("poll_interval_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
                .clamp(1, 60);
            let budget = timeout_secs.min(POLL_MAX_BUDGET_SECS);
            let watched = watched_jobs(command, workspace.as_deref(), &cwd);
            return Ok(crate::ToolRun::from(
                run_poll(
                    command,
                    &cwd,
                    budget,
                    interval,
                    &self.policy,
                    PollJobs {
                        workspace: workspace.as_deref(),
                        pids: &watched,
                    },
                )
                .await,
            ));
        }
        if use_pty {
            let (model, full) = pty::run_command_pty(command, &cwd, timeout_secs).await;
            return Ok(crate::ToolRun { model, full });
        }
        if let Some(out) = self
            .autobackground(command, &cwd, workspace.as_deref(), timeout_secs)
            .await
        {
            return Ok(out);
        }
        // RTK only on the plain path: a PTY run wants the real program's terminal behaviour, and
        // background/poll runs report through their own channels.
        if let Some(rewritten) = self.rtk.as_ref().and_then(|r| r.rewrite(command)) {
            let (result, full) =
                run_command_full(&rewritten, &cwd, timeout_secs, &self.policy).await;
            return Ok(crate::ToolRun {
                model: rtk::tag_result(result),
                full,
            });
        }
        let (model, full) = run_command_full(command, &cwd, timeout_secs, &self.policy).await;
        Ok(crate::ToolRun { model, full })
    }
}

/// Bounded poll loop: re-run `command` every `interval_secs` until it exits 0 or `budget_secs`
/// of wall-clock elapses. On success returns "ready after Ns". On budget exhaustion returns a
/// NON-error, resumable result telling the model to call again with the same args — never the
/// hard "timed out … killed" path. Each call stays under the request cap, so the model can wait
/// out a job far longer than any single command by calling repeatedly.
/// Execute `command` and format a model-facing result. Never returns `Err`: a failed spawn,
/// a non-zero exit, and a timeout are all normal results the model can react to.
///
/// When `policy.enabled` is true and the platform supports Landlock, the child process runs
/// under a kernel-enforced sandbox that confines filesystem writes to the workspace + temp dir.
/// If Landlock is unavailable a one-time `tracing::warn!` is emitted (in the parent, once per
/// process) and the command runs unconfined.
pub async fn run_command(
    command: &str,
    cwd: &str,
    timeout_secs: u64,
    policy: &SandboxPolicy,
) -> String {
    run_command_inner(command, cwd, timeout_secs, policy)
        .await
        .0
}

/// [`run_command`], plus the complete captured output when the model's copy had to be cut.
pub(crate) async fn run_command_full(
    command: &str,
    cwd: &str,
    timeout_secs: u64,
    policy: &SandboxPolicy,
) -> (String, Option<String>) {
    let (result, _, full) = run_command_inner(command, cwd, timeout_secs, policy).await;
    (result, full)
}

/// Like [`run_command`] but also returns the child's exit code (`None` on timeout, spawn failure,
/// or signal death) and the uncut output when the model's copy was truncated. The poll loop uses
/// the code to detect success without parsing the header.
async fn run_command_inner(
    command: &str,
    cwd: &str,
    timeout_secs: u64,
    policy: &SandboxPolicy,
) -> (String, Option<i32>, Option<String>) {
    let (shell, leading_args) = shell_invocation();
    let mut cmd = Command::new(shell);
    cmd.args(leading_args)
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    put_in_own_process_group(&mut cmd);
    for var in forge_types::child_env::scrubbed_vars() {
        cmd.env_remove(var);
    }

    // Scoped build-target carve-out: for cargo/rust build commands, relocate CARGO_TARGET_DIR to a
    // per-project dir outside the (possibly read-only) workspace so the build can write its target
    // tree even under confinement. `None` when disabled, not a build command, or the caller already
    // set CARGO_TARGET_DIR (their explicit choice wins).
    let scoped_target = scoped_cargo_target(
        command,
        cwd,
        policy.cargo_target_base.as_deref(),
        std::env::var_os("CARGO_TARGET_DIR").is_some(),
    );
    if let Some(dir) = scoped_target.as_deref() {
        let _ = std::fs::create_dir_all(dir);
        cmd.env("CARGO_TARGET_DIR", dir);
    }

    // Sandbox wiring: probe in the parent, install pre_exec only when supported. The scoped target
    // dir is passed as an extra writable path so the confined build can write there.
    //
    // FAIL CLOSED. Previously, an enabled sandbox on a host without Landlock (kernel < 5.13,
    // Landlock off in the LSM list, many container runtimes, and every non-Linux platform) simply
    // ran the command UNCONFINED behind a one-time `warn!`. The user had asked for confinement,
    // believed writes were contained, and nothing enforced it — the worst shape a security control
    // can take. `sandbox` is opt-in (default false), so refusing here only affects someone who
    // explicitly requested confinement, which is exactly who must not silently go without it.
    // Accepting no confinement stays available and explicit: set `shell.sandbox = false`.
    if policy.enabled && !sandbox::is_supported() {
        return (
            format!(
                "shell: refusing to run unconfined. `shell.sandbox = true` is set, but this host \
                 cannot enforce it (Landlock unavailable — kernel too old, Landlock disabled, or a \
                 non-Linux platform). Running anyway would give you no confinement while looking \
                 confined. Either run on a host with Landlock, or set `shell.sandbox = false` to \
                 accept unconfined execution deliberately. (cwd {cwd})"
            ),
            None,
            None,
        );
    }
    maybe_install_sandbox(&mut cmd, policy, cwd, scoped_target.as_deref());

    let start = Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return (
                format!("shell: failed to start (cwd {cwd}): {e}"),
                None,
                None,
            )
        }
    };
    crate::job_object::contain(&child);
    let pgid = child.id().map(|id| id as i32);
    let mut abort_guard = GroupKillOnDrop(pgid);
    let Some(stdout) = child.stdout.take() else {
        return (
            "shell: failed to capture stdout pipe".to_string(),
            None,
            None,
        );
    };
    let Some(stderr) = child.stderr.take() else {
        return (
            "shell: failed to capture stderr pipe".to_string(),
            None,
            None,
        );
    };
    let out_capture = SharedCapture::default();
    let err_capture = SharedCapture::default();
    let live = live::current();
    let out_task = tokio::spawn(read_capped(stdout, out_capture.clone(), live.clone()));
    let err_task = tokio::spawn(read_capped(stderr, err_capture.clone(), live));

    let (status_line, exit_code, timed_out) =
        match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await {
            Ok(Ok(status)) => {
                let code = status.code();
                (
                    format!(
                        "exit {}",
                        code.map(|c| c.to_string()).unwrap_or("signal".into())
                    ),
                    code,
                    false,
                )
            }
            Ok(Err(e)) => (format!("error: {e}"), None, false),
            Err(_) => {
                let cleanup_errors = terminate(&mut child, pgid).await;
                let cleanup_note = if cleanup_errors.is_empty() {
                    String::new()
                } else {
                    format!("; cleanup warnings: {}", cleanup_errors.join("; "))
                };
                (
                    format!("timed out after {timeout_secs}s (killed){cleanup_note}"),
                    None,
                    true,
                )
            }
        };

    abort_guard.0 = None;

    // On the normal-exit path the shell (`sh -c`) can exit while a backgrounded grandchild keeps
    // the stdout/stderr pipes open (e.g. `(sleep 30 &) ; echo done`). Kill the whole process group
    // so those leaked descendants release the pipes — otherwise the readers below never see EOF.
    // The timeout path already killed the group via `terminate`.
    let mut survivor_note = String::new();
    if !timed_out {
        if let Some(pg) = pgid {
            let survivors = background::survivors_in_group(pg);
            if !survivors.is_empty() {
                survivor_note = background::survivor_note(&survivors);
            }
        }
        kill_process_group(pgid);
    }

    // Bound the reader joins: even after the group kill, a process that escaped the group could
    // still hold a pipe open. A short timeout guarantees a leaked pipe can never stall the turn;
    // we take whatever was captured so far. Mirrors the PTY path's reader-drain guard.
    let ((out_bytes, out_capped, out_error), (err_bytes, err_capped, err_error)) = tokio::join!(
        drain_reader(out_task, &out_capture),
        drain_reader(err_task, &err_capture)
    );
    let duration_ms = start.elapsed().as_millis();

    let rendered = render_streams(&out_bytes, &err_bytes);
    let (body, truncated) = truncate_for_model(&rendered, MODEL_BUDGET);
    let total = out_bytes.len() + err_bytes.len();
    let mut header = format!("shell: {status_line} in {duration_ms}ms{survivor_note}");
    if truncated || out_capped || err_capped {
        header.push_str(&format!("  ({total} bytes captured, output truncated)"));
    }
    for (stream, error) in [("stdout", out_error), ("stderr", err_error)] {
        if let Some(error) = error {
            header.push_str(&format!("  ({stream}: {error})"));
        }
    }
    let full = truncated.then(|| format!("{header}\n\n{rendered}"));
    let result = if body.trim().is_empty() {
        header
    } else {
        format!("{header}\n\n{body}")
    };
    (result, exit_code, full)
}

/// What a drain timeout actually means, said in a way the model can act on.
///
/// Reaching this point is not ambiguous: the process group has already been killed, so the only
/// thing that can still hold the pipe open is a process that LEFT the group — something the
/// command started and detached (a browser, a dev server, a daemon). That is a specific,
/// recoverable situation with a specific fix, and saying "drain failed: timed out after 5000ms"
/// buries it.
///
/// Observed cost of the old wording: a headless Chrome left running by a test binary inherited the
/// command's stdout, so `prog | tail -6` never saw EOF, `tail` never exited, `sh` never exited, and
/// the call sat until its 600s timeout. The agent then spent ten minutes and several more timeouts
/// guessing at DISPLAY and CDP before working it out — with all of the evidence already in hand.
const PIPE_HELD_HINT: &str =
    "output pipe still open after the process tree was killed — something \
     this command started has detached and inherited it (a browser, server, or daemon). Redirect \
     it away from the pipe, e.g. `cmd >/dev/null 2>&1 &`, or run it under `setsid`";

/// Wait a bounded time for a reader to hit EOF, then return what it captured. A reader still
/// blocked on a pipe something detached is holding is stopped; its output so far is kept.
async fn drain_reader(
    task: tokio::task::JoinHandle<()>,
    captured: &SharedCapture,
) -> (Vec<u8>, bool, Option<String>) {
    let abort = task.abort_handle();
    let error = match tokio::time::timeout(READER_DRAIN_TIMEOUT, task).await {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(_) => {
            abort.abort();
            Some(PIPE_HELD_HINT.to_string())
        }
    };
    let (bytes, capped) = capture::lock(captured).snapshot();
    (bytes, capped, error)
}

/// Kill a child process by PID after a PTY timeout.
///
/// On Unix: SIGKILL to the process (not the group — portable-pty does not set a separate pgid).
/// On Windows: no-op (the PTY master close is sufficient for ConPTY to terminate the child).
/// This is a best-effort cleanup; errors are swallowed.
pub(super) fn pty_kill_child(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid {
        unsafe { libc::kill(p as i32, libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// Compute the scoped, writable `CARGO_TARGET_DIR` to inject for `command`, or `None` to leave the
/// environment untouched. Injection happens only when: (a) `base` is configured, (b) the caller has
/// not already set `CARGO_TARGET_DIR` (`caller_set == false` — an explicit choice always wins), and
/// (c) `command` is a cargo/rust build invocation. The result is a per-project subdir of `base`
/// keyed by the canonicalized cwd, so distinct projects keep separate incremental caches and
/// repeated builds of the same project stay incremental.
fn scoped_cargo_target(
    command: &str,
    cwd: &str,
    base: Option<&Path>,
    caller_set: bool,
) -> Option<PathBuf> {
    let base = base?;
    if caller_set || !is_cargo_command(command) {
        return None;
    }
    let cwd_path = Path::new(cwd);
    let resolved = if cwd_path.is_absolute() {
        cwd_path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(cwd_path)
    };
    let canon = resolved.canonicalize().unwrap_or(resolved);
    Some(base.join(project_slug(&canon)))
}

/// True when `command` runs `cargo` as a command token. Conservative by design: a stray `cargo`
/// argument to some other program would also match, but the only effect is relocating an otherwise
/// unused `CARGO_TARGET_DIR`, which is harmless.
fn is_cargo_command(command: &str) -> bool {
    command
        .split_whitespace()
        .any(|tok| tok == "cargo" || tok.ends_with("/cargo"))
}

/// A stable, filesystem-safe directory name for a project path: its sanitized basename plus an
/// FNV-1a hash of the full canonical path (deterministic across runs and process restarts, unlike
/// `DefaultHasher`), so two projects with the same basename never collide.
fn project_slug(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project");
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{safe}-{hash:016x}")
}

/// Probe Landlock support once per process and emit the "unconfined" warning at most once.
/// Returns `true` if a sandbox pre_exec should be installed.
fn sandbox_supported_once(policy: &SandboxPolicy) -> bool {
    if !policy.enabled {
        return false;
    }
    // Fast path: check support and warn once.
    use std::sync::OnceLock;
    static CHECKED: OnceLock<bool> = OnceLock::new();
    let supported = *CHECKED.get_or_init(|| {
        let s = sandbox::is_supported();
        if !s {
            tracing::warn!("Landlock unavailable; shell runs unconfined (sandbox = true has no effect on this kernel)");
        }
        s
    });
    supported
}

/// Attach a `pre_exec` hook to `cmd` that applies the Landlock sandbox in the child process.
/// On non-Unix platforms and when the sandbox is disabled or unsupported this is a no-op.
/// `extra_writable` is an additional path (e.g. the scoped CARGO_TARGET_DIR) folded into the
/// writable set so the confined command can write there.
fn maybe_install_sandbox(
    cmd: &mut Command,
    policy: &SandboxPolicy,
    cwd: &str,
    extra_writable: Option<&Path>,
) {
    if !sandbox_supported_once(policy) {
        return;
    }

    // Build the writable set in the parent (before fork) — PathBuf is Send + Clone.
    let cwd_path = PathBuf::from(cwd);
    let mut extra: Vec<PathBuf> = policy.writable.iter().map(PathBuf::from).collect();
    // A linked worktree keeps its index, HEAD and refs in the main checkout's `.git`; without it
    // writable, every `git add`/`commit` in the worktree fails under the sandbox.
    extra.extend(crate::workspace::worktree_git_dirs(&cwd_path));
    if let Some(p) = extra_writable {
        extra.push(p.to_path_buf());
    }
    let writable = sandbox::effective_writable(&cwd_path, &extra);

    // Build the ruleset HERE, in the parent, before fork. Only async-signal-safe calls are legal
    // between fork and exec, and this parent is multithreaded (tokio), so allocating in the child
    // risks deadlocking in `malloc` if another thread held its lock at fork — a silent hang with
    // no output rather than an error. Everything that allocates therefore happens now.
    #[cfg(target_os = "linux")]
    {
        let prepared = match crate::sandbox::linux::prepare_landlock(&writable) {
            Ok(prepared) => prepared,
            Err(error) => {
                // Support was detected, so failing to build the ruleset must fail the spawn
                // rather than silently running unconfined. Reported here, where formatting is
                // safe, and surfaced as the command's failure.
                tracing::error!(
                    error = %error,
                    "landlock ruleset could not be prepared; refusing to spawn unconfined"
                );
                unsafe {
                    cmd.pre_exec(move || {
                        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                    });
                }
                return;
            }
        };

        // `restrict_self` consumes the ruleset, but `pre_exec` takes an FnMut, so it moves out of
        // an Option. A second call (the command being spawned twice) finds None and fails closed
        // rather than running unconfined.
        let mut prepared = Some(prepared);
        unsafe {
            // tokio::process::Command exposes pre_exec via std::os::unix::process::CommandExt
            // which is blanket-implemented — no explicit use needed.
            cmd.pre_exec(move || crate::sandbox::linux::restrict_once(&mut prepared));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (cmd, writable);
    }
}

/// The shell + the arguments that precede the command string: `[terminal] agent_shell` when set,
/// else `sh -c` on Unix and `cmd /C` on Windows (Windows has no `sh` by default). Keeps the tool
/// runnable on all three platforms (cross-platform mandate; known-issues.md). The config is read
/// once per process: changing the shell takes a restart.
fn shell_invocation() -> (&'static str, &'static [&'static str]) {
    static CONFIGURED: std::sync::OnceLock<Option<(&'static str, &'static [&'static str])>> =
        std::sync::OnceLock::new();
    let configured = CONFIGURED.get_or_init(|| {
        forge_config::load()
            .ok()
            .and_then(|config| config.terminal.agent_shell.invocation())
    });
    if let Some(invocation) = configured {
        return *invocation;
    }
    #[cfg(windows)]
    {
        ("cmd", &["/C"])
    }
    #[cfg(not(windows))]
    {
        ("sh", &["-c"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_a_running_command_kills_its_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let tool = ShellTool::in_workspace(dir.path());
        let cmd = format!("sleep 313 & echo $! > {}; wait", pidfile.display());
        let args = serde_json::json!({ "command": cmd });
        let _ = tokio::time::timeout(Duration::from_millis(700), tool.run(&args)).await;
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let alive = unsafe { libc::kill(pid, 0) } == 0
            && !std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| s.contains(") Z"))
                .unwrap_or(true);
        assert!(!alive, "grandchild {pid} survived the drop");
    }

    #[tokio::test]
    async fn a_fixed_long_sleep_is_refused_before_anything_runs() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let tool = ShellTool::in_workspace(dir.path());
        let command = format!("sleep 540; touch {}", marker.display());
        for args in [
            serde_json::json!({ "command": command }),
            serde_json::json!({ "commands": ["true", command] }),
        ] {
            let err = tool.run(&args).await.unwrap_err().to_string();
            assert!(err.contains("refused: a fixed 'sleep 540'"), "{err}");
            assert!(err.contains("poll_until_exit_zero"), "{err}");
        }
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn workspace_shell_defaults_to_its_own_root() {
        let root =
            std::env::temp_dir().join(format!("forge-shell-workspace-{}", std::process::id()));
        let peer = std::env::temp_dir().join(format!("forge-shell-peer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&peer);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&peer).unwrap();
        let tool = ShellTool::in_workspace(&root);
        let output = tool
            .run(&serde_json::json!({ "command": "pwd" }))
            .await
            .unwrap();
        assert!(output.contains(root.canonicalize().unwrap().to_string_lossy().as_ref()));
        let escaped = tool
            .run(&serde_json::json!({ "command": "pwd", "cwd": peer }))
            .await
            .unwrap_err();
        assert!(escaped
            .to_string()
            .contains("outside the session workspace"));
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(peer);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_workspace_shell_follows_the_session_into_another_root() {
        let dir = tempfile::tempdir().unwrap();
        let (start, moved) = (dir.path().join("main"), dir.path().join("wt"));
        std::fs::create_dir_all(&start).unwrap();
        std::fs::create_dir_all(&moved).unwrap();
        let mut registry = crate::ToolRegistry::with_core_tools_in(&start);
        registry.register(Box::new(ShellTool::in_workspace(&start)));
        registry.rebind_workspace(&moved).unwrap();
        let output = registry
            .get("shell")
            .unwrap()
            .run(&serde_json::json!({ "command": "pwd" }))
            .await
            .unwrap();
        assert!(
            output.contains(moved.canonicalize().unwrap().to_string_lossy().as_ref()),
            "{output}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_workspace_shells_do_not_cross_contaminate() {
        let base =
            std::env::temp_dir().join(format!("forge-shell-concurrent-{}", std::process::id()));
        let first = base.join("first");
        let second = base.join("second");
        let sentinel = base.join("sentinel");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::create_dir_all(&sentinel).unwrap();

        let first_tool = ShellTool::in_workspace(&first);
        let second_tool = ShellTool::in_workspace(&second);
        let first_args = serde_json::json!({ "command": "printf first > marker; pwd" });
        let second_args = serde_json::json!({ "command": "printf second > marker; pwd" });
        let (first_out, second_out) =
            tokio::join!(first_tool.run(&first_args), second_tool.run(&second_args),);
        assert!(first_out
            .unwrap()
            .contains(first.canonicalize().unwrap().to_string_lossy().as_ref()));
        assert!(second_out
            .unwrap()
            .contains(second.canonicalize().unwrap().to_string_lossy().as_ref()));
        assert_eq!(
            std::fs::read_to_string(first.join("marker")).unwrap(),
            "first"
        );
        assert_eq!(
            std::fs::read_to_string(second.join("marker")).unwrap(),
            "second"
        );
        assert!(!sentinel.join("marker").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    // Execution tests are POSIX-only (the tool shells out to `sh`).
    #[cfg(unix)]
    mod exec {
        use super::*;

        fn no_sandbox() -> SandboxPolicy {
            SandboxPolicy::default()
        }

        const NO_JOBS: PollJobs<'static> = PollJobs {
            workspace: None,
            pids: &[],
        };

        #[tokio::test]
        async fn a_poll_on_a_job_that_dies_stops_waiting_and_says_so() {
            let dir = tempfile::tempdir().unwrap();
            let cwd = dir.path().to_str().unwrap().to_string();
            let job = background::start(
                "echo compiling; sleep 1; exit 3",
                &cwd,
                Some(dir.path()),
                &no_sandbox(),
            )
            .await
            .unwrap();
            let command = format!("grep -q 'build complete' {}", job.log.display());
            let watched = watched_jobs(&command, Some(dir.path()), &cwd);
            assert_eq!(watched, vec![job.pid], "the poll names the job's log");
            let start = Instant::now();
            let out = run_poll(
                &command,
                &cwd,
                30,
                1,
                &no_sandbox(),
                PollJobs {
                    workspace: Some(dir.path()),
                    pids: &watched,
                },
            )
            .await;
            assert!(out.contains("stopped waiting"), "{out}");
            assert!(out.contains("exited 3"), "{out}");
            assert!(out.contains("compiling"), "the log tail travels: {out}");
            assert!(start.elapsed() < Duration::from_secs(10), "{out}");
        }

        #[tokio::test]
        async fn a_poll_with_no_job_to_watch_waits_out_its_budget() {
            let dir = tempfile::tempdir().unwrap();
            let cwd = dir.path().to_str().unwrap().to_string();
            assert!(watched_jobs("test -f done", Some(dir.path()), &cwd).is_empty());
        }

        #[cfg(target_os = "linux")]
        #[tokio::test]
        async fn output_survives_a_detached_process_holding_the_pipe() {
            let out = run_command(
                "echo 'tests: 3 passed'; setsid sleep 8 & echo done",
                ".",
                30,
                &no_sandbox(),
            )
            .await;
            assert!(out.contains("tests: 3 passed"), "{out}");
            assert!(out.contains("output pipe still open"), "{out}");
        }

        #[tokio::test]
        async fn runs_and_captures_stdout_and_exit() {
            let out = run_command("echo hello", ".", 30, &no_sandbox()).await;
            assert!(out.contains("hello"), "stdout captured: {out}");
            assert!(out.contains("exit 0"), "exit code reported: {out}");
        }

        #[tokio::test]
        async fn non_zero_exit_is_reported_with_output() {
            let out = run_command("echo oops >&2; exit 3", ".", 30, &no_sandbox()).await;
            assert!(out.contains("exit 3"), "non-zero exit: {out}");
            assert!(out.contains("oops"), "stderr captured: {out}");
        }

        #[tokio::test]
        async fn command_not_found_is_a_normal_result() {
            let out = run_command("definitelynotacommand_xyz", ".", 30, &no_sandbox()).await;
            assert!(out.contains("exit 127"), "not-found exit 127: {out}");
        }

        #[tokio::test]
        async fn timeout_kills_and_reports() {
            let start = Instant::now();
            let out = run_command("sleep 30", ".", 1, &no_sandbox()).await;
            assert!(out.contains("timed out"), "timeout reported: {out}");
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "must not wait for the full sleep"
            );
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn timeout_kills_background_descendant_with_the_process_group() {
            let pid_file = std::env::temp_dir().join(format!(
                "forge-shell-timeout-child-{}.pid",
                forge_types::new_id()
            ));
            let command = format!("(sleep 30 & echo $! > '{}'); sleep 30", pid_file.display());
            let out = run_command(&command, ".", 1, &no_sandbox()).await;
            assert!(out.contains("timed out"), "timeout reported: {out}");

            let pid: i32 = std::fs::read_to_string(&pid_file)
                .expect("background child writes its pid before timeout")
                .trim()
                .parse()
                .expect("pid is numeric");
            let mut alive = true;
            for _ in 0..20 {
                if unsafe { libc::kill(pid, 0) } == -1 {
                    alive = false;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if alive {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            let _ = std::fs::remove_file(pid_file);
            assert!(!alive, "timeout must kill descendants, pid {pid} survived");
        }

        #[tokio::test]
        async fn stdin_is_closed_no_hang() {
            // `cat` with no args reads stdin; with /dev/null it gets EOF and exits promptly.
            let out = run_command("cat", ".", 5, &no_sandbox()).await;
            assert!(out.contains("exit 0"), "cat got EOF and exited: {out}");
        }

        #[tokio::test]
        async fn bad_cwd_is_a_spawn_failure_not_a_panic() {
            let out = run_command("echo hi", "/no/such/dir/xyz", 5, &no_sandbox()).await;
            assert!(out.contains("failed to start"), "spawn failure: {out}");
        }

        /// A command that backgrounds a long-running process inheriting stdout must return
        /// promptly with its real output, not hang on the leaked pipe. Before the fix the reader
        /// task awaited with no timeout, so the inherited-stdout grandchild kept the pipe open and
        /// the whole turn stalled for the full 30s sleep.
        #[tokio::test]
        async fn backgrounded_child_does_not_hang_on_normal_exit() {
            let start = Instant::now();
            let out = tokio::time::timeout(
                Duration::from_secs(15),
                run_command("(sleep 30 & ) ; echo done", ".", 30, &no_sandbox()),
            )
            .await
            .expect("must return promptly, not hang on the inherited-stdout grandchild");
            assert!(out.contains("done"), "real output returned: {out}");
            assert!(out.contains("exit 0"), "shell exited cleanly: {out}");
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "must not wait for the backgrounded sleep, elapsed: {:?}",
                start.elapsed()
            );
        }

        /// The reader-drain guard exists for exactly one situation: a process that LEFT the
        /// process group survives the group kill and keeps the output pipe open, so the read never
        /// sees EOF. The message it produces is the only explanation the model gets, so it has to
        /// name the cause and the fix rather than report that a timer expired.
        ///
        /// The real incident: a test binary left a headless Chrome running; Chrome inherited the
        /// command's stdout, so `prog | tail -6` never saw EOF, `tail` never exited, `sh` never
        /// exited, and the call sat until its 600s timeout. The agent then burned ten minutes and
        /// several more timeouts guessing at DISPLAY and CDP settings, because "drain failed:
        /// timed out after 5000ms" says nothing about a detached process holding a pipe.
        ///
        /// Driven through `drain_reader` directly with a reader that never finishes. Constructing
        /// a process that both escapes the group AND keeps the pipe is not portable enough to pin
        /// in a unit test — `setsid` drops the descriptors on some systems — and the wording is
        /// what this change is actually about.
        /// Takes the real `READER_DRAIN_TIMEOUT`; tokio's time pausing needs the `test-util`
        /// feature, which is not worth adding to the workspace for one assertion about wording.
        #[tokio::test]
        async fn a_stuck_reader_is_explained_not_just_timed_out() {
            let captured = SharedCapture::default();
            capture::lock(&captured).push(b"3 passed, 1 failed\n");
            let never = tokio::spawn(std::future::pending::<()>());
            let (bytes, capped, error) = drain_reader(never, &captured).await;

            assert_eq!(
                bytes, b"3 passed, 1 failed\n",
                "output read before the stall is kept"
            );
            assert!(!capped);
            let error = error.expect("a stuck reader must report something");
            assert!(
                error.contains("output pipe still open"),
                "must say WHAT happened: {error}"
            );
            assert!(error.contains("detached"), "must name the cause: {error}");
            assert!(
                error.contains("setsid") || error.contains("/dev/null"),
                "must give the fix: {error}"
            );
            assert!(
                !error.contains("timed out after"),
                "a bare timer reading explained nothing: {error}"
            );
        }

        #[tokio::test]
        async fn poll_returns_immediately_on_exit_zero() {
            let out = run_poll("true", ".", 10, 1, &no_sandbox(), NO_JOBS).await;
            assert!(
                out.contains("ready after"),
                "true exits 0 immediately: {out}"
            );
            assert!(
                !out.contains("not ready"),
                "must not yield resumable: {out}"
            );
        }

        #[tokio::test]
        async fn poll_succeeds_once_command_starts_exiting_zero() {
            // A counter file the command increments each attempt; exits non-zero until the 3rd.
            let f = std::env::temp_dir().join(format!("forge_poll_{}.cnt", std::process::id()));
            let _ = std::fs::remove_file(&f);
            let fp = f.display();
            let cmd = format!(
                "n=$(cat {fp} 2>/dev/null || echo 0); n=$((n+1)); echo $n > {fp}; [ \"$n\" -ge 3 ]"
            );
            let out = run_poll(&cmd, ".", 30, 1, &no_sandbox(), NO_JOBS).await;
            let _ = std::fs::remove_file(&f);
            assert!(
                out.contains("ready after") && !out.contains("not ready"),
                "should succeed once the command starts exiting 0: {out}"
            );
        }

        #[tokio::test]
        async fn poll_wired_through_tool_run_args() {
            // Exercises arg-parsing of poll_until_exit_zero + poll_interval_secs in ShellTool::run.
            let tool = ShellTool::default();
            let out = tool
                .run(&serde_json::json!({
                    "command": "true",
                    "poll_until_exit_zero": true,
                    "poll_interval_secs": 1
                }))
                .await
                .unwrap();
            assert!(
                out.contains("ready after"),
                "poll args honored via run(): {out}"
            );
        }

        #[tokio::test]
        async fn poll_yields_resumable_result_when_budget_elapses() {
            let start = Instant::now();
            let out = run_poll("false", ".", 2, 1, &no_sandbox(), NO_JOBS).await;
            assert!(
                out.contains("not ready"),
                "always-failing yields resumable: {out}"
            );
            assert!(
                out.contains("call shell again"),
                "resumable hint present: {out}"
            );
            assert!(
                !out.contains("timed out"),
                "must NOT be the killed-timeout path: {out}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "bounded by the budget, not the command: {out}"
            );
        }

        /// Cross-platform: a disabled sandbox must not change command behaviour.
        #[tokio::test]
        async fn disabled_sandbox_runs_normally() {
            let policy = SandboxPolicy {
                enabled: false,
                writable: vec![],
                cargo_target_base: None,
            };
            let out = run_command("echo sandbox_off", ".", 10, &policy).await;
            assert!(out.contains("sandbox_off"), "output: {out}");
            assert!(out.contains("exit 0"), "exit: {out}");
        }

        #[test]
        fn is_cargo_command_detects_cargo_token() {
            assert!(is_cargo_command("cargo check"));
            assert!(is_cargo_command("cargo build --release -p forge-agent"));
            assert!(is_cargo_command("RUSTFLAGS=-Dwarnings cargo test"));
            assert!(is_cargo_command("make deps && cargo clippy"));
            assert!(is_cargo_command("/home/u/.cargo/bin/cargo run"));
            assert!(!is_cargo_command("echo cargoisnothere"));
            assert!(!is_cargo_command("ls -la target"));
            assert!(!is_cargo_command("rustc --version"));
        }

        #[test]
        fn scoped_cargo_target_only_for_build_commands_under_base() {
            let base = std::path::PathBuf::from("/scratch/forge-cargo-target");

            // Disabled when no base is configured.
            assert_eq!(scoped_cargo_target("cargo check", ".", None, false), None);
            // Disabled for non-cargo commands.
            assert_eq!(
                scoped_cargo_target("echo hi", ".", Some(&base), false),
                None
            );
            // Respect an explicit caller-set CARGO_TARGET_DIR.
            assert_eq!(
                scoped_cargo_target("cargo build", ".", Some(&base), true),
                None
            );

            // Enabled: a per-project subdir of the base.
            let got = scoped_cargo_target("cargo check", "/abs/proj", Some(&base), false)
                .expect("should inject for cargo under a base");
            assert!(got.starts_with(&base), "under the base: {got:?}");
            assert!(
                got.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("proj-"),
                "slug keyed by basename: {got:?}"
            );
        }

        #[test]
        fn project_slug_is_stable_and_distinct_per_path() {
            let a = project_slug(std::path::Path::new("/home/u/repo"));
            let b = project_slug(std::path::Path::new("/home/u/repo"));
            let c = project_slug(std::path::Path::new("/tmp/repo"));
            assert_eq!(a, b, "same path -> stable slug");
            assert_ne!(a, c, "same basename, different path -> distinct slug");
            assert!(a.starts_with("repo-"));
        }
    }

    // PTY execution tests — Unix only (portable-pty's UnixPty backend).
    #[cfg(unix)]
    mod pty {
        use super::*;

        /// pty:true must be refused while the shell sandbox is on (else it's a Landlock escape).
        #[tokio::test]
        async fn pty_refused_under_sandbox() {
            let tool = ShellTool {
                policy: crate::SandboxPolicy {
                    enabled: true,
                    writable: vec![],
                    cargo_target_base: None,
                },
                workspace: None,
                rtk: None,
            };
            let out = tool
                .run(&serde_json::json!({"command": "echo hi", "pty": true}))
                .await
                .unwrap();
            assert!(
                out.contains("disabled while the shell sandbox"),
                "got: {out}"
            );
        }

        /// A plain `echo hello` under PTY must return "hello" in the output and exit 0.
        #[tokio::test]
        async fn pty_echo_hello() {
            let out = super::super::pty::run_command_pty("echo hello", ".", 30)
                .await
                .0;
            assert!(out.contains("hello"), "pty echo output: {out}");
            assert!(out.contains("exit 0"), "pty exit code: {out}");
        }

        /// With pty:true, the child process sees a real TTY (isatty returns true).
        /// Without pty (default), the child has no TTY.
        #[tokio::test]
        async fn pty_isatty_true_vs_notty() {
            // `test -t 1` exits 0 if fd 1 is a tty; we echo a marker based on that.
            let pty_out =
                super::super::pty::run_command_pty("test -t 1 && echo TTY || echo NOTTY", ".", 10)
                    .await
                    .0;
            assert!(
                pty_out.contains("TTY") && !pty_out.contains("NOTTY"),
                "pty:true should report TTY, got: {pty_out}"
            );

            let no_pty_out = run_command(
                "test -t 1 && echo TTY || echo NOTTY",
                ".",
                10,
                &SandboxPolicy::default(),
            )
            .await;
            assert!(
                no_pty_out.contains("NOTTY"),
                "pty:false should report NOTTY, got: {no_pty_out}"
            );
        }

        /// A slow command under PTY must time out quickly without hanging.
        #[tokio::test]
        async fn pty_timeout_kills_fast() {
            let start = Instant::now();
            let out = super::super::pty::run_command_pty("sleep 60", ".", 1)
                .await
                .0;
            assert!(out.contains("timed out"), "pty timeout reported: {out}");
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "must not wait for the full sleep, elapsed: {:?}",
                start.elapsed()
            );
        }
    }

    // Execution tests for the Windows `cmd /C` path — run on the windows-latest CI runner.
    #[cfg(windows)]
    mod exec_windows {
        use super::*;

        fn no_sandbox() -> SandboxPolicy {
            SandboxPolicy::default()
        }

        #[tokio::test]
        async fn runs_and_captures_stdout_and_exit() {
            let out = run_command("echo hello", ".", 30, &no_sandbox()).await;
            assert!(out.contains("hello"), "stdout captured: {out}");
            assert!(out.contains("exit 0"), "exit code reported: {out}");
        }

        #[tokio::test]
        async fn non_zero_exit_is_reported() {
            let out = run_command("exit 3", ".", 30, &no_sandbox()).await;
            assert!(out.contains("exit 3"), "non-zero exit: {out}");
        }

        #[tokio::test]
        async fn timeout_kills_and_reports() {
            // `ping -n 20` sleeps ~19s between echoes; a 1s timeout must kill it fast.
            let start = Instant::now();
            let out = run_command("ping -n 20 127.0.0.1", ".", 1, &no_sandbox()).await;
            assert!(out.contains("timed out"), "timeout reported: {out}");
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "must not wait for the full ping"
            );
        }

        #[tokio::test]
        async fn bad_cwd_is_a_spawn_failure_not_a_panic() {
            let out = run_command("echo hi", "Z:\\no\\such\\dir\\xyz", 5, &no_sandbox()).await;
            assert!(out.contains("failed to start"), "spawn failure: {out}");
        }
    }

    /// The group kill is right, but doing it silently is what cost a real session hours: `cmd &`
    /// returns exit 0, the process is SIGKILLed a millisecond later, and nothing says so. The
    /// result must name the casualty and point at the flag that would have kept it.
    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn a_foreground_call_says_when_it_killed_what_the_command_left_running() {
        let out = run_command(
            "sleep 30 >/dev/null 2>&1 &",
            ".",
            10,
            &SandboxPolicy::default(),
        )
        .await;
        assert!(
            out.contains("killed 1 process(es)"),
            "the kill must be reported, not silent: {out}"
        );
        assert!(
            out.contains("background:true"),
            "and it must say what to do instead: {out}"
        );
    }

    /// A quiet command must not pay for the check with a bogus warning.
    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn a_command_that_leaves_nothing_running_gets_no_note() {
        let out = run_command("echo hi", ".", 10, &SandboxPolicy::default()).await;
        assert!(!out.contains("killed"), "{out}");
    }

    /// End to end through the tool's own arguments: background:true must hand back an id that
    /// `shell_job` can then act on, with the process still alive in between.
    #[tokio::test]
    #[cfg(unix)]
    async fn the_background_flag_starts_a_job_that_shell_job_can_find_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let shell = ShellTool::with_policy_in_workspace(SandboxPolicy::default(), dir.path());
        let started = shell
            .run(&json!({ "command": "sleep 30", "background": true }))
            .await
            .unwrap();
        assert!(started.contains("started background job"), "{started}");
        assert!(started.contains(JOB_HINT), "{started}");
        let pid: u32 = started
            .split("job ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|id| id.parse().ok())
            .unwrap_or_else(|| panic!("no job id in: {started}"));

        let jobs = ShellJobTool::in_workspace(dir.path());
        let listed = jobs.run(&json!({ "action": "list" })).await.unwrap();
        assert!(listed.contains(&pid.to_string()), "{listed}");
        assert!(
            jobs.run(&json!({ "action": "status", "id": pid }))
                .await
                .unwrap()
                .contains("running"),
            "the job must still be alive after the call that started it returned"
        );

        jobs.run(&json!({ "action": "stop", "id": pid }))
            .await
            .unwrap();
        let after = jobs
            .run(&json!({ "action": "status", "id": pid }))
            .await
            .unwrap();
        assert!(
            !after.contains("running"),
            "stop must be visible in status: {after}"
        );
    }

    async fn start_job(dir: &std::path::Path, command: &str) -> u32 {
        let shell = ShellTool::with_policy_in_workspace(SandboxPolicy::default(), dir);
        let started = shell
            .run(&json!({ "command": command, "background": true }))
            .await
            .unwrap();
        started
            .split("job ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|id| id.parse().ok())
            .unwrap_or_else(|| panic!("no job id in: {started}"))
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn wait_returns_the_exit_code_and_log_tail_when_the_job_ends_in_time() {
        let dir = tempfile::tempdir().unwrap();
        let pid = start_job(dir.path(), "echo building; sleep 1; echo built; exit 3").await;
        let jobs = ShellJobTool::in_workspace(dir.path());
        let started = std::time::Instant::now();
        let out = jobs
            .run(&json!({ "action": "wait", "id": pid, "timeout_secs": 20 }))
            .await
            .unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "{out}"
        );
        assert!(out.contains("exited 3"), "{out}");
        assert!(out.contains("built"), "{out}");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn wait_gives_up_at_the_timeout_and_leaves_the_job_running() {
        let dir = tempfile::tempdir().unwrap();
        let pid = start_job(dir.path(), "echo up; sleep 30").await;
        let jobs = ShellJobTool::in_workspace(dir.path());
        let out = jobs
            .run(&json!({ "action": "wait", "id": pid, "timeout_secs": 1 }))
            .await
            .unwrap();
        assert!(
            out.lines()
                .next()
                .is_some_and(|l| l.starts_with("job ") && l.contains(" is running")),
            "the progress ledger reads this head as waiting: {out}"
        );
        assert!(out.contains("up"), "{out}");
        let status = jobs
            .run(&json!({ "action": "status", "id": pid }))
            .await
            .unwrap();
        assert!(status.contains("running"), "{status}");
        jobs.run(&json!({ "action": "stop", "id": pid }))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn wait_on_an_unknown_job_is_an_error_and_an_already_ended_job_answers_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = ShellJobTool::in_workspace(dir.path());
        assert!(jobs
            .run(&json!({ "action": "wait", "id": 4_000_000 }))
            .await
            .is_err());
        #[cfg(unix)]
        {
            let pid = start_job(dir.path(), "echo quick").await;
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            let started = std::time::Instant::now();
            let out = jobs
                .run(&json!({ "action": "wait", "id": pid }))
                .await
                .unwrap();
            assert!(
                started.elapsed() < std::time::Duration::from_secs(3),
                "{out}"
            );
            assert!(out.contains("exited 0") && out.contains("quick"), "{out}");
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn an_interrupted_wait_still_announces_the_jobs_exit() {
        let dir = tempfile::tempdir().unwrap();
        let pid = start_job(dir.path(), "sleep 30").await;
        let jobs = ShellJobTool::in_workspace(dir.path());
        let args = json!({ "action": "wait", "id": pid, "timeout_secs": 30 });
        let waiting = jobs.run(&args);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(400), waiting)
                .await
                .is_err()
        );
        assert!(
            !background::take_stopping_for_test(pid),
            "the dropped wait left the pid marked as stopping"
        );
        jobs.run(&json!({ "action": "stop", "id": pid }))
            .await
            .unwrap();
    }
}
