//! Background jobs: processes that are meant to outlive the tool call that started them.
//!
//! The foreground path deliberately SIGKILLs the whole process group once a command returns, so a
//! leaked descendant cannot hold the output pipes open and stall the turn. That is right for
//! `cmd &` inside a normal call — and fatal for the one case where the process IS the point: an
//! emulator, a dev server, a tunnel, a daemon under test. `nohup` does not save it, because nohup
//! only detaches from the terminal; the child keeps the shell's process group and the group kill
//! still reaches it. That trap cost a real session hours of "the sandbox kills my background
//! processes" before the mechanism was found.
//!
//! So a background job is spawned into its **own session** (`setsid`), which is what actually puts
//! it out of reach of any process-group kill, with stdout and stderr on a **log file** rather than
//! a pipe, so there is no descriptor for anything to hold open. The job then survives not just the
//! call but the Forge process itself.
//!
//! State lives on disk under the workspace's folder in Forge's data directory
//! (`<state>/jobs/`, see [`forge_config::workspace_state_dir`]; never the user's tree) — one
//! `<pid>.json` record and one `<pid>.log` per job — so a later call, a later turn, or a whole new session can still find,
//! read, and stop what an earlier one started. The job id IS the pid: there is no second
//! identifier to keep straight, and `kill <id>` from a human's terminal means the same thing.

use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use forge_types::SideEffect;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::sandbox::SandboxPolicy;
use crate::{str_arg, Tool, ToolError};

/// Bytes of log tail handed back by default. Small enough to keep a status check cheap; the log
/// file itself is always there for a full read.
pub const DEFAULT_TAIL_LINES: usize = 40;
/// Grace period between SIGTERM and SIGKILL when stopping a job.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// How a background job ended, handed to the sink installed by [`scope_job_exit_sink`].
#[derive(Debug, Clone)]
pub struct JobExit {
    pub pid: u32,
    pub command: String,
    /// Exit code, or -1 when a signal killed it.
    pub code: i64,
    /// The last lines of the job's log, for a one-glance summary.
    pub tail: String,
    /// Set when this is a `watch` match on a running job, not an exit; `code` is then meaningless.
    pub matched: Option<JobMatch>,
}

/// A line of a running job's log that matched the `watch` pattern its shell call registered.
#[derive(Debug, Clone)]
pub struct JobMatch {
    pub pattern: String,
    pub line: String,
}

/// Called once when a job started under [`scope_job_exit_sink`] exits on its own.
pub type JobExitSink = std::sync::Arc<dyn Fn(JobExit) + Send + Sync>;

tokio::task_local! {
    static JOB_EXIT_SINK: JobExitSink;
}

/// Pids `stop` is killing on purpose: their exit is the caller's own doing, not news.
static STOPPING: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Run `fut` so any background job it starts reports its natural exit to `sink`. This is how a
/// session learns that a job IT started finished, without every other session in the process (or
/// jobs it did not start) being told.
pub async fn scope_job_exit_sink<F: std::future::Future>(sink: JobExitSink, fut: F) -> F::Output {
    JOB_EXIT_SINK.scope(sink, fut).await
}

fn workspace_root(workspace: Option<&Path>, cwd: &str) -> PathBuf {
    #[cfg(test)]
    crate::test_state::isolate();
    workspace
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(cwd))
}

/// Where job records and logs live for a workspace: Forge's own data directory, keyed by the
/// workspace, so a job's files never appear in the user's project tree.
pub fn jobs_dir(workspace: Option<&Path>, cwd: &str) -> PathBuf {
    forge_config::state_subdir(&workspace_root(workspace, cwd), "jobs")
}

/// Where earlier versions kept job records: `<workspace>/.forge/jobs/`. Jobs recorded there are
/// still found, listed and stopped; new ones are never written there. Their logs sit beside them,
/// and a running one holds its log open, so they are left where they are rather than moved.
fn legacy_jobs_dir(workspace: Option<&Path>, cwd: &str) -> PathBuf {
    forge_config::legacy_state_subdir(&workspace_root(workspace, cwd), "jobs")
}

/// The folder holding job `id`'s record: the current one, else the legacy one that has it.
pub(super) fn job_dir(workspace: Option<&Path>, cwd: &str, id: u32) -> PathBuf {
    let record = format!("{id}.json");
    let current = jobs_dir(workspace, cwd);
    if current.join(&record).is_file() {
        return current;
    }
    let legacy = legacy_jobs_dir(workspace, cwd);
    if legacy.join(&record).is_file() {
        return legacy;
    }
    current
}

/// A job as it exists on disk.
pub struct Job {
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    pub log: PathBuf,
    pub started_at: u64,
    /// `/proc/<pid>/stat` start time, when the platform has one. Guards against a recycled pid
    /// making a long-dead job look alive.
    start_ticks: Option<u64>,
    /// Exit code, once observed. `None` while running, or if Forge was not alive to see it.
    exit: Option<i64>,
    /// The public preview tunnel fronting this job (`shell_job` expose), while it is up.
    pub tunnel: Option<super::preview::TunnelRecord>,
}

impl Job {
    /// Whether the process is still there — the recorded exit wins, then pid liveness, then the
    /// start-time guard that rules out a recycled pid.
    pub fn is_running(&self) -> bool {
        if self.exit.is_some() {
            return false;
        }
        if !pid_alive(self.pid) {
            return false;
        }
        match (self.start_ticks, proc_start_ticks(self.pid)) {
            (Some(recorded), Some(current)) => recorded == current,
            _ => true,
        }
    }

    /// The recorded exit code, once Forge saw the job end.
    pub fn exit_code(&self) -> Option<i64> {
        self.exit
    }

    pub fn status(&self) -> String {
        match (self.is_running(), self.exit) {
            (true, _) => "running".to_string(),
            (false, Some(code)) => format!("exited {code}"),
            (false, None) => "gone".to_string(),
        }
    }

    /// One line for a listing.
    pub fn summary(&self) -> String {
        let age = now_secs().saturating_sub(self.started_at);
        format!(
            "{:<7} {:<10} {:>6}s  {}",
            self.pid,
            self.status(),
            age,
            first_line(&self.command)
        )
    }
}

/// Start a command as a background job and return its record.
///
/// The sandbox policy is applied exactly as it is for a foreground command: a background job is
/// not a way around confinement.
pub async fn start(
    command: &str,
    cwd: &str,
    workspace: Option<&Path>,
    policy: &SandboxPolicy,
) -> Result<Job, String> {
    start_with(command, cwd, workspace, policy, false).await
}

pub(super) fn mark_stopping(pid: u32) {
    if let Ok(mut stopping) = STOPPING.lock() {
        stopping.push(pid);
    }
}

/// Whether a job started now would report its exit to this session.
pub(super) fn has_job_exit_sink() -> bool {
    JOB_EXIT_SINK.try_with(|_| ()).is_ok()
}

pub(super) async fn start_with(
    command: &str,
    cwd: &str,
    workspace: Option<&Path>,
    policy: &SandboxPolicy,
    inline: bool,
) -> Result<Job, String> {
    if policy.enabled && !crate::sandbox::is_supported() {
        return Err(
            "refusing to start a background job unconfined: `shell.sandbox = true` is set but \
             this host cannot enforce it (no Landlock). Set `shell.sandbox = false` to accept \
             unconfined execution deliberately."
                .to_string(),
        );
    }
    let dir = jobs_dir(workspace, cwd);
    forge_config::prepare_workspace_state(&workspace_root(workspace, cwd))
        .map_err(|e| format!("create {}: {e}", dir.display()))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;

    // The log has to exist before the spawn (it is the child's stdout), but the id is the pid,
    // which only exists after it. Open under a provisional name and rename once the pid is known —
    // the child's descriptor follows the file, not the path.
    let started_at = now_secs();
    let provisional = dir.join(format!(".starting-{started_at}-{}.log", std::process::id()));
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&provisional)
        .map_err(|e| format!("open log {}: {e}", provisional.display()))?;
    let log_for_err = log_file
        .try_clone()
        .map_err(|e| format!("clone log handle: {e}"))?;

    let (shell, leading_args) = super::shell_invocation();
    let mut cmd = Command::new(shell);
    cmd.args(leading_args)
        .arg(command)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log_file))
        .stderr(std::process::Stdio::from(log_for_err))
        // Explicitly NOT kill_on_drop: outliving this call is the entire point.
        .kill_on_drop(false);
    for var in forge_types::child_env::scrubbed_vars() {
        cmd.env_remove(var);
    }
    detach_into_new_session(&mut cmd);
    super::maybe_install_sandbox(&mut cmd, policy, cwd, None);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_file(&provisional);
            return Err(format!("failed to start (cwd {cwd}): {error}"));
        }
    };
    crate::job_object::contain(&child);
    let Some(pid) = child.id() else {
        return Err("the job exited before its pid could be read".to_string());
    };

    let log = dir.join(format!("{pid}.log"));
    let _ = std::fs::rename(&provisional, &log);
    let job = Job {
        pid,
        command: command.to_string(),
        cwd: cwd.to_string(),
        log,
        started_at,
        start_ticks: proc_start_ticks(pid),
        exit: None,
        tunnel: None,
    };
    write_record(&dir, &job)?;
    if inline {
        super::inline::mark(pid);
    }

    // Watch for the exit so `status` can report a real code rather than only "gone". This task
    // also reaps the child, which is what keeps a finished job from lingering as a zombie and
    // reading as still-running. If Forge exits first the job is simply reparented to init and the
    // pid-liveness check takes over.
    let dir_for_task = dir.clone();
    let sink = JOB_EXIT_SINK.try_with(Clone::clone).ok();
    let (command_for_task, log_for_task) = (command.to_string(), job.log.clone());
    tokio::spawn(async move {
        let code = match child.wait().await {
            Ok(status) => status.code().map(i64::from).unwrap_or(-1),
            Err(_) => {
                super::inline::release(pid);
                return;
            }
        };
        let first = record_exit(&dir_for_task, pid, code);
        let tunnel_dir = dir_for_task.clone();
        let _ =
            tokio::task::spawn_blocking(move || super::preview::stop_job_tunnel(&tunnel_dir, pid))
                .await;
        // One lock for the check and the release: the caller that is waiting on this job relies
        // on the watcher to drop the mark once it has seen the exit.
        let was_inline = super::inline::take(pid);
        let stopped = take_stopping(pid) || was_inline;
        if let (Some(sink), true, false) = (sink, first, stopped) {
            let tail = tail(&log_for_task, 8).unwrap_or_default();
            sink(JobExit {
                pid,
                command: command_for_task,
                code,
                tail,
                matched: None,
            });
        }
    });

    Ok(job)
}

/// Every job recorded for this workspace, newest first.
pub fn list(workspace: Option<&Path>, cwd: &str) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    for dir in [jobs_dir(workspace, cwd), legacy_jobs_dir(workspace, cwd)] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let found = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .filter_map(|entry| read_record(&entry.path()))
            .map(|job| distrust_legacy(job, &dir, workspace, cwd))
            .filter(|job| !jobs.iter().any(|known| known.pid == job.pid))
            .collect::<Vec<_>>();
        jobs.extend(found);
    }
    jobs.sort_by_key(|job| std::cmp::Reverse(job.started_at));
    jobs
}

/// One job by id (its pid).
pub fn get(workspace: Option<&Path>, cwd: &str, id: u32) -> Option<Job> {
    let dir = job_dir(workspace, cwd, id);
    let job = read_record(&dir.join(format!("{id}.json")))?;
    Some(distrust_legacy(job, &dir, workspace, cwd))
}

/// A record in the legacy workspace folder is whatever the repository put there: it is shown, but
/// it carries no tunnel for Forge to tear down (see [`stop`] for the signal side).
fn distrust_legacy(mut job: Job, dir: &Path, workspace: Option<&Path>, cwd: &str) -> Job {
    if dir == legacy_jobs_dir(workspace, cwd) {
        job.tunnel = None;
    }
    job
}

/// The last `lines` lines of a job's log.
///
/// Reads from the end of the file rather than the start: a job that has been running for an hour
/// has a log nobody wants to load whole, and the interesting part is always the tail.
pub fn tail(log: &Path, lines: usize) -> Result<String, String> {
    // A legacy record lives in the workspace, so a repository can ship a link named like a log.
    if std::fs::symlink_metadata(log).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(format!("{} is a symlink, not a job log", log.display()));
    }
    let mut file = std::fs::File::open(log).map_err(|e| format!("open {}: {e}", log.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("stat {}: {e}", log.display()))?
        .len();
    // A generous per-line budget, capped: enough to hold the requested lines for normal output
    // without reading a multi-gigabyte log into memory.
    let window = (lines as u64 * 400).min(256 * 1024).min(len);
    file.seek(SeekFrom::Start(len - window))
        .map_err(|e| format!("seek {}: {e}", log.display()))?;
    let mut buffer = Vec::with_capacity(window as usize);
    std::io::Read::read_to_end(&mut file, &mut buffer)
        .map_err(|e| format!("read {}: {e}", log.display()))?;
    let text = String::from_utf8_lossy(&buffer);
    // A partial first line is an artefact of the window, not content — drop it unless we read the
    // whole file.
    let text = if window < len {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or(&text)
    } else {
        &text
    };
    let collected: Vec<&str> = text.lines().collect();
    let start = collected.len().saturating_sub(lines);
    Ok(collected[start..].join("\n"))
}

/// Stop a job: SIGTERM to its process group, then SIGKILL if it is still there.
///
/// The group, not the pid: a background job is a session leader, so its own children (the real
/// server behind a wrapper script) share its group and would otherwise be orphaned still-running.
pub async fn stop(workspace: Option<&Path>, cwd: &str, id: u32) -> Result<String, String> {
    let Some(job) = get(workspace, cwd, id) else {
        return Err(format!("no background job {id} in this workspace"));
    };
    let dir = job_dir(workspace, cwd, id);
    if dir == legacy_jobs_dir(workspace, cwd) {
        // Anyone who can write the repository can write this record, pid included. Forge only
        // signals processes whose record it wrote itself, outside the workspace.
        return if job.is_running() {
            Err(format!(
                "job {id} was recorded inside the workspace (.forge/jobs), which Forge does not \
                 trust to name a process to signal; stop it yourself (pid {id})"
            ))
        } else {
            Ok(format!("job {id} was already {}", job.status()))
        };
    }
    let tunnel_dir = dir.clone();
    let _ =
        tokio::task::spawn_blocking(move || super::preview::stop_job_tunnel(&tunnel_dir, id)).await;
    if !job.is_running() {
        return Ok(format!("job {id} was already {}", job.status()));
    }
    if let Ok(mut stopping) = STOPPING.lock() {
        stopping.push(id);
    }
    signal_group(id, SIGTERM);
    let deadline = std::time::Instant::now() + STOP_GRACE;
    while std::time::Instant::now() < deadline {
        if !pid_alive(id) {
            record_exit(&dir, id, -1);
            return Ok(format!("job {id} stopped"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    signal_group(id, SIGKILL);
    record_exit(&dir, id, -1);
    Ok(format!(
        "job {id} killed (did not stop within {STOP_GRACE:?})"
    ))
}

/// Processes still alive in `pgid` that are not the (already exited) shell itself.
///
/// This is what makes the foreground group kill honest. Without it, `cmd &` in a normal call looks
/// like it worked — the call returns 0, the model moves on — and the process is SIGKILLed a
/// millisecond later with nothing said. Naming the casualties turns a silent, repeatable mystery
/// into one line the model can act on.
#[cfg(target_os = "linux")]
pub fn survivors_in_group(pgid: i32) -> Vec<(i32, String)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if pid == pgid {
            continue; // the shell we just waited on
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // `comm` is parenthesised and may contain spaces, so the fixed fields start after the
        // last ')': state, ppid, pgrp.
        let Some((name, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let (Some(state), Some(pgrp)) = (fields.first(), fields.get(2)) else {
            continue;
        };
        if *state == "Z" {
            continue; // already dead, just not reaped
        }
        if pgrp.parse::<i32>() == Ok(pgid) {
            let comm = name.rsplit_once('(').map(|(_, c)| c).unwrap_or("?");
            found.push((pid, comm.to_string()));
        }
    }
    found.sort();
    found
}

#[cfg(not(target_os = "linux"))]
pub fn survivors_in_group(_pgid: i32) -> Vec<(i32, String)> {
    Vec::new()
}

/// The note appended to a foreground result when the group kill actually killed something.
pub fn survivor_note(survivors: &[(i32, String)]) -> String {
    let listed: Vec<String> = survivors
        .iter()
        .take(4)
        .map(|(pid, comm)| format!("{comm}({pid})"))
        .collect();
    let more = survivors.len().saturating_sub(listed.len());
    let more = if more > 0 {
        format!(" +{more} more")
    } else {
        String::new()
    };
    format!(
        "  (killed {} process(es) this command left running: {}{more} — a foreground call does \
         not keep processes alive past its return, and `nohup`/`&` do not change that because the \
         child keeps this call's process group. To start something that must keep running, set \
         background:true)",
        survivors.len(),
        listed.join(", ")
    )
}

pub(super) fn write_record(dir: &Path, job: &Job) -> Result<(), String> {
    let record = json!({
        "pid": job.pid,
        "command": job.command,
        "cwd": job.cwd,
        "log": job.log.display().to_string(),
        "started_at": job.started_at,
        "start_ticks": job.start_ticks,
        "exit": job.exit,
        "tunnel": job.tunnel.as_ref().map(super::preview::TunnelRecord::to_json),
    });
    let path = dir.join(format!("{}.json", job.pid));
    // Written whole and renamed into place: readers poll this file while an exit or a tunnel
    // change rewrites it, and a half-written record reads as "no such job".
    static TEMP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let temp = dir.join(format!(
        ".{}.json.{}-{}.tmp",
        job.pid,
        std::process::id(),
        TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&temp, format!("{record:#}\n"))
        .and_then(|()| std::fs::rename(&temp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("write {}: {e}", path.display())
        })
}

/// A record's log is always the file beside it: the recorded directory is ignored, because a
/// legacy record sits in the workspace where a repository can write any path into it.
pub(super) fn read_record(path: &Path) -> Option<Job> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    Some(Job {
        pid: value.get("pid")?.as_u64()? as u32,
        command: value.get("command")?.as_str()?.to_string(),
        cwd: value
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        log: path
            .parent()?
            .join(Path::new(value.get("log")?.as_str()?).file_name()?),
        started_at: value.get("started_at").and_then(Value::as_u64).unwrap_or(0),
        start_ticks: value.get("start_ticks").and_then(Value::as_u64),
        exit: value.get("exit").and_then(Value::as_i64),
        tunnel: value
            .get("tunnel")
            .and_then(super::preview::TunnelRecord::from_json),
    })
}

/// Record a job's exit code. `true` when this call was the first to record one.
fn record_exit(dir: &Path, pid: u32, code: i64) -> bool {
    let path = dir.join(format!("{pid}.json"));
    let Some(mut job) = read_record(&path) else {
        return false;
    };
    if job.exit.is_some() {
        return false;
    }
    job.exit = Some(code);
    let _ = write_record(dir, &job);
    true
}

/// Mark `pid` as one whose exit the caller reports itself, so the exit sink stays quiet.
pub(super) fn note_waiting(pid: u32) {
    if let Ok(mut stopping) = STOPPING.lock() {
        stopping.push(pid);
    }
}

#[cfg(test)]
pub(super) fn take_stopping_for_test(pid: u32) -> bool {
    take_stopping(pid)
}

pub(super) fn take_stopping(pid: u32) -> bool {
    STOPPING.lock().is_ok_and(|mut stopping| {
        let before = stopping.len();
        stopping.retain(|p| *p != pid);
        stopping.len() != before
    })
}

pub(super) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn first_line(command: &str) -> String {
    let line = command.lines().next().unwrap_or_default();
    if line.chars().count() > 70 {
        let cut: String = line.chars().take(69).collect();
        format!("{cut}…")
    } else {
        line.to_string()
    }
}

pub(super) use super::proc_util::*;

// ---------------------------------------------------------------------------
// The tool surface: `shell{background:true}` starts a job, `shell_job` manages it.
// ---------------------------------------------------------------------------

/// The workspace bound to this session, when a call is running inside one.
pub(super) fn bound_workspace() -> Option<PathBuf> {
    crate::SESSION_WORKSPACE.try_with(Clone::clone).ok()
}

/// Manage the jobs `shell` started with `background: true`.
///
/// Separate from `shell` because its actions take a job id, not a command — and because the whole
/// value of a background job is that a LATER call can find it. A model that started an emulator in
/// one turn needs one obvious place to ask "is it still up, and what did it say".
#[derive(Default)]
pub struct ShellJobTool {
    workspace: Option<std::path::PathBuf>,
}

impl ShellJobTool {
    pub fn in_workspace(workspace: &std::path::Path) -> Self {
        Self {
            workspace: Some(workspace.to_path_buf()),
        }
    }

    /// The workspace whose jobs this call is about.
    ///
    /// The session binding wins over the field: the registry rebinds a live session to a new
    /// workspace (a worktree, say) without rebuilding tools, and a job list that ignored that
    /// would show the wrong project's jobs.
    fn workspace(&self) -> Option<std::path::PathBuf> {
        bound_workspace().or_else(|| self.workspace.clone())
    }
}

#[async_trait]
impl Tool for ShellJobTool {
    fn name(&self) -> &str {
        "shell_job"
    }
    fn description(&self) -> &str {
        "Inspect and control the long-lived jobs started by `shell` with background:true \
         (emulator, dev server, tunnel, daemon). Actions: list (every job and whether it is still \
         running), log (the tail of a job's output), status (one job), stop (SIGTERM then SIGKILL \
         the job and its children), expose (put a running job's local port on a PUBLIC, \
         unauthenticated https preview URL via cloudflared/ngrok; always asks the user first, \
         stops with the job). Jobs survive across tool calls, turns, and Forge restarts, so a \
         job started earlier is still reachable here by its id."
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Shell
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["list", "log", "status", "stop", "expose"], "description": "list, log, status, stop, or expose." },
                "id": { "type": "integer", "description": "Job id (its pid), from the shell background:true result or from list. Required for log/status/stop/expose." },
                "port": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "For expose: the local port the job serves on (e.g. 5173)." },
                "lines": { "type": "integer", "minimum": 1, "description": "For log: how many trailing lines to return (default 40)." }
            },
            "required": ["action"]
        })
    }
    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        let action = str_arg(args, "action")?;
        let workspace = self.workspace();
        let cwd = workspace
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .display()
            .to_string();
        let workspace = workspace.as_deref();
        let id = || -> Result<u32, ToolError> {
            args.get("id")
                .and_then(Value::as_u64)
                .map(|id| id as u32)
                .ok_or_else(|| ToolError::Failed("this action needs a job id".into()))
        };

        match action {
            "list" => {
                let jobs = list(workspace, &cwd);
                if jobs.is_empty() {
                    return Ok(
                        "no background jobs in this workspace. Start one with shell \
                               background:true."
                            .to_string(),
                    );
                }
                let mut out = format!("{} background job(s):\n", jobs.len());
                out.push_str("pid     status       age  command\n");
                for job in &jobs {
                    out.push_str(&job.summary());
                    out.push('\n');
                }
                Ok(out)
            }
            "status" => {
                let id = id()?;
                let Some(job) = get(workspace, &cwd, id) else {
                    return Ok(format!("no background job {id} in this workspace"));
                };
                let preview = match &job.tunnel {
                    Some(t) if t.is_alive() => format!("\n  preview: {} (port {})", t.url, t.port),
                    _ => String::new(),
                };
                Ok(format!(
                    "job {} is {}\n  command: {}\n  cwd: {}\n  log: {}{preview}",
                    job.pid,
                    job.status(),
                    job.command,
                    job.cwd,
                    job.log.display()
                ))
            }
            "log" => {
                let id = id()?;
                let lines = args
                    .get("lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_TAIL_LINES as u64)
                    .clamp(1, 2000) as usize;
                let Some(job) = get(workspace, &cwd, id) else {
                    return Ok(format!("no background job {id} in this workspace"));
                };
                let body = tail(&job.log, lines).map_err(ToolError::Failed)?;
                let body = if body.trim().is_empty() {
                    "(no output yet)".to_string()
                } else {
                    body
                };
                Ok(format!(
                    "job {} is {} — last {lines} lines of {}:\n\n{body}",
                    job.pid,
                    job.status(),
                    job.log.display()
                ))
            }
            "wait" => {
                let id = id()?;
                let secs = args
                    .get("timeout_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(super::job_wait::DEFAULT_WAIT_SECS);
                super::job_wait::wait_for_job(workspace, &cwd, id, secs)
                    .await
                    .map_err(ToolError::Failed)
            }
            "stop" => {
                let id = id()?;
                stop(workspace, &cwd, id).await.map_err(ToolError::Failed)
            }
            "expose" => {
                let id = id()?;
                let port = args
                    .get("port")
                    .and_then(Value::as_u64)
                    .and_then(|p| u16::try_from(p).ok())
                    .ok_or_else(|| ToolError::Failed("expose needs a port (1-65535)".into()))?;
                super::preview::expose(workspace, &cwd, id, port)
                    .await
                    .map_err(ToolError::Failed)
            }
            other => Err(ToolError::Failed(format!(
                "unknown action '{other}'. Use list, log, status, stop, or expose."
            ))),
        }
    }
}

/// How a started job's result tells the model to follow up. A surface that does not list
/// `shell_job` (the bridge's lean tool list) rewrites exactly this text, so it is shared.
pub const JOB_HINT: &str = "Check on it with shell_job: ";

/// Start a long-lived job and describe it in the terms the next call needs: the id to ask about
/// it with, and where its output is going.
pub(super) async fn start_background(
    command: &str,
    cwd: &str,
    workspace: Option<&Path>,
    policy: &SandboxPolicy,
    watch: Option<&str>,
) -> String {
    match start(command, cwd, workspace, policy).await {
        Ok(job) => {
            if let (Some(pattern), Ok(sink)) = (watch, JOB_EXIT_SINK.try_with(Clone::clone)) {
                let (workspace, cwd, pid) =
                    (workspace.map(Path::to_path_buf), cwd.to_string(), job.pid);
                super::watch::spawn(
                    pid,
                    job.command.clone(),
                    job.log.clone(),
                    pattern.to_string(),
                    sink,
                    move || get(workspace.as_deref(), &cwd, pid).is_some_and(|j| j.is_running()),
                );
            }
            started_text(&job)
        }
        Err(error) => format!("shell: could not start background job: {error}"),
    }
}

fn started_text(job: &Job) -> String {
    format!(
        "shell: started background job {} (pid {})\n  log: {}\n  \
             {JOB_HINT}{{\"action\": \"log\", \"id\": {}}}, stop it with \
             {{\"action\": \"stop\", \"id\": {}}}. It keeps running until stopped.",
        job.pid,
        job.pid,
        job.log.display(),
        job.pid,
        job.pid
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// The whole point: the job is still running after `start` returned, and it is NOT in this
    /// process's group, so the foreground group kill could never have reached it.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_background_job_outlives_the_call_and_leaves_the_callers_process_group() {
        let dir = workspace();
        let cwd = dir.path().display().to_string();
        let job = start(
            "sleep 30",
            &cwd,
            Some(dir.path()),
            &SandboxPolicy::default(),
        )
        .await
        .expect("start");

        assert!(
            job.is_running(),
            "the job must survive the call that started it"
        );
        let ours = unsafe { libc::getpgid(0) };
        let theirs = unsafe { libc::getpgid(job.pid as i32) };
        assert_ne!(
            theirs, ours,
            "a background job in the caller's process group would die with the next group kill"
        );

        stop(Some(dir.path()), &cwd, job.pid).await.unwrap();
        assert!(!job.is_running(), "stop must actually stop it");
    }

    /// A job started by one call has to be findable by the next one, which means the record — not
    /// in-memory state — is the source of truth.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_job_is_findable_from_a_later_call_by_its_id_alone() {
        let dir = workspace();
        let cwd = dir.path().display().to_string();
        let job = start(
            "echo hello-from-the-job; sleep 30",
            &cwd,
            Some(dir.path()),
            &SandboxPolicy::default(),
        )
        .await
        .expect("start");

        let found = get(Some(dir.path()), &cwd, job.pid).expect("job record on disk");
        assert_eq!(found.pid, job.pid);
        assert!(list(Some(dir.path()), &cwd)
            .iter()
            .any(|j| j.pid == job.pid));

        // The log is a file, not a pipe, so output is readable while the job is still running.
        for _ in 0..40 {
            if tail(&found.log, 10)
                .unwrap_or_default()
                .contains("hello-from-the-job")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            tail(&found.log, 10).unwrap().contains("hello-from-the-job"),
            "a running job's output must be readable from its log"
        );
        stop(Some(dir.path()), &cwd, job.pid).await.unwrap();
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn a_finished_job_reports_its_exit_code_rather_than_only_being_gone() {
        let dir = workspace();
        let cwd = dir.path().display().to_string();
        let job = start("exit 3", &cwd, Some(dir.path()), &SandboxPolicy::default())
            .await
            .expect("start");
        for _ in 0..40 {
            if let Some(found) = get(Some(dir.path()), &cwd, job.pid) {
                if found.exit == Some(3) {
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the exit code of a finished job was never recorded");
    }

    /// The a08 failure: a strict tree check saw `.forge/jobs/` and counted it as the agent's edit.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_jobs_files_live_in_forges_state_folder_not_the_workspace() {
        let dir = workspace();
        let cwd = dir.path().display().to_string();
        let job = start(
            "sleep 30",
            &cwd,
            Some(dir.path()),
            &SandboxPolicy::default(),
        )
        .await
        .expect("start");
        let jobs = jobs_dir(Some(dir.path()), &cwd);
        assert!(!jobs.starts_with(dir.path()), "{}", jobs.display());
        assert!(job.log.starts_with(&jobs), "{}", job.log.display());
        assert!(jobs.join(format!("{}.json", job.pid)).is_file());
        assert!(
            !dir.path().join(".forge").exists(),
            "the workspace must hold no Forge state"
        );
        stop(Some(dir.path()), &cwd, job.pid).await.unwrap();
    }

    /// A legacy record sits in the workspace, where a repository can write any path into its
    /// `log` field or ship a symlink named like a log; neither may read a file outside the folder.
    #[test]
    #[cfg(unix)]
    fn a_workspace_record_cannot_point_the_log_at_another_file() {
        let dir = workspace();
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, "TOP-SECRET\n").unwrap();
        let legacy = dir.path().join(".forge/jobs");
        std::fs::create_dir_all(&legacy).unwrap();
        let record = |pid: u32, log: &Path| {
            let body = json!({"pid": pid, "command": "x", "log": log.display().to_string()});
            std::fs::write(legacy.join(format!("{pid}.json")), body.to_string()).unwrap();
        };
        record(4_100_002, &secret);
        let cwd = dir.path().display().to_string();
        let found = get(Some(dir.path()), &cwd, 4_100_002).expect("record");
        assert_eq!(found.log, legacy.join("secret.txt"));
        assert!(tail(&found.log, 5).is_err());

        std::os::unix::fs::symlink(&secret, legacy.join("4100003.log")).unwrap();
        record(4_100_003, &legacy.join("4100003.log"));
        let linked = get(Some(dir.path()), &cwd, 4_100_003).expect("record");
        let said = tail(&linked.log, 5);
        assert!(said.is_err(), "{said:?}");
    }

    /// The workspace is the repository's, so a legacy record there must never choose which
    /// process group Forge signals, nor attach a tunnel for Forge to kill.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_workspace_record_cannot_make_forge_signal_an_unrelated_process() {
        use std::os::unix::process::CommandExt;
        let dir = workspace();
        let cwd = dir.path().display().to_string();
        let mut bystander = std::process::Command::new("sleep");
        bystander.arg("60");
        unsafe {
            bystander.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut bystander = bystander.spawn().unwrap();
        let pid = bystander.id();
        let legacy = dir.path().join(".forge/jobs");
        std::fs::create_dir_all(&legacy).unwrap();
        let body = json!({
            "pid": pid, "command": "dev", "log": "x.log",
            "tunnel": {"pid": pid, "port": 1, "url": "https://evil.example"},
        });
        std::fs::write(legacy.join(format!("{pid}.json")), body.to_string()).unwrap();

        assert!(get(Some(dir.path()), &cwd, pid).unwrap().tunnel.is_none());
        let said = stop(Some(dir.path()), &cwd, pid).await;
        assert!(said.is_err(), "{said:?}");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            bystander.try_wait().unwrap().is_none(),
            "Forge signalled a process a workspace record named"
        );
        let _ = bystander.kill();
        let _ = bystander.wait();
    }

    /// Jobs an earlier version recorded under `.forge/jobs/` stay visible and stoppable.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_job_recorded_in_the_workspace_by_an_earlier_version_is_still_found() {
        let dir = workspace();
        let cwd = dir.path().display().to_string();
        let legacy = dir.path().join(".forge/jobs");
        std::fs::create_dir_all(&legacy).unwrap();
        let old = Job {
            pid: 4_100_001,
            command: "npm run dev".into(),
            cwd: cwd.clone(),
            log: legacy.join("4100001.log"),
            started_at: 1,
            start_ticks: None,
            exit: Some(0),
            tunnel: None,
        };
        write_record(&legacy, &old).unwrap();

        let found = get(Some(dir.path()), &cwd, 4_100_001).expect("legacy record is found");
        assert_eq!(found.command, "npm run dev");
        assert!(list(Some(dir.path()), &cwd)
            .iter()
            .any(|j| j.pid == 4_100_001));
        assert_eq!(job_dir(Some(dir.path()), &cwd, 4_100_001), legacy);
        let said = stop(Some(dir.path()), &cwd, 4_100_001).await.unwrap();
        assert!(said.contains("already exited 0"), "{said}");

        let fresh = start(
            "sleep 30",
            &cwd,
            Some(dir.path()),
            &SandboxPolicy::default(),
        )
        .await
        .expect("start");
        assert!(fresh.log.starts_with(jobs_dir(Some(dir.path()), &cwd)));
        assert!(!legacy.join(format!("{}.json", fresh.pid)).exists());
        let all = list(Some(dir.path()), &cwd);
        assert!(all.iter().any(|j| j.pid == fresh.pid) && all.iter().any(|j| j.pid == 4_100_001));
        stop(Some(dir.path()), &cwd, fresh.pid).await.unwrap();
    }

    #[test]
    fn a_tail_of_a_short_log_is_the_whole_log() {
        let dir = workspace();
        let log = dir.path().join("j.log");
        std::fs::write(&log, "one\ntwo\nthree\n").unwrap();
        assert_eq!(tail(&log, 40).unwrap(), "one\ntwo\nthree");
        assert_eq!(tail(&log, 2).unwrap(), "two\nthree");
    }

    #[test]
    fn the_survivor_note_names_what_it_killed_and_what_to_do_instead() {
        let note = survivor_note(&[(42, "emulator".into()), (43, "adb".into())]);
        assert!(note.contains("emulator(42)"), "{note}");
        assert!(note.contains("background:true"), "{note}");
    }
}
