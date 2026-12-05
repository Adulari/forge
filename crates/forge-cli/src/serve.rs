//! `forge serve` — the headless multi-session daemon (docs/features/remote-control.md).
//!
//! One long-lived process hosts N concurrent sessions, each driven by a headless
//! [`SessionDriver`](crate::cli::commands::run) task, all reachable from the SAME control page
//! the in-chat `/remote` serves — at a **stable origin**: a configured port (`[remote] port`,
//! default 7420) plus a daemon token persisted (0600) in the config dir. Stable origin ⇒ the
//! PWA's `scope`/`start_url` never change, so installing it to a phone home screen survives
//! forever — across daemon restarts, session ends, everything. Sessions keep running with zero
//! clients attached and are addressed with `?session=<id>` on the WS and history routes.
//!
//! Routes (all under `/<daemon-token>/`, wrong token = 404):
//! - `GET  /`                         control page (session list + the live session UI)
//! - `GET  /app.js|styles.css|manifest.webmanifest|sw.js|icon.svg`  PWA assets
//! - `WS   /ws?session=<id>&rev=<n>`  per-session stream with replay-from-rev
//! - `WS   /ws/fleet`                 low-bandwidth invalidation stream for fleet clients
//! - `GET  /api/sessions`             running sessions (id, title, cwd, busy, cost, activity)
//! - `GET  /api/sessions/past?limit=&before=`  persisted sessions NOT currently running — the
//!   resurrection browser's data; `resume` one with `POST /api/sessions {resume:<id>}`
//! - `POST /api/sessions`             create ({cwd, worktree, title?, model?, resume?, mode?,
//!   prompt?}) — `prompt` runs the first turn immediately (ignored on `resume`)
//!   — `mode` uses the same values as `forge run --mode`: `default`, `accept-edits`, `bypass`,
//!   or `plan`; omitted leaves the configured default unchanged
//! - `POST /api/sessions/{id}/mode`    change a live session's permission mode
//! - `GET  /api/projects`             daemon default + recent project directories + browse roots
//! - `GET  /api/projects/browse?path=` allowlisted server-side directory browser
//! - `POST /api/sessions/{id}/interrupt` end the CURRENT turn; the session stays live and idle
//! - `POST /api/sessions/{id}/archive` stop + hide a session (history kept; worktree kept)
//! - `POST /api/sessions/{id}/merge`   stop, snapshot the worktree, and merge its branch back
//!   into the base repo (3-way patch; conflicts are reported, never auto-resolved)
//! - `POST /api/sessions/{id}/discard` stop and drop the worktree + branch WITHOUT merging
//! - `GET  /api/sessions/{id}/diff`    a forked session's worktree vs its fork point (read-only —
//!   the same merge-base machinery `merge` uses, but nothing is committed); see [`crate::serve_git`]
//! - `POST /api/dispatch`, `GET /api/dispatches[/{id}]`, `POST /api/dispatches/{id}/proposal|
//!   approve|revise|cancel`  plan and dispatch ([`crate::serve_dispatch`])
//! - `GET  /api/history?session=<id>&before=<seq>&limit=<n>`  scrollback pagination (also `q`, `role`, `around`, `integrity`)
//! - `GET  /api/changelog?limit=<n>`  parsed "What's New" releases from the compiled-in CHANGELOG
//! - `GET|POST /api/git/*`            the git review dock ([`crate::serve_git`]): status, per-file
//!   diff, stage/unstage, commit — always inside the addressed session's own repository
//! - `GET|PUT /api/workspace/*`       session-scoped file tree, search, text reads, and
//!   conflict-safe edits ([`crate::serve_workspace`])
//! - `GET|PUT|POST /api/notes[/todos...]`  per-project scratchpad and to-dos ([`crate::serve_notes`])
//! - `GET|POST /api/schedules[/{id}/pause|resume|delete]`  the real `forge schedule` registry
//!   ([`crate::serve_schedules`]) — store rows plus the same OS timers the CLI installs
//! - `WS   /ws/terminal?session=<id>` a PTY-backed shell in the session's directory
//!   ([`crate::serve_terminal`]); no privilege beyond the daemon token that already grants it
//! - `PATCH /api/mcp`                 enable/disable a configured MCP server in the same
//!   `mcp.toml` the CLI writes
//! - `GET|POST|PATCH|DELETE /api/providers/*`  Direct-only provider keys, OAuth accounts, custom
//!   endpoints, Azure, and enable/disable state; never exposed through Forge Anywhere
//! - `GET  /api/push/key`             the VAPID public key (`applicationServerKey`)
//! - `POST /api/push/subscribe`       store a Web Push subscription (dedupe by endpoint)
//! - `POST /api/push/unsubscribe`     remove one
//! - `POST /api/answer`               approve/deny a pending permission prompt over plain HTTP —
//!   the service worker calls this from a notification action (no page needed); the `seq` is
//!   validated exactly like the WS path (stale ⇒ 409, and the driver re-validates on receipt)
//! - `POST /api/voice/transcribe`     local whisper.cpp speech-to-text (voice.md, V1): multipart
//!   audio (wav/m4a/aac/mp4) + optional `?language=` -> `{"text": "..."}`. Session-independent —
//!   the model downloads into `{data_dir}/models/whisper/` on first use and is cached in memory.
//!
//! Exposure mirrors `/remote`: `--lan` (default) binds 0.0.0.0 with self-signed HTTPS, `--local`
//! binds loopback plain HTTP, `--tunnel` binds loopback and opens a cloudflared/ngrok tunnel —
//! by default an ephemeral quick tunnel (new random URL every launch); set `[remote] tunnel_name`
//! (cloudflared named tunnel) or `tunnel_hostname` alone (ngrok reserved domain) for a stable URL
//! across restarts (see [`remote::resolve_tunnel_kind`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path as AxumPath, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::Router;

use crate::cli::commands::run::{spawn_session_driver, DriverSpec, SessionDriverHandle};
use crate::remote;

/// Fleet rows may change on every streaming snapshot, but clients only need human-scale refreshes.
const FLEET_INVALIDATION_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// How long an archive waits for the driver task to wind down before letting go.
pub(crate) const ARCHIVE_JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const DAEMON_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Time for the close frames to leave their sockets before the process exits.
const GOING_AWAY_FLUSH: std::time::Duration = std::time::Duration::from_millis(300);
const MAX_SESSION_SEARCH_QUERY_CHARS: usize = 256;
const MAX_SESSION_SEARCH_RESULTS: usize = 100;
const MAX_SESSION_TITLE_CHARS: usize = 120;

/// The persisted daemon token's file name inside the forge config dir.
const TOKEN_FILE: &str = "serve-token";

/// The discovery state file's name inside the forge config dir — see [`ServeState`].
const STATE_FILE: &str = "serve-state.json";

/// Read (or mint) the persisted daemon token. Unlike `/remote`'s per-session ephemeral token,
/// this one is generated ONCE and reused forever so the PWA origin stays stable; `rotate`
/// regenerates it (invalidating every installed PWA/link — deliberate, for revocation).
/// The file is created 0600 (owner-only) — it is the sole authentication for the daemon.
pub(crate) fn daemon_token(rotate: bool) -> Result<String> {
    let dir = forge_config::config_dir().context("no config directory on this platform")?;
    daemon_token_at(&dir.join(TOKEN_FILE), rotate)
}

/// Read the persisted daemon token without creating or replacing it.
///
/// Diagnostics must not rotate authentication credentials as a side effect of probing a live
/// daemon. `daemon_token(false)` repairs a missing or malformed file, which is correct when
/// starting the service but surprising (and disruptive to existing clients) from `forge doctor`.
pub(crate) fn read_daemon_token() -> Result<String> {
    let dir = forge_config::config_dir().context("no config directory on this platform")?;
    read_daemon_token_at(&dir.join(TOKEN_FILE))
}

fn read_daemon_token_at(path: &std::path::Path) -> Result<String> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading daemon token {}", path.display()))?;
    let token = text.trim();
    if !(16..=64).contains(&token.len()) || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        anyhow::bail!("daemon token is malformed");
    }
    Ok(token.to_string())
}

/// [`daemon_token`] against an explicit path (unit-testable without touching the real config).
pub(crate) fn daemon_token_at(path: &std::path::Path, rotate: bool) -> Result<String> {
    if !rotate {
        if let Ok(existing) = std::fs::read_to_string(path) {
            let t = existing.trim();
            if (16..=64).contains(&t.len()) && t.chars().all(|c| c.is_ascii_hexdigit()) {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                        .with_context(|| format!("securing {}", path.display()))?;
                }
                return Ok(t.to_string());
            }
        }
    }
    // 128 bits from the OS CSPRNG: this token is long-lived and may guard an internet-reachable
    // (`--anywhere`) control channel, so it gets twice the entropy of the ephemeral one.
    let token = format!(
        "{:016x}{:016x}",
        rand::random::<u64>(),
        rand::random::<u64>()
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating token directory {}", parent.display()))?;
    }
    // Created 0600, never world-readable for even a moment on a shared host.
    crate::serve_pairing::write_private(path, token.as_bytes())?;
    Ok(token)
}

/// Snapshot of a live `forge serve` daemon, written to `<config_dir>/serve-state.json` right
/// after a successful bind so a client that can't run a shell/fs plugin (namely the Tauri
/// desktop app — no such plugin is granted, see `mobile/src-tauri/capabilities/default.json`)
/// can still auto-detect a running daemon and offer to connect instead of asking for a pasted
/// URL. Advisory only: a reader MUST check `pid` is still alive before trusting the file — it
/// is removed on a graceful Ctrl-C shutdown, but a crash or `kill -9` leaves it stale on disk.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
pub(crate) struct ServeState {
    pub(crate) pid: u32,
    pub(crate) port: u16,
    /// `"local"` (loopback, plain HTTP), `"lan"` (0.0.0.0, self-signed HTTPS — a WebView-based
    /// client can't trust this cert, so auto-connect must not attempt it), or `"anywhere"`
    /// (loopback + public tunnel, real TLS).
    pub(crate) exposure: String,
    /// The full connect URL — the same string `forge serve` prints, ready to hand to a client.
    pub(crate) base_url: String,
    pub(crate) token: String,
    pub(crate) started_at: u64,
    /// The session store this daemon owns. Absent in files written by older daemons, which always
    /// used the default store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) store_path: Option<String>,
}

impl ServeState {
    /// Pure serialization — unit-testable without touching a filesystem.
    fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("ServeState fields are all serializable")
    }

    pub(crate) fn process_is_alive(&self) -> bool {
        process_is_alive(self.pid)
    }
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    // Signal zero performs permission/liveness validation without delivering a signal.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
    true
}

/// [`write_state`] against an explicit path (unit-testable without touching the real config).
fn write_state_at(path: &std::path::Path, state: &ServeState) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating state directory {}", parent.display()))?;
    }
    // A reconnecting desktop/mobile client may read this while a daemon is restarting.  Write and
    // fsync a sibling before rename so it can observe either the complete old state or complete new
    // state, never a truncated JSON token/URL halfway through an overwrite.
    let temp = path.with_extension(format!(
        "tmp-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    {
        use std::io::Write;
        let mut file =
            std::fs::File::create(&temp).with_context(|| format!("writing {}", temp.display()))?;
        file.write_all(state.to_json().as_bytes())
            .with_context(|| format!("writing {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("syncing {}", temp.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("securing {}", temp.display()))?;
    }
    std::fs::rename(&temp, path).with_context(|| format!("publishing {}", path.display()))?;
    Ok(())
}

/// Write [`ServeState`] to `<config_dir>/serve-state.json`. Best-effort from the caller's
/// perspective — a failure here must never take the daemon down, it just means desktop
/// auto-detect won't find this instance.
pub(crate) fn write_state(state: &ServeState) -> Result<()> {
    let dir = forge_config::config_dir().context("no config directory on this platform")?;
    write_state_at(&dir.join(STATE_FILE), state)
}

/// Read the advisory discovery record used by local CLI commands. Callers must still probe the
/// authenticated daemon endpoint because a crash can leave this file behind.
pub(crate) fn read_state() -> Result<Option<ServeState>> {
    let dir = forge_config::config_dir().context("no config directory on this platform")?;
    let path = dir.join(STATE_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .with_context(|| format!("parsing {}", path.display()))
        .map(Some)
}

/// Remove the state file on graceful shutdown, so a dead daemon never LOOKS live to a reader
/// that only checks file existence. The pid-liveness check on the reader side (Tauri's
/// `detect_forge_serve`) is the belt to this suspenders — this just avoids leaving stale
/// advisory data behind after a clean exit.
fn remove_state_at(path: &std::path::Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("removing daemon state {}", path.display()))
        }
    }
}

fn remove_state() -> Result<()> {
    let Some(dir) = forge_config::config_dir() else {
        return Ok(());
    };
    remove_state_at(&dir.join(STATE_FILE))
}

/// The daemon's session registry: id → running driver handle. Mirrors `mcp_serve`'s
/// LocalSessionManager pattern (one task per session, addressed by id).
pub(crate) struct SessionRegistry {
    sessions: Arc<tokio::sync::Mutex<std::collections::HashMap<String, Arc<SessionDriverHandle>>>>,
    fleet_tx: tokio::sync::watch::Sender<u64>,
    draining: std::sync::atomic::AtomicBool,
    pub(crate) signals: crate::serve_fleet_ws::HostSignals,
    /// Other machines, while Forge Anywhere is on (`crate::fleet_peers`).
    pub(crate) remote_hosts: std::sync::RwLock<Option<Arc<dyn crate::fleet_peers::RemoteHosts>>>,
    /// Where a goal relay asks the daemon to bring up its successor session
    /// (`crate::serve_relay`); unset outside `forge serve`.
    relay_tx: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<String>>,
}

impl SessionRegistry {
    pub(crate) fn new() -> Self {
        Self {
            sessions: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
            fleet_tx: tokio::sync::watch::channel(0).0,
            draining: std::sync::atomic::AtomicBool::new(false),
            signals: crate::serve_fleet_ws::HostSignals::new(),
            remote_hosts: std::sync::RwLock::new(None),
            relay_tx: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn set_relay_launcher(&self, tx: tokio::sync::mpsc::UnboundedSender<String>) {
        let _ = self.relay_tx.set(tx);
    }

    /// Ask the daemon to host `session_id`, a fresh worker a goal was just handed to. False when
    /// no daemon is listening (a test, a bare driver).
    pub(crate) fn launch_relay(&self, session_id: String) -> bool {
        self.relay_tx
            .get()
            .is_some_and(|tx| tx.send(session_id).is_ok())
    }

    pub(crate) fn notify_fleet(&self) {
        let next = self.fleet_tx.borrow().wrapping_add(1);
        self.fleet_tx.send_replace(next);
    }

    pub(crate) fn subscribe_fleet(&self) -> tokio::sync::watch::Receiver<u64> {
        self.fleet_tx.subscribe()
    }

    fn begin_draining(&self) {
        self.draining
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn is_draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Register a driver handle in the live fleet, then flush any fleet messages that were
    /// persisted for it while it wasn't live (a new arrival before this session existed, or a
    /// backlog that survived a daemon restart — see [`deliver_pending_fleet_messages`]).
    pub(crate) async fn insert(
        &self,
        handle: SessionDriverHandle,
        store: &forge_store::Store,
    ) -> Arc<SessionDriverHandle> {
        let handle = Arc::new(handle);
        let mut snapshot_rx = handle.snapshot_rx.clone();
        let fleet_tx = self.fleet_tx.clone();
        tokio::spawn(async move {
            let mut next_allowed = tokio::time::Instant::now();
            let mut was_waiting = false;
            while snapshot_rx.changed().await.is_ok() {
                // Snapshot frames can change every ~30 ms while text streams. Coalesce bursts
                // once here for every fleet adapter instead of making each client defend itself.
                let waiting = {
                    let snapshot = snapshot_rx.borrow_and_update();
                    snapshot.snapshot.permission_prompt.is_some()
                        || snapshot.snapshot.question.is_some()
                };
                if attention_became_required(was_waiting, waiting) {
                    tokio::spawn(crate::anywhere::notify_attention_required());
                }
                was_waiting = waiting;
                tokio::time::sleep_until(next_allowed).await;
                let next = fleet_tx.borrow().wrapping_add(1);
                fleet_tx.send_replace(next);
                next_allowed = tokio::time::Instant::now() + FLEET_INVALIDATION_MIN_INTERVAL;
            }
        });
        let sessions = self.sessions.clone();
        let fleet_tx = self.fleet_tx.clone();
        let retained = handle.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                if retained.is_finished() {
                    let removed = {
                        let mut sessions = sessions.lock().await;
                        if sessions
                            .get(&retained.session_id)
                            .is_some_and(|current| Arc::ptr_eq(current, &retained))
                        {
                            sessions.remove(&retained.session_id)
                        } else {
                            None
                        }
                    };
                    if removed.is_some() {
                        let next = fleet_tx.borrow().wrapping_add(1);
                        fleet_tx.send_replace(next);
                    }
                    break;
                }
            }
        });
        self.sessions
            .lock()
            .await
            .insert(handle.session_id.clone(), handle.clone());
        self.notify_fleet();
        deliver_pending_fleet_messages(store, self, &handle.session_id).await;
        handle
    }

    pub(crate) async fn get(&self, id: &str) -> Option<Arc<SessionDriverHandle>> {
        self.sessions.lock().await.get(id).cloned()
    }

    pub(crate) async fn remove(&self, id: &str) -> Option<Arc<SessionDriverHandle>> {
        let removed = self.sessions.lock().await.remove(id);
        if removed.is_some() {
            self.notify_fleet();
        }
        removed
    }

    pub(crate) async fn all(&self) -> Vec<Arc<SessionDriverHandle>> {
        self.sessions.lock().await.values().cloned().collect()
    }
}

fn attention_became_required(was_waiting: bool, is_waiting: bool) -> bool {
    !was_waiting && is_waiting
}

/// Deliver every not-yet-delivered [`forge_store::FleetMessage`] queued for `target_id` into its
/// live driver's input queue, now that it has one — a fresh `POST .../message` arriving while the
/// target is live, or a session that just (re)joined the registry (create/fork/merge-respawn/
/// resurrect — [`SessionRegistry::insert`] calls this unconditionally). A no-op when the target
/// still has no live handle: the row stays pending and is drained the next time this runs for it.
/// Best-effort throughout — an individual send failure leaves that one row pending for the next
/// call rather than losing it, and never fails the caller. A successful input send whose durable
/// acknowledgement fails is also left pending, but emits a warning so operators can distinguish
/// a retryable persistence problem from a quiet successful delivery.
pub(crate) async fn deliver_pending_fleet_messages(
    store: &forge_store::Store,
    registry: &SessionRegistry,
    target_id: &str,
) {
    let Ok(pending) = store.pending_fleet_messages_for(target_id) else {
        return;
    };
    if pending.is_empty() {
        return;
    }
    let Some(handle) = registry.get(target_id).await else {
        return;
    };
    for msg in pending {
        let text = crate::fleet_peers::delivered_text(store, &msg);
        let input = if msg.mode == "steer" {
            remote::RemoteInput::Steer { text }
        } else {
            remote::RemoteInput::FollowUp { text }
        };
        if handle.input_tx.send(input).await.is_ok() {
            match store.mark_fleet_message_delivered(&msg.id, jiff::Timestamp::now().as_second()) {
                Ok(true) => {}
                Ok(false) => tracing::warn!(
                    message_id = %msg.id,
                    target_session_id = %target_id,
                    "fleet message was sent but its durable delivery marker was missing; it will be retried"
                ),
                Err(error) => tracing::warn!(
                    message_id = %msg.id,
                    target_session_id = %target_id,
                    %error,
                    "fleet message was sent but its durable delivery marker could not be written; it will be retried"
                ),
            }
        }
    }
}

/// Shared HTTP state for the daemon router.
pub(crate) struct DaemonState {
    pub(crate) registry: Arc<SessionRegistry>,
    pub(crate) terminals: Arc<crate::serve_terminal::TerminalRegistry>,
    pub(crate) store: Arc<forge_store::Store>,
    /// `/ <token>` — injected into the page/manifest like the single-session server does.
    pub(crate) base: String,
    /// Sessions created from the page inherit this (testing: `forge serve --mock`).
    pub(crate) mock: bool,
    /// The daemon process's cwd — the default for new sessions.
    pub(crate) default_cwd: String,
    /// Canonical directories the remote project browser may enumerate. The create-session API
    /// still accepts any explicit directory because possession of the daemon token already grants
    /// full agent control; this list limits passive filesystem disclosure through browsing.
    pub(crate) project_roots: Vec<PathBuf>,
    /// The Web Push sender (`None` when the VAPID key couldn't be loaded/minted — the push
    /// routes then answer 503 and everything else works normally).
    pub(crate) push: Option<Arc<crate::push::PushNotifier>>,
    /// The native iOS (APNs) sender (`None` when `FORGE_APNS_TEAM_ID`/`_KEY_ID`/`_KEY_PATH`
    /// aren't all set — same graceful-absence contract as `push`).
    pub(crate) apns: Option<Arc<crate::apns::ApnsNotifier>>,
    /// Local whisper.cpp speech-to-text (`POST /api/voice/transcribe`) — caches the loaded model
    /// across requests.
    pub(crate) voice: crate::voice::VoiceState,
    /// Wakes the one-shot managed connector supervisor after `forge anywhere enable` updates an
    /// already-running daemon. Repeated notifications are harmless.
    pub(crate) anywhere_enable: tokio::sync::watch::Sender<bool>,
}

/// One row of `GET /api/sessions` — the fleet dashboard's data. `waiting` is the killer signal
/// (a permission prompt or question is blocking the turn until a human decides); the list is
/// served with waiting sessions FIRST so the dashboard surfaces them without client-side logic.
///
/// Two independent flags describe a session this daemon does not host. `terminal` says WHERE it
/// runs — a plain `forge` chat process that published its presence into the shared store (see
/// `forge_store::Store::local_live_sessions`) — and is what gates the lifecycle actions
/// (archive/merge/discard) that stop a driver this daemon does not have. `read_only` says whether
/// it can be DRIVEN at all: false once that terminal publishes a control channel for the daemon to
/// proxy into (`serve_local_control`), true when it publishes none — an older binary, or
/// `[remote] interactive_local_sessions = false` — in which case remote clients must never offer
/// an input box, and the WS route refuses one server-side regardless of what a client tries
/// (defense in depth, see `reject_ws_if_local_read_only`).
///
/// Both are additive: absent/false on anything serialized before they existed, so an older client
/// that knows neither key behaves exactly as it did.
#[derive(serde::Serialize)]
struct SessionRow {
    id: String,
    title: String,
    cwd: String,
    worktree: Option<String>,
    busy: bool,
    /// A permission prompt or question is pending — the session is blocked on a human. Always
    /// `false` for a `read_only` row: local presence doesn't publish that state (see the struct
    /// doc comment), and a remote client couldn't act on it anyway.
    waiting: bool,
    /// How this session's most recent turn ended: `"success"` or `"failed"`. `None` until a turn
    /// has finished,
    /// and always `None` for a `read_only` row (local presence publishes no turn outcome).
    /// Additive, so an older client simply never reads it.
    ///
    /// Without this, `busy: false` was this endpoint's ENTIRE statement about a finished session:
    /// a session that did the work and one that burned a turn producing nothing looked identical
    /// to the phone and to any orchestrator polling the fleet.
    last_turn_outcome: Option<String>,
    /// The precise stop reason behind `last_turn_outcome` — see [`forge_types::StopReason`].
    last_stop_reason: Option<String>,
    /// Set while the session's turn waits out a provider outage: which provider, since when.
    /// Additive; absent otherwise, so an older client never reads it.
    #[serde(skip_serializing_if = "Option::is_none")]
    outage: Option<crate::remote::SnapOutage>,
    cost_usd: f64,
    /// Context-window fill (v7 fleet fields), same numbers the statusline gauge shows.
    context_tokens: u64,
    context_limit: Option<u32>,
    model: String,
    permission_mode: Option<String>,
    created_at: i64,
    last_activity: i64,
    /// `true` when this session has no remote input path at all. See the struct doc comment.
    #[serde(default)]
    read_only: bool,
    /// `true` for a session running in a terminal rather than hosted by this daemon — drivable or
    /// not. See the struct doc comment.
    #[serde(default)]
    terminal: bool,
    /// `dispatch_id` / `dispatch_role` / `dispatch_index` (additive; null outside a dispatch).
    #[serde(flatten)]
    dispatch: crate::serve_dispatch::SessionDispatchFields,
    /// `provider` / `parent_id` / `diff_added` / `diff_removed` / `branch` (additive).
    #[serde(flatten)]
    meta: serve_session_meta::SessionMetaFields,
}

/// Fleet ordering: waiting-on-decision first (they need a human NOW), then busy, then idle —
/// daemon-hosted sessions always sort ahead of `terminal` ones so the two groups stay
/// visually separated instead of interleaving by recency. Created-at (not last-activity) as the
/// tiebreak keeps the list stable while sessions stream; the id breaks created-at ties (second
/// granularity) so rows created in the same second don't shuffle between polls with the registry
/// map's iteration order.
fn sort_session_rows(rows: &mut [SessionRow]) {
    rows.sort_by(|a, b| {
        a.terminal
            .cmp(&b.terminal)
            .then(b.waiting.cmp(&a.waiting))
            .then(b.outage.is_some().cmp(&a.outage.is_some()))
            .then(b.busy.cmp(&a.busy))
            .then(b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Body of `POST /api/sessions`.
#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateSessionReq {
    /// Working directory; defaults to the daemon's cwd.
    pub(crate) cwd: Option<String>,
    /// Run the session in an isolated git worktree branched from HEAD of `cwd`.
    #[serde(default)]
    pub(crate) worktree: bool,
    /// Name for the new worktree and its branch; random when absent. Implies `worktree`.
    #[serde(default)]
    pub(crate) branch: Option<String>,
    /// Optional display title.
    pub(crate) title: Option<String>,
    /// Optional model pin.
    pub(crate) model: Option<String>,
    /// Permission mode, using the same canonical vocabulary as `forge run --mode`.
    #[serde(alias = "permission_mode")]
    pub(crate) mode: Option<String>,
    /// Resume an existing session id instead of starting fresh.
    pub(crate) resume: Option<String>,
    /// Start the session directly in this temper/permission-mode instead of the default,
    /// avoiding a follow-up SHIFT+TAB/`/mode` round trip. Case-insensitive; accepts the same
    /// names the `/mode` picker shows (`Read-only`, `Ask`, `Auto-edit`, `Full`) — see
    /// [`forge_types::PermissionMode::from_label`]. An unrecognized value is a `400`, never a
    /// silent fallback to the default temper.
    pub(crate) temper: Option<String>,
    /// Run the new session's first turn with this text, exactly as if it had been sent over the
    /// WebSocket right after creation — added so a client never has to win a race between "the
    /// session socket reaches `open`" and "the screen is still mounted" just to deliver the very
    /// first prompt (mobile's task composer hit this: the socket-flush path silently dropped the
    /// prompt when the WS never opened in time). Ignored (not an error) on a `resume`: resuming
    /// restores the session's own history rather than starting a new turn on the caller's behalf.
    /// Blank/whitespace-only is treated as absent.
    #[serde(default)]
    pub(crate) prompt: Option<String>,
    /// Wire the session as a dispatch coordinator. Never read from the request body: only
    /// `POST /api/dispatch` sets it, and `deny_unknown_fields` still rejects the key.
    #[serde(skip)]
    pub(crate) dispatch_coordinator: bool,
    /// Start the session as a dispatched worker. Never read from the request body: only the
    /// dispatch scheduler sets it. See [`DriverSpec::dispatch_worker`].
    #[serde(skip)]
    pub(crate) dispatch_worker: bool,
    #[serde(default)]
    pub(crate) mcp_off: Vec<String>,
    /// Reasoning effort for the new session (`low` .. `max`), applied before the first prompt.
    #[serde(default)]
    pub(crate) effort: Option<String>,
}

pub(crate) async fn serve_cmd(
    local: bool,
    anywhere: bool,
    port: Option<u16>,
    rotate_token: bool,
    mock: bool,
    tailscale: bool,
) -> Result<()> {
    // A present but malformed config must stop startup with its parse context. Falling back to
    // defaults here silently changes the daemon's port, project roots, and feature switches while
    // leaving the service looking healthy to watchdogs and clients.
    let config = forge_config::load().context("loading Forge configuration")?;
    let port = port.unwrap_or_else(|| config.remote.serve_port());
    // A second daemon on this config dir stops here, before it touches the token or the store.
    let _host_lock = crate::host_lock::acquire_for_config()?;
    let token = daemon_token(rotate_token)?;
    crate::serve_access::init_from_config(&config);
    if rotate_token {
        println!("⚒ daemon token rotated — previously installed PWAs/links are now invalid");
    }

    crate::preview::reap_at_daemon_start(&config);

    // Bound before the store opens: if the store will not open, this port serves the recovery
    // surface (`serve_recovery`) instead of the daemon simply being gone.
    let (listener, addr) = crate::serve_recovery::bind(local || anywhere, port)?;

    let cert_host = (!(local || anywhere))
        .then(|| remote::lan_display_host(config.remote.host.as_deref(), addr));
    let lan_cert = crate::serve_pairing::lan_cert(cert_host.as_deref())?;
    let store = Arc::new(
        crate::serve_recovery::open_store_or_recover(&listener, &format!("/{token}"), cert_host)
            .await?,
    );
    crate::serve_push_owners::spawn_sweeper(store.clone());
    let registry = Arc::new(SessionRegistry::new());
    // Other machines for session messaging; answers nothing while Forge Anywhere is off.
    registry.set_remote_hosts(Some(Arc::new(crate::anywhere::peers::AnywhereHosts)));
    let default_cwd = std::env::current_dir()
        .and_then(|cwd| cwd.canonicalize())
        .context("resolving daemon workspace cwd")?
        .display()
        .to_string();
    let project_roots =
        resolve_project_roots(Path::new(&default_cwd), &config.remote.project_roots);
    let base = format!("/{token}");
    // Web Push: best-effort. A missing/broken VAPID key disables push (503 on its routes) but
    // must never take the daemon down with it.
    let push = match crate::push::PushNotifier::new(store.clone()) {
        Ok(p) => Some(Arc::new(p)),
        Err(e) => {
            eprintln!("⚠ web push disabled — VAPID key unavailable: {e}");
            None
        }
    };
    // Native push (ADR-0012): bring-your-own Apple key always wins when set — fully local, no
    // relay involvement. Otherwise default to the hosted relay (zero setup, works out of the
    // box) unless the operator opts out entirely. Same graceful-absence contract as Web Push
    // above: never blocks daemon startup. Precedence logic lives in
    // `apns::choose_apns_backend` so it has its own unit test.
    let apns = match crate::apns::choose_apns_backend() {
        crate::apns::ApnsChoice::Direct(config) => {
            match crate::apns::ApnsNotifier::new_direct(store.clone(), config) {
                Ok(n) => Some(Arc::new(n)),
                Err(e) => {
                    eprintln!("⚠ native push disabled — APNs key invalid: {e}");
                    None
                }
            }
        }
        crate::apns::ApnsChoice::Relay {
            base_url,
            relay_token,
        } => {
            match crate::apns::ApnsNotifier::new_relay(store.clone(), base_url.clone(), relay_token)
            {
                Ok(n) => {
                    println!(
                    "⚒ native push via hosted relay ({base_url}) — bring your own key with \
                     FORGE_APNS_TEAM_ID/_KEY_ID/_KEY_PATH, or opt out with FORGE_APNS_DISABLE_RELAY=1"
                );
                    Some(Arc::new(n))
                }
                Err(e) => {
                    eprintln!("⚠ native push disabled — relay unavailable: {e}");
                    None
                }
            }
        }
        crate::apns::ApnsChoice::Disabled => None,
    };
    let (anywhere_enable, anywhere_rx) = tokio::sync::watch::channel(config.anywhere.enabled);
    let state = Arc::new(DaemonState {
        registry: registry.clone(),
        terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
        store,
        base: base.clone(),
        mock,
        default_cwd,
        project_roots,
        push,
        apns,
        voice: crate::voice::VoiceState::new(),
        anywhere_enable,
    });
    crate::push_tool::install_daemon_sink(crate::push_tool::channels_for(&state, true));
    crate::serve_control::install(&state);
    crate::power::start(registry.clone());
    crate::host_pressure::start(state.clone());
    crate::host_caps::install_helper_limit();
    let app = daemon_router(state.clone());

    // Restore the fleet this daemon was hosting when it last stopped. Without this a restart comes
    // back with `GET /api/sessions` returning `[]`: sessions persist in the store, but nothing puts
    // them back in the registry, so a mid-task session is invisible to every connected client until
    // someone issues an explicit resume by hand. Replays the ordinary create-with-resume route
    // rather than duplicating its spawn logic, so resurrected sessions are built exactly like
    // requested ones — including the model and effort pins restored from the session row.
    // Dispatch supervision starts once the fleet is back, so a worker that is still being
    // resurrected is never mistaken for one whose session ended.
    let supervised = state.clone();
    tokio::spawn(async move {
        resurrect_fleet(supervised.clone()).await;
        tokio::spawn(crate::serve_drain::run(supervised.clone()));
        crate::serve_dispatch::run_supervisor(supervised).await;
    });
    crate::serve_update::start_auto(&state.registry);
    crate::serve_lifecycle::start(&state, config.sessions.clone());
    crate::serve_relay::start(&state);
    crate::serve_pr_watch::start(&state);
    crate::serve_drain::init();

    // Forge Anywhere gets a private loopback copy of the SAME router. The public LAN/local/tunnel
    // listener below is unchanged, while the connector never needs to upload the daemon token or
    // trust a self-signed LAN certificate. Both background tasks are best-effort: managed-service
    // failures must never prevent local Forge from starting or staying available.
    let anywhere_task = tokio::spawn(anywhere_supervisor(anywhere_rx, app.clone(), token.clone()));

    // LAN = 0.0.0.0 + self-signed HTTPS; local/anywhere = loopback plain HTTP (a tunnel
    // terminates TLS at the provider). The socket was bound above.
    let mut tunnel_child = None;
    let lan_fingerprint = lan_cert.as_ref().map(|c| c.fingerprint.clone());
    let url = if anywhere {
        let kind =
            remote::resolve_tunnel_kind(&config.remote).map_err(|e| anyhow::anyhow!("{e}"))?;
        let fixed = remote::preferred_tunnel_kind(&config.remote).is_some();
        println!(
            "⚒ opening a public tunnel via {} ({})…",
            kind.label(),
            if fixed {
                "stable URL"
            } else {
                "quick tunnel — new URL every launch"
            }
        );
        let (public, child) = remote::spawn_tunnel(kind, addr.port(), &config.remote).await?;
        tunnel_child = Some(child);
        format!("{}/{token}", public.trim_end_matches('/'))
    } else if local {
        format!("http://127.0.0.1:{}/{token}", addr.port())
    } else {
        let host = remote::lan_display_host(config.remote.host.as_deref(), addr);
        format!("https://{host}:{}/{token}", addr.port())
    };
    let lan_base = remote::lan_display_host(config.remote.host.as_deref(), addr);
    let connect_link = crate::serve_pairing::connect_link(
        tailscale && !(local || anywhere),
        addr.port(),
        config.remote.public_url.as_deref(),
        &format!("https://{lan_base}:{}", addr.port()),
        &token,
        lan_fingerprint.as_deref(),
        &url,
    );
    let _advertisement = lan_fingerprint.as_deref().and_then(|fp| {
        crate::serve_pairing::advertise(addr.port(), &crate::serve_pairing::host_id(), fp)
    });

    // Discovery state for clients that can't run a shell/fs plugin (the Tauri desktop app):
    // `url` above is already exactly `base_url` for every exposure mode (local/lan/anywhere all
    // build it as `scheme://host:port/{token}`), so it's reused as-is here.
    let exposure = if anywhere {
        "anywhere"
    } else if local {
        "local"
    } else {
        "lan"
    };
    crate::serve_access::access().set_exposure(crate::serve_access::Exposure {
        mode: exposure.to_string(),
        port: addr.port(),
        lan_host: (exposure == "lan")
            .then(|| remote::lan_display_host(config.remote.host.as_deref(), addr)),
        public_url: anywhere
            .then(|| url.trim_end_matches(&format!("/{token}")).to_string())
            .or_else(|| config.remote.public_url.clone()),
        tls_fingerprint: lan_fingerprint.clone(),
    });
    let started_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Err(e) = write_state(&ServeState {
        pid: std::process::id(),
        port: addr.port(),
        exposure: exposure.to_string(),
        base_url: url.clone(),
        token: token.clone(),
        started_at,
        store_path: Some(
            crate::cli::commands::replay::resolved_store_path()
                .to_string_lossy()
                .into_owned(),
        ),
    }) {
        eprintln!(
            "⚠ could not write serve-state.json — desktop auto-detect won't find this daemon: {e}"
        );
    }

    println!("⚒ forge serve — multi-session daemon");
    crate::daemon_failing::clear();
    println!("  listening on {addr} (stable port; sessions survive disconnects)");
    // The token is the credential: only a terminal gets it. Under `forge service` stdout is the
    // systemd journal, which other users and log shippers can read.
    if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        println!("  connect: {connect_link}");
        if let Some(qr) = remote::qr_lines(&connect_link) {
            for line in qr {
                println!("{line}");
            }
        }
    } else {
        println!("  connect: {}", redact_token(&connect_link, &token));
        println!("  (token not printed: stdout is not a terminal; it is stored in the config dir's serve-token file)");
    }
    if anywhere {
        println!("  ⚠ anyone with the link can drive these sessions — the token is the only gate");
    }

    // Keep the model catalog current while the daemon runs: config/key edits and new upstream
    // models reach hosted sessions and the models endpoint without a restart.
    crate::cli::commands::models::spawn_catalog_watch();

    // Serve until SIGINT/SIGTERM, then give active turns a bounded window to finish.
    let server = async {
        if local || anywhere {
            let tokio_listener = tokio::net::TcpListener::from_std(listener)?;
            axum::serve(
                tokio_listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await?;
        } else {
            let tls = lan_cert.context("LAN TLS certificate missing")?;
            println!("  TLS fingerprint: {}", tls.fingerprint);
            let tls_config =
                axum_server::tls_rustls::RustlsConfig::from_pem(tls.cert_pem, tls.key_pem).await?;
            axum_server::from_tcp_rustls(listener, tls_config)?
                .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let serve_result = tokio::select! {
        r = server => r,
        _ = shutdown_signal() => {
            println!("\n⚒ shutting down — draining active turns…");
            drain_sessions(&registry, DAEMON_DRAIN_TIMEOUT).await;
            remove_state()?;
            Ok(())
        }
    };
    anywhere_task.abort();
    drop(tunnel_child); // kill_on_drop tears the tunnel down with the daemon
    serve_result
}

pub(crate) async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn drain_sessions(registry: &SessionRegistry, timeout: std::time::Duration) {
    registry.begin_draining();
    let handles = registry.all().await;
    for handle in &handles {
        handle.begin_drain();
    }

    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline
        && handles
            .iter()
            .any(|handle| handle.snapshot_rx.borrow().snapshot.busy)
    {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Told only now: finishing turns have streamed their last frame, and the drivers (whose end
    // would close each socket without a reason) are still up.
    registry.signals.announce_going_away();

    for handle in &handles {
        if handle.snapshot_rx.borrow().snapshot.busy {
            handle.shutdown_for_daemon();
        } else {
            handle.shutdown();
        }
    }
    for handle in handles {
        handle.join(ARCHIVE_JOIN_TIMEOUT).await;
    }
    tokio::time::sleep(GOING_AWAY_FLUSH).await;
}

/// The daemon's full route table over `state.base` — extracted from [`serve_cmd`] so tests can
/// drive the real router (tower `oneshot`) without binding a socket.
pub(crate) fn daemon_router(state: Arc<DaemonState>) -> Router {
    crate::serve_access::guard(state.clone(), daemon_routes(state))
}

pub(crate) fn daemon_routes(state: Arc<DaemonState>) -> Router {
    use tower_http::cors::CorsLayer;
    let base = state.base.clone();
    Router::new()
        .route(&base, get(page))
        .route(&format!("{base}/"), get(page))
        .route(&format!("{base}/ws"), get(ws_handler))
        .route(
            &format!("{base}/ws/fleet"),
            get(crate::serve_fleet_ws::fleet_ws_handler),
        )
        .route(
            &format!("{base}/api/sessions"),
            get(list_sessions).post(create_session),
        )
        .route(&format!("{base}/api/projects"), get(project_catalog))
        .route(&format!("{base}/api/identity"), get(identity))
        .merge(crate::host_reclaim::routes(&base))
        .route(
            &format!("{base}/api/diagnostics"),
            get(crate::serve_diagnostics::diagnostics),
        )
        .route(&format!("{base}/api/projects/browse"), get(browse_projects))
        .route(&format!("{base}/api/sessions/past"), get(past_sessions))
        .route(&format!("{base}/api/sessions/search"), get(search_sessions))
        .route(&format!("{base}/api/sessions/tree"), get(session_tree))
        .route(
            &format!("{base}/api/sessions/{{id}}"),
            patch(rename_session).delete(delete_session),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/fork"),
            post(fork_session),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/interrupt"),
            post(interrupt_session),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/archive"),
            post(crate::serve_lifecycle::archive_session),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/merge"),
            post(merge_session),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/discard"),
            post(discard_session),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/message"),
            post(crate::fleet_peers::send_fleet_message),
        )
        .route(
            &format!("{base}/api/peers/sessions"),
            get(crate::fleet_peers::peers_sessions),
        )
        .route(
            &format!("{base}/api/peers/message"),
            post(crate::fleet_peers::peers_message),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/mode"),
            post(set_session_mode),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/diff"),
            get(crate::serve_git::session_diff),
        )
        .route(
            &format!("{base}/api/sessions/{{id}}/ship"),
            post(crate::serve_git::session_ship),
        )
        .merge(crate::serve_dispatch::routes(&base))
        .merge(crate::push_tool::routes(&base))
        .merge(crate::serve_update::routes(&base))
        .merge(crate::serve_onboarding::routes(&base))
        .route(&format!("{base}/api/history"), get(history_page))
        .route(&format!("{base}/api/changelog"), get(changelog_page))
        .merge(crate::serve_git::routes(&base))
        .merge(crate::serve_media::routes(&base))
        .merge(crate::serve_workspace_pdf::routes(&base))
        .merge(crate::serve_agents::routes(&base))
        .merge(crate::serve_turns::routes(&base))
        .merge(crate::serve_history_search::routes(&base))
        .merge(crate::serve_agent_installs::routes(&base))
        .merge(crate::serve_spend::routes(&base))
        .merge(crate::serve_hosts::routes(&base))
        // Workspace inspector/editor (serve_workspace.rs). Roots come only from the live session;
        // relative paths are canonicalized and confined before any filesystem operation.
        .route(
            &format!("{base}/api/workspace/entries"),
            get(crate::serve_workspace::workspace_entries),
        )
        .route(
            &format!("{base}/api/workspace/file"),
            get(crate::serve_workspace::workspace_file)
                .put(crate::serve_workspace::workspace_write),
        )
        .route(
            &format!("{base}/api/workspace/search"),
            get(crate::serve_workspace::workspace_search),
        )
        .merge(crate::serve_workspace::edit_routes(&base))
        .merge(crate::serve_keybindings::routes(&base))
        .merge(crate::serve_import::routes(&base))
        .merge(crate::serve_brief::routes(&base))
        .merge(crate::model_report::routes(&base))
        .merge(crate::serve_claude_link::routes(&base))
        .merge(crate::serve_crews::routes(&base))
        .merge(crate::serve_skills::routes(&base))
        .merge(crate::serve_account_sync::routes(&base))
        .merge(crate::serve_access::routes(&base))
        .merge(crate::serve_lifecycle::routes(&base))
        .merge(crate::serve_project_ops::routes(&base))
        .merge(crate::serve_schedules::routes(&base))
        .merge(crate::serve_notes::routes(&base))
        .merge(crate::serve_project_actions::routes(&base))
        .merge(crate::serve_ports::routes(&base))
        .merge(crate::serve_control::routes(&base))
        // Terminal dock (serve_terminal.rs): a real PTY in the session's directory, gated by the
        // same daemon token as every other route and granted no additional privilege.
        .route(
            &format!("{base}/ws/terminal"),
            get(crate::serve_terminal::terminal_ws),
        )
        .route(
            &format!("{base}/api/terminals"),
            get(crate::serve_terminal::terminal_list),
        )
        .route(&format!("{base}/api/usage"), get(usage_page))
        .route(&format!("{base}/api/usage/activity"), get(activity::page))
        .route(&format!("{base}/api/hooks"), get(hooks_page))
        .route(&format!("{base}/api/workflows"), get(workflows_page))
        .route(&format!("{base}/api/models"), models_route())
        .route(&format!("{base}/api/plans"), get(plans_page))
        .route(&format!("{base}/api/mcp"), serve_mcp_probe::mcp_route())
        .merge(serve_mcp_probe::mcp_subroutes(&base))
        .route(
            &format!("{base}/api/config"),
            get(config_page).put(update_config),
        )
        // Provider/account management is deliberately Direct-only. These routes are absent from
        // forge-anywhere-protocol's typed allowlist, and responses never contain raw credentials.
        .route(&format!("{base}/api/providers"), get(providers_page))
        .route(
            &format!("{base}/api/providers/{{provider}}/keys"),
            post(store_provider_key).delete(remove_provider_keys),
        )
        .route(
            &format!("{base}/api/providers/{{provider}}"),
            patch(set_provider_enabled),
        )
        .route(
            &format!("{base}/api/providers/oauth/{{provider}}/switch"),
            post(switch_oauth_account),
        )
        .route(
            &format!("{base}/api/providers/oauth/{{provider}}/accounts/{{account_id}}"),
            axum::routing::delete(remove_oauth_account),
        )
        .route(
            &format!("{base}/api/providers/custom"),
            post(save_custom_provider),
        )
        .route(
            &format!("{base}/api/providers/custom/{{namespace}}"),
            axum::routing::delete(remove_custom_provider),
        )
        .route(
            &format!("{base}/api/providers/azure"),
            axum::routing::put(save_azure_provider).delete(remove_azure_provider),
        )
        // File/image upload (v7): multipart, session-addressed, stored under the session's
        // `.forge/uploads/<id>/` and delivered to its driver as `RemoteInput::Attach`. The
        // per-route body limit replaces axum's 2 MB default.
        .route(
            &format!("{base}/api/upload"),
            get(serve_upload)
                .post(upload)
                .layer(axum::extract::DefaultBodyLimit::max(
                    remote::UPLOAD_BODY_LIMIT,
                )),
        )
        // Local whisper.cpp speech-to-text (voice.md, V1): multipart audio in, `{"text": ...}`
        // out. Session-independent (no `?session=`) — the daemon-wide model cache lives on
        // `DaemonState.voice`, not on any one session.
        .route(
            &format!("{base}/api/voice/transcribe"),
            post(voice_transcribe).layer(axum::extract::DefaultBodyLimit::max(
                crate::voice::VOICE_UPLOAD_BODY_LIMIT,
            )),
        )
        .route(&format!("{base}/api/push/key"), get(push_key))
        .route(
            &format!("{base}/api/push/subscribe"),
            post(crate::serve_push_routes::push_subscribe),
        )
        .route(
            &format!("{base}/api/push/unsubscribe"),
            post(crate::serve_push_routes::push_unsubscribe),
        )
        .route(&format!("{base}/api/answer"), post(answer))
        .route(
            &format!("{base}/api/anywhere/enable"),
            post(enable_anywhere_connector),
        )
        .route(&format!("{base}/app.js"), get(app_js))
        .route(&format!("{base}/styles.css"), get(styles_css))
        .route(&format!("{base}/manifest.webmanifest"), get(manifest))
        .route(&format!("{base}/sw.js"), get(service_worker))
        .route(&format!("{base}/icon.svg"), get(icon))
        .fallback(|| async { (axum::http::StatusCode::NOT_FOUND, "Not Found").into_response() })
        // Allow cross-origin browser clients (e.g. the Expo-web build served from
        // localhost:8081) to reach a daemon on a different origin. The daemon is
        // authed by the URL-path token, not cookies, so a permissive policy is safe.
        .layer(CorsLayer::very_permissive())
        .with_state(state)
}

#[derive(serde::Serialize)]
struct HostIdentity {
    hostname: String,
    version: &'static str,
    protocol: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    update_available: Option<String>,
    /// Disk and memory pressure on this host; absent before the first sample or when sampling is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pressure: Option<crate::host_pressure::Pressure>,
    ship: crate::serve_ship_caps::ShipCapability,
}

async fn identity() -> axum::Json<HostIdentity> {
    axum::Json(HostIdentity {
        ship: crate::serve_ship_caps::ShipCapability::current(),
        hostname: crate::anywhere::default_host_name(),
        version: env!("CARGO_PKG_VERSION"),
        protocol: crate::remote::PROTOCOL_VERSION,
        update_available: crate::update_state::cached_offer(),
        pressure: crate::host_pressure::current(),
    })
}

async fn enable_anywhere_connector(State(state): State<Arc<DaemonState>>) -> Response {
    signal_anywhere_enable(&state.anywhere_enable);
    axum::http::StatusCode::NO_CONTENT.into_response()
}

fn signal_anywhere_enable(enabled: &tokio::sync::watch::Sender<bool>) {
    enabled.send_replace(true);
}

async fn anywhere_supervisor(
    mut enabled: tokio::sync::watch::Receiver<bool>,
    app: Router,
    token: String,
) {
    let config_enabled = || forge_config::load().is_ok_and(|config| config.anywhere.enabled);
    let mut first = true;
    loop {
        // Wait for Anywhere to be on: the enable signal, or the config flipping (LAN daemons are
        // never signalled). The very first pass honours the initial channel value.
        while !(first && *enabled.borrow()) {
            if config_enabled() {
                break;
            }
            tokio::select! {
                changed = enabled.changed() => {
                    if changed.is_err() { return; }
                    if *enabled.borrow() && config_enabled() { break; }
                }
                () = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            }
        }
        first = false;
        let listener = match tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await
        {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!(
                    "⚠ Forge Anywhere connector disabled for this run — local/direct Forge is unaffected: {error}"
                );
                return;
            }
        };
        let port = match listener.local_addr() {
            Ok(address) => address.port(),
            Err(error) => {
                eprintln!("⚠ Forge Anywhere local bridge address unavailable: {error}");
                return;
            }
        };
        let bridge_app = app.clone().layer(axum::middleware::from_fn(
            crate::serve_account_sync::mark_bridge_origin,
        ));
        let _bridge = AbortTask(tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, bridge_app).await {
                eprintln!(
                    "⚠ Forge Anywhere local bridge stopped — local/direct Forge is unaffected: {error}"
                );
            }
        }));
        let _connector = AbortTask(crate::anywhere::spawn_connector(format!(
            "http://127.0.0.1:{port}/{token}"
        )));
        // Run until disabled (config flips off) or re-enabled (a fresh `anywhere enable` may carry
        // a new host id): dropping the guards closes the relay sockets, and the loop restarts.
        loop {
            tokio::select! {
                changed = enabled.changed() => {
                    if changed.is_err() { return; }
                    break;
                }
                () = tokio::time::sleep(std::time::Duration::from_secs(2)) => {
                    if !config_enabled() { break; }
                }
            }
        }
    }
}

struct AbortTask(tokio::task::JoinHandle<()>);

impl Drop for AbortTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

mod serve_assets;
mod serve_changelog;
mod serve_config;
mod serve_local_control;
mod serve_mcp;
mod serve_mcp_probe;
mod serve_mcp_redact;
mod serve_models;
mod serve_projects;
mod serve_providers;
mod serve_registry_idle;
pub(crate) mod serve_session_meta;
mod serve_usage;
mod serve_workflows;
mod serve_ws;
use serve_assets::*;
use serve_changelog::*;
use serve_config::*;
use serve_models::*;
pub(crate) use serve_projects::project_catalog_paths;
use serve_projects::*;
use serve_providers::*;
use serve_usage::*;
use serve_workflows::*;
use serve_ws::ws_handler;

/// `GET /api/sessions` — the fleet list, newest first. Merges the daemon's own driven sessions
/// with terminal-local sessions a plain `forge` chat process published presence for (read-only —
/// see the [`SessionRow`] doc comment). A session id can't be in both groups in practice (a
/// session is either daemon-driven or terminal-local, never both at once), but daemon-driven wins
/// any collision defensively rather than showing the same id twice.
async fn list_sessions(State(state): State<Arc<DaemonState>>) -> Response {
    let mut rows: Vec<SessionRow> = Vec::new();
    let mut driven_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for h in state.registry.all().await {
        driven_ids.insert(h.session_id.clone());
        let snap = h.snapshot_rx.borrow().snapshot.clone();
        rows.push(SessionRow {
            id: h.session_id.clone(),
            title: h.title(),
            // The live cwd: a session moved into a project (`project_move`) no longer lives where
            // it was spawned, and the list groups sessions by it.
            cwd: snap.cwd.clone(),
            worktree: h.worktree.clone(),
            busy: snap.busy,
            waiting: snap.permission_prompt.is_some() || snap.question.is_some(),
            last_turn_outcome: snap.last_turn_outcome.clone(),
            last_stop_reason: snap.last_stop_reason.clone(),
            outage: snap.outage.clone(),
            cost_usd: snap.cost_usd,
            context_tokens: snap.context_tokens,
            context_limit: snap.context_limit,
            model: snap.model,
            permission_mode: Some(snap.permission_mode),
            created_at: h.created_at,
            last_activity: h.last_activity.load(std::sync::atomic::Ordering::Relaxed),
            read_only: false,
            terminal: false,
            dispatch: Default::default(),
            meta: Default::default(),
        });
    }
    let store = state.store.clone();
    let local_rows = tokio::task::spawn_blocking(move || store.local_live_sessions())
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .unwrap_or_default();
    for local in local_rows {
        if driven_ids.contains(&local.id) {
            continue;
        }
        rows.push(SessionRow {
            id: local.id,
            title: local.title.unwrap_or_default(),
            cwd: local.cwd,
            worktree: local.worktree_path,
            busy: local.busy,
            waiting: false,
            last_turn_outcome: None,
            last_stop_reason: None,
            outage: None,
            cost_usd: 0.0,
            context_tokens: 0,
            context_limit: None,
            model: local.model.unwrap_or_default(),
            permission_mode: None,
            created_at: local.created_at,
            last_activity: local.last_activity,
            // Drivable exactly when the terminal published a control channel for us to proxy
            // into. An older binary, or `[remote] interactive_local_sessions = false`, publishes
            // none — those rows stay read-only, so a client never offers an input box for a
            // session whose input would be silently swallowed.
            read_only: local.control_url.is_none(),
            terminal: true,
            dispatch: Default::default(),
            meta: Default::default(),
        });
    }
    for row in &mut rows {
        row.dispatch = crate::serve_dispatch::session_dispatch_fields(&state.store, &row.id);
    }
    serve_session_meta::annotate(&state.store, &mut rows).await;
    sort_session_rows(&mut rows);
    json_response(&rows)
}

async fn host_pressure_gate(repo: &std::path::Path) -> Option<crate::host_pressure::Gate> {
    let repo = repo.to_path_buf();
    tokio::task::spawn_blocking(move || crate::host_pressure::gate_for_new_worktree(&repo))
        .await
        .ok()
        .flatten()
}

/// `POST /api/sessions` starts a session.
pub(crate) async fn create_session(
    State(state): State<Arc<DaemonState>>,
    request: Result<axum::Json<CreateSessionReq>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req = match request {
        Ok(axum::Json(req)) => req,
        Err(error) => {
            return err_response(
                axum::http::StatusCode::BAD_REQUEST,
                &format!("invalid create-session request: {}", error.body_text()),
            );
        }
    };
    let Ok(effort) = crate::serve_worktree_start::parse_effort(req.effort.as_deref()) else {
        return crate::serve_worktree_start::bad_effort(req.effort.as_deref());
    };
    // Captured before `req` moves into `start_session` — a resumed session ignores it (see the
    // field doc on `CreateSessionReq::prompt`): it restores the session's own history rather than
    // starting a new turn on the caller's behalf.
    let initial_prompt = req
        .prompt
        .clone()
        .filter(|p| !p.trim().is_empty())
        .filter(|_| req.resume.is_none());
    let is_resume_request = req.resume.is_some();
    let worktree_cwd = (req.worktree || req.branch.is_some())
        .then(|| req.cwd.clone().unwrap_or_else(|| state.default_cwd.clone()));
    match start_session(&state, req).await {
        Ok(handle) => {
            let low_disk = match worktree_cwd.as_deref().filter(|_| !is_resume_request) {
                Some(cwd) => host_pressure_gate(std::path::Path::new(cwd)).await,
                None => None,
            };
            let pressure = match low_disk {
                Some(gate) => {
                    let reclaimable = crate::host_reclaim::preview_for(
                        &state,
                        std::path::Path::new(worktree_cwd.as_deref().unwrap_or_default()),
                    )
                    .await;
                    Some(crate::host_pressure::gate_details(&gate, reclaimable))
                }
                None => None,
            };
            let terminals = state.terminals.clone();
            let terminal_session = handle.session_id.clone();
            let terminal_cwd = handle.worktree.clone().unwrap_or_else(|| handle.cwd());
            tokio::spawn(async move { terminals.prewarm(&terminal_session, terminal_cwd).await });
            crate::serve_worktree_start::apply_effort(
                &handle,
                effort.filter(|_| !is_resume_request),
            )
            .await;
            if let Some(text) = initial_prompt {
                // Same send used to kick off a dispatch coordinator/worker's first turn
                // (serve_dispatch/start.rs, serve_dispatch.rs::start_worker): queue it on the
                // freshly spawned driver's own input channel rather than waiting for a client to
                // connect over the WebSocket.
                let _ = handle
                    .input_tx
                    .send(remote::RemoteInput::Prompt {
                        text,
                        attachments: None,
                    })
                    .await;
            }
            json_response(&serde_json::json!({
                "id": handle.session_id,
                "title": handle.title(),
                "cwd": handle.cwd(),
                "worktree": handle.worktree,
                "pressure": pressure,
            }))
        }
        Err(error) => error.into_response(),
    }
}

/// Why [`start_session`] refused: the status, optional stable code, and message
/// `POST /api/sessions` answers with.
pub(crate) struct StartSessionError {
    status: axum::http::StatusCode,
    code: Option<&'static str>,
    pub(crate) message: String,
    /// Extra JSON fields merged into the error body (host-pressure refusals carry the reclaim offer).
    details: Option<serde_json::Value>,
}

impl StartSessionError {
    fn new(status: axum::http::StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            code: None,
            message: message.into(),
            details: None,
        }
    }

    pub(crate) fn coded(
        status: axum::http::StatusCode,
        code: &'static str,
        message: String,
    ) -> Self {
        Self {
            status,
            code: Some(code),
            message,
            details: None,
        }
    }

    fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    pub(crate) fn into_response(self) -> Response {
        if let (Some(code), Some(serde_json::Value::Object(extra))) = (self.code, &self.details) {
            let mut body = serde_json::json!({ "error": self.message, "code": code });
            body.as_object_mut()
                .expect("a json! object literal")
                .extend(extra.clone());
            return (
                self.status,
                [
                    (axum::http::header::CONTENT_TYPE, "application/json"),
                    (axum::http::header::CACHE_CONTROL, "no-store"),
                ],
                body.to_string(),
            )
                .into_response();
        }
        match self.code {
            Some(code) => err_response_coded(self.status, code, &self.message),
            None => err_response(self.status, &self.message),
        }
    }
}

/// The session-creation core behind `POST /api/sessions`, shared with dispatch (coordinators and
/// workers are ordinary daemon sessions): validate, create the worktree, spawn and register the
/// driver. A resume of an id that is already live returns the live handle.
pub(crate) async fn start_session(
    state: &DaemonState,
    req: CreateSessionReq,
) -> Result<Arc<SessionDriverHandle>, StartSessionError> {
    use axum::http::StatusCode;
    if state.registry.is_draining() {
        return Err(StartSessionError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "daemon is draining for shutdown",
        ));
    }
    crate::host_caps::admit_session(state, req.resume.as_deref()).await?;
    // Validate mode before creating a worktree or driver.
    let mode = match req.mode.as_deref() {
        Some(raw) => Some(
            parse_permission_mode(raw)
                .map_err(|msg| StartSessionError::new(StatusCode::BAD_REQUEST, msg))?,
        ),
        None => None,
    };
    let temper = match req.temper.as_deref() {
        Some(raw) => Some(
            parse_temper(raw)
                .map_err(|msg| StartSessionError::new(StatusCode::BAD_REQUEST, msg))?,
        ),
        None => None,
    };
    let unreadable = |what: &str, error: forge_store::StoreError| {
        StartSessionError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_store_unreadable",
            format!("loading resumed session {what} failed: {error}"),
        )
    };
    let resume_metadata = if let Some(session_id) = req.resume.as_deref() {
        if req.worktree {
            return Err(StartSessionError::new(
                StatusCode::BAD_REQUEST,
                "resume cannot create a new worktree; it restores the session's recorded workspace",
            ));
        }
        if crate::terminal_owner::terminal_owns_session(&state.store, session_id).await {
            return Err(StartSessionError::coded(
                StatusCode::CONFLICT,
                "session_open_in_terminal",
                "session is open in a terminal; resuming it here would put two drivers on one \
                 session — close it there first"
                    .to_string(),
            ));
        }
        // Store read failures below are classified `session_store_unreadable`: the session may be
        // fine, but the store itself could not answer — the remedy is repairing store access, not
        // restoring a workspace or choosing another session.
        let cwd = match state.store.session_cwd(session_id) {
            Ok(Some(cwd)) => cwd,
            Ok(None) => {
                return Err(StartSessionError::new(
                    StatusCode::NOT_FOUND,
                    "session not found",
                ))
            }
            Err(error) => return Err(unreadable("workspace", error)),
        };
        let title = state
            .store
            .session_title(session_id)
            .map_err(|error| unreadable("title", error))?
            .unwrap_or_default();
        let worktree = state
            .store
            .session_worktree(session_id)
            .map_err(|error| unreadable("worktree", error))?;
        let pinned_model = state
            .store
            .session_pinned_model(session_id)
            .map_err(|error| unreadable("model pin", error))?;
        Some((cwd, title, worktree, pinned_model))
    } else {
        None
    };
    let cwd = resume_metadata
        .as_ref()
        .map(|(cwd, _, _, _)| cwd.clone())
        .or_else(|| {
            req.cwd
                .as_deref()
                .filter(|cwd| !cwd.trim().is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| state.default_cwd.clone());
    // On resume the cwd is the session's RECORDED workspace, not caller input — a failure here
    // means the durable path was deleted or made unreadable since the session last ran, which is
    // a different remedy (restore the directory / fix permissions / pick another session) than a
    // mistyped `cwd` in the request. Distinguish them with stable codes and 410 Gone.
    let resuming = resume_metadata.is_some();
    let cwd_path = std::path::Path::new(&cwd);
    if !cwd_path.is_dir() {
        return Err(if resuming {
            StartSessionError::coded(
                StatusCode::GONE,
                "resume_workspace_missing",
                format!(
                    "the session's recorded workspace no longer exists: {cwd} — restore the \
                     directory or start a new session in another workspace"
                ),
            )
        } else {
            StartSessionError::new(
                StatusCode::BAD_REQUEST,
                format!("cwd is not a directory: {cwd}"),
            )
        });
    }

    let cwd = match std::fs::canonicalize(&cwd) {
        Ok(path) if path.is_dir() => path.display().to_string(),
        Ok(path) => {
            return Err(StartSessionError::new(
                StatusCode::BAD_REQUEST,
                format!("cwd is not a directory: {}", path.display()),
            ))
        }
        Err(error) => {
            return Err(if resuming {
                StartSessionError::coded(
                    StatusCode::GONE,
                    "resume_workspace_inaccessible",
                    format!(
                        "the session's recorded workspace cannot be opened: {cwd}: {error} — \
                         check the directory's permissions"
                    ),
                )
            } else {
                StartSessionError::new(
                    StatusCode::BAD_REQUEST,
                    format!("cwd is unavailable: {error}"),
                )
            })
        }
    };

    // Keep the guard alive through driver startup so an early error removes its new worktree.
    // Once live, the worktree intentionally outlives the handle for manual review or merge.
    let mut worktree = resume_metadata
        .as_ref()
        .and_then(|(_, _, worktree, _)| worktree.clone());
    let mut pending_setup = None;
    let worktree_guard = if req.worktree || req.branch.is_some() {
        if !forge_core::worktree::is_git_repo(cwd_path) {
            return Err(StartSessionError::new(
                StatusCode::BAD_REQUEST,
                format!("worktree: {cwd} is not a git repository"),
            ));
        }
        if let Some(gate) = host_pressure_gate(cwd_path).await {
            if gate.level == crate::host_pressure::Level::Floor {
                let reclaimable = crate::host_reclaim::preview_for(state, cwd_path).await;
                return Err(StartSessionError::coded(
                    StatusCode::INSUFFICIENT_STORAGE,
                    "host_disk_floor",
                    crate::host_pressure::refusal_message(&gate, reclaimable),
                )
                .with_details(serde_json::json!({
                    "pressure": crate::host_pressure::gate_details(&gate, reclaimable),
                })));
            }
        }
        let branch = req.branch.clone();
        let created = crate::serve_worktree_start::create_off_thread(cwd_path, branch).await;
        let created = created.map_err(|e| {
            StartSessionError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("worktree create failed: {e}"),
            )
        })?;
        worktree = Some(created.guard.path().display().to_string());
        pending_setup = created.pending();
        Some(created.guard)
    } else {
        None
    };

    let session_cwd = worktree.clone().unwrap_or_else(|| cwd.clone());
    let is_resume = req.resume.is_some();
    if let Some(session_id) = req.resume.as_deref() {
        match state.store.session_handoff_blocked(session_id) {
            Ok(true) => {
                return Err(StartSessionError::new(
                    StatusCode::CONFLICT,
                    "session is frozen by an Anywhere handoff and cannot be resumed",
                ))
            }
            Err(error) => {
                return Err(StartSessionError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("handoff state check failed: {error}"),
                ))
            }
            Ok(false) => {}
        }
    }
    // Idempotent resume: if a driver for this id is ALREADY live — a double-tapped Resume, two
    // phones, or a resume racing an archive's tail flush — return the existing handle instead of
    // spawning a SECOND driver for the same id. Two drivers for one session both call
    // `store.add_message` with independent `next_seq`, colliding seqs and interleaving the
    // transcript. Checking before the spawn closes the reported double-tap window (the first
    // request has already registered by the time the second arrives). A vanishingly small
    // check-then-insert residual remains; the registry's last-writer-wins insert bounds it to one
    // extra short-lived driver rather than unbounded duplication.
    if let Some(rid) = req.resume.as_deref() {
        if let Some(existing) = state.registry.get(rid).await {
            return Ok(existing);
        }
    }
    // A resumed session's recorded worktree must still exist before a driver is pointed at it —
    // otherwise the failure surfaces later as a generic spawn error. Checked after the live-driver
    // short-circuit (an already-running session answers regardless), and the record is left
    // untouched: restoring the directory is the user's call.
    if resuming {
        if let Some(recorded) = worktree.as_deref() {
            if !std::path::Path::new(recorded).is_dir() {
                return Err(StartSessionError::coded(
                    StatusCode::GONE,
                    "resume_worktree_missing",
                    format!(
                        "the session's recorded worktree no longer exists: {recorded} — restore \
                         that directory to resume this session"
                    ),
                ));
            }
        }
    }
    // A pin is a standing "use exactly this model" instruction, so it has to survive being
    // resumed. Without the fallback the resumed driver starts unpinned and the mesh answers by
    // classification instead — a session pinned to one model comes back on another. An explicit
    // `model` in the request still wins, which is how a resume re-pins to something else.
    let pinned_model = req
        .model
        .or_else(|| {
            resume_metadata
                .as_ref()
                .and_then(|(_, _, _, pinned_model)| pinned_model.clone())
        })
        .filter(|model| !model.trim().is_empty());
    let spec = DriverSpec {
        cwd: session_cwd,
        worktree: worktree.clone(),
        title: req
            .title
            .or_else(|| {
                resume_metadata
                    .as_ref()
                    .map(|(_, title, _, _)| title.clone())
            })
            .unwrap_or_default(),
        mock: state.mock,
        model: pinned_model.clone(),
        resume: req.resume,
        temper: mode.or(temper),
        push: state.push.clone(),
        apns: state.apns.clone(),
        registry: Some(state.registry.clone()),
        dispatch_coordinator: req.dispatch_coordinator,
        dispatch_worker: req.dispatch_worker,
    };
    let spawned =
        crate::cli::commands::run::session_mcp_off::scoped(req.mcp_off, spawn_session_driver(spec))
            .await;
    let handle = spawned.map_err(|e| {
        let message = format!("session create failed: {e}");
        let status = if message.contains("unknown model") {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        StartSessionError::new(status, message)
    })?;
    if let Some(guard) = worktree_guard {
        std::mem::forget(guard);
    }
    // Copy + `setup` run behind the response and report through the snapshot; the guard is gone.
    let resumed = worktree.as_deref().filter(|_| is_resume);
    crate::serve_worktree_start::start_provisioning(&handle, pending_setup, resumed);
    // Resuming is an explicit "bring this back" — an archived session (from the past-sessions
    // browser) should stop being hidden once it's live again, the same way the archive button
    // hid it.
    if is_resume {
        if let Err(error) = state.store.unarchive_session(&handle.session_id) {
            tracing::warn!(
                session_id = handle.session_id,
                %error,
                "serve: resumed session could not be un-archived; it stays hidden in \
                 the past-sessions browser"
            );
        }
    }
    // Record the pin so the next resume can restore it. Written after the driver exists because
    // the session row is created as part of spawning it. Failing to persist the pin must not fail
    // the request: the session is already live and correctly pinned, and only a later resume
    // would lose it.
    if let Some(model) = pinned_model.as_deref() {
        let _ = state
            .store
            .set_session_pinned_model(&handle.session_id, Some(model));
    }
    let handle = state.registry.insert(handle, &state.store).await;
    // Fleet membership has to outlive this process: without it a restart comes back with an
    // empty fleet and a mid-task session is invisible until someone resumes it by hand.
    let _ = state
        .store
        .set_session_daemon_live(&handle.session_id, true);
    Ok(handle)
}

fn redact_token(url: &str, token: &str) -> String {
    url.replace(token, "<token>")
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ForkSessionReq {
    at_seq: i64,
    /// Pin the child to this model instead of inheriting the source's last one.
    #[serde(default)]
    model: Option<String>,
    /// Pin the child's reasoning effort (`low` .. `max`).
    #[serde(default)]
    effort: Option<String>,
    /// Start the child in this temper (same names as `CreateSessionReq::temper`).
    #[serde(default)]
    temper: Option<String>,
    /// First prompt for the child; blank is treated as absent.
    #[serde(default)]
    prompt: Option<String>,
    /// Display title; defaults to `Fork of <source id>`.
    #[serde(default)]
    title: Option<String>,
    /// Fork the whole thread (`at_seq` is ignored): the child carries every message, the latest
    /// turn included, instead of stopping before a prompt that a first prompt would re-ask.
    #[serde(default)]
    whole_thread: bool,
    /// Move the thread: the child takes over the source's worktree and the source is archived
    /// without snapshotting or removing that worktree. See `serve_fork_move`.
    #[serde(default)]
    move_source: bool,
}

pub(crate) async fn fork_session(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(req): axum::Json<ForkSessionReq>,
) -> Response {
    if req.at_seq < 0 {
        return err_response(
            axum::http::StatusCode::BAD_REQUEST,
            "at_seq must be a non-negative message sequence number",
        );
    }
    let temper = match req
        .temper
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(raw) => match parse_temper(raw) {
            Ok(mode) => Some(mode),
            Err(message) => return err_response(axum::http::StatusCode::BAD_REQUEST, &message),
        },
        None => None,
    };
    let effort = match req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        Some(raw) => match forge_types::EffortLevel::parse(raw) {
            Some(level) => Some(level),
            None => {
                return err_response(
                    axum::http::StatusCode::BAD_REQUEST,
                    &format!("effort: unknown value {raw:?}"),
                )
            }
        },
        None => None,
    };
    let requested_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let first_prompt = req.prompt.clone().filter(|p| !p.trim().is_empty());
    let child_title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    if req.move_source {
        if let Some(refusal) = reject_if_open_in_terminal(&state, &id, "moved").await {
            return refusal;
        }
    }
    let store = state.store.clone();
    let source = id.clone();
    let store_for_fork = store.clone();
    let result = tokio::task::spawn_blocking(move || {
        let cwd = store_for_fork
            .session_cwd(&source)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "no such session".to_string())?;
        let max_seq = store_for_fork
            .session_max_seq(&source)
            .map_err(|error| error.to_string())?;
        if !req.whole_thread && (req.at_seq < 0 || req.at_seq > max_seq) {
            return Err(format!(
                "at_seq {} is outside this session's history (0..={max_seq})",
                req.at_seq
            ));
        }
        let at_seq = if req.whole_thread {
            max_seq + 1
        } else {
            req.at_seq
        };
        let adopted_worktree = if req.move_source {
            store_for_fork
                .session_worktree(&source)
                .map_err(|error| error.to_string())?
        } else {
            None
        };
        let fork_id = store_for_fork
            .fork_session(&source, at_seq)
            .map_err(|error| error.to_string())?;
        if let Some(level) = effort {
            store_for_fork
                .set_session_pinned_effort(&fork_id, Some(level.as_str()))
                .map_err(|error| error.to_string())?;
        }
        Ok::<_, String>((fork_id, cwd, adopted_worktree))
    })
    .await;
    let (fork_id, cwd, adopted_worktree) = match result {
        Ok(Ok(value)) => value,
        Ok(Err(message)) if message == "no such session" => {
            return err_response(axum::http::StatusCode::NOT_FOUND, &message)
        }
        Ok(Err(message)) => return err_response(axum::http::StatusCode::BAD_REQUEST, &message),
        Err(_) => {
            return err_response(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "could not create session fork",
            )
        }
    };
    let spec = DriverSpec {
        cwd,
        worktree: adopted_worktree,
        title: child_title
            .clone()
            .unwrap_or_else(|| format!("Fork of {}", &id[..id.len().min(8)])),
        mock: state.mock,
        model: requested_model.clone().or_else(|| {
            // A `--mock` daemon's sessions record `mock::mock`, which is not a real provider id.
            (!state.mock)
                .then(|| store.session_last_model(&id).ok().flatten())
                .flatten()
        }),
        resume: Some(fork_id.clone()),
        temper,
        push: state.push.clone(),
        apns: state.apns.clone(),
        registry: Some(state.registry.clone()),
        dispatch_coordinator: false,
        dispatch_worker: false,
    };
    match spawn_session_driver(spec).await {
        Ok(handle) => {
            if let Some(model) = requested_model.as_deref() {
                let _ = state
                    .store
                    .set_session_pinned_model(&handle.session_id, Some(model));
            }
            let handle = state.registry.insert(handle, &state.store).await;
            // Fleet membership has to outlive this process: without it a restart comes back with
            // an empty fleet and a mid-task session is invisible until someone resumes it by hand.
            let _ = state
                .store
                .set_session_daemon_live(&handle.session_id, true);
            if req.move_source {
                if let Err(message) = crate::serve_fork_move::retire_moved_source(&state, &id).await
                {
                    return err_response(axum::http::StatusCode::INTERNAL_SERVER_ERROR, &message);
                }
            }
            if let Some(text) = first_prompt {
                let _ = handle
                    .input_tx
                    .send(remote::RemoteInput::Prompt {
                        text,
                        attachments: None,
                    })
                    .await;
            }
            json_response(&serde_json::json!({
                "id": handle.session_id,
                "title": handle.title(),
                "cwd": handle.cwd(),
                "worktree": handle.worktree,
            }))
        }
        Err(error) => {
            let message = format!("fork start failed: {error}");
            let _ = store.delete_session(&fork_id);
            let status = if message.contains("unknown model") {
                axum::http::StatusCode::BAD_REQUEST
            } else {
                axum::http::StatusCode::INTERNAL_SERVER_ERROR
            };
            err_response(status, &message)
        }
    }
}

/// Sessions restored on one restart. A daemon that had been running for weeks can have a long tail
/// of live sessions, and resurrecting all of them would spend startup rebuilding transcripts nobody
/// is watching. The most recently active ones are the ones a client is waiting to see.
const RESURRECT_LIMIT: usize = 16;

/// Put the previous generation's fleet back into the registry.
///
/// Best-effort by design: a session whose cwd has since been deleted, or whose worktree is gone,
/// must not stop the daemon from starting. Failures are reported and skipped.
pub(crate) async fn resurrect_fleet(state: Arc<DaemonState>) {
    let live = match state.store.daemon_live_sessions() {
        Ok(live) => live,
        Err(error) => {
            eprintln!("⚠ could not read the previous fleet: {error}");
            return;
        }
    };
    if live.is_empty() {
        return;
    }
    let restoring = live.len().min(RESURRECT_LIMIT);
    if live.len() > RESURRECT_LIMIT {
        println!(
            "  restoring the {restoring} most recent of {} sessions from the previous run",
            live.len()
        );
    } else {
        println!("  restoring {restoring} session(s) from the previous run");
    }
    let mut attempted = 0;
    let mut redrive = crate::serve_restart_redrive::RedriveLedger::default();
    for id in live {
        if attempted >= RESURRECT_LIMIT {
            break;
        }
        // A session a terminal has open is that terminal's, whatever the fleet flag says: it was
        // moved there after this daemon last hosted it (`forge chat --resume`), or the chat is
        // alive and merely slow to beat. Restoring it would put a second driver beside the chat
        // and, with a stale heartbeat, clear the chat's own presence. The flag is dropped so
        // later restarts do not ask again; the terminal's claim is what protects the session now.
        if crate::terminal_owner::terminal_owns_session(&state.store, &id).await {
            let _ = state.store.set_session_daemon_live(&id, false);
            println!(
                "  session {} is open in a terminal; leaving it there",
                &id[..id.len().min(8)]
            );
            continue;
        }
        let interrupted =
            crate::serve_restart_redrive::mark_interrupted(&state.store, &mut redrive, &id);
        let request = CreateSessionReq {
            resume: Some(id.clone()),
            ..Default::default()
        };
        let response = create_session(State(state.clone()), Ok(axum::Json(request))).await;
        let status = response.status();
        if status.is_success() {
            attempted += 1;
            if interrupted {
                crate::serve_restart_redrive::announce_and_schedule(state.clone(), id.clone());
            }
            continue;
        }
        // Stop retrying a session the daemon can no longer open — otherwise every restart repeats
        // the same failure forever. A transient error keeps its flag and is tried again next time.
        // Only the fleet flag is cleared: the session record stays, and an explicit resume after
        // the user restores the directory re-enrols it. A tombstoned session does not spend the
        // restore budget, so live sessions behind it are still reached.
        if is_permanent_restore_failure(status) {
            let _ = state.store.set_session_daemon_live(&id, false);
        } else {
            attempted += 1;
        }
        eprintln!("⚠ could not restore session {id}: {status}");
    }
}

/// 404 (no such session) and 410 (recorded workspace/worktree deleted) cannot succeed on the next
/// restart either, unlike a transient start failure.
fn is_permanent_restore_failure(status: axum::http::StatusCode) -> bool {
    matches!(
        status,
        axum::http::StatusCode::NOT_FOUND | axum::http::StatusCode::GONE
    )
}

#[derive(serde::Deserialize)]
struct RenameSessionReq {
    title: String,
}

async fn rename_session(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(req): axum::Json<RenameSessionReq>,
) -> Response {
    let title = req.title.trim();
    if title.is_empty()
        || title.chars().count() > MAX_SESSION_TITLE_CHARS
        || title.chars().any(char::is_control)
    {
        return err_response(
            axum::http::StatusCode::BAD_REQUEST,
            "title must contain 1 to 120 visible characters",
        );
    }
    match state.store.session_exists(&id) {
        Ok(true) => {}
        Ok(false) => return err_response(axum::http::StatusCode::NOT_FOUND, "no such session"),
        Err(error) => {
            return err_response(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("reading session failed: {error}"),
            );
        }
    }
    if let Err(error) = state.store.set_session_title(&id, title) {
        return err_response(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("renaming session failed: {error}"),
        );
    }
    if let Some(handle) = state.registry.get(&id).await {
        handle.set_title(title.to_string());
    }
    json_response(&serde_json::json!({ "ok": true, "title": title }))
}

async fn delete_session(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let running = state.registry.get(&id).await.is_some();
    match crate::session_delete::delete_local(&state.store, &id, running).await {
        Ok(done) => {
            state.terminals.close_session(&id).await;
            json_response(&serde_json::json!({
                "ok": true,
                "sessions": done.sessions,
                "wal_truncated": done.wal_truncated,
            }))
        }
        Err(refusal) => err_response(refusal.status(), &refusal.full()),
    }
}

#[derive(serde::Serialize)]
struct SessionTreeRow {
    id: String,
    title: Option<String>,
    forked_from: Option<String>,
    forked_at_seq: Option<i64>,
    created_at: i64,
}

async fn session_tree(State(state): State<Arc<DaemonState>>) -> Response {
    let store = state.store.clone();
    match tokio::task::spawn_blocking(move || store.fork_nodes()).await {
        Ok(Ok(nodes)) => json_response(
            &nodes
                .into_iter()
                .map(|node| SessionTreeRow {
                    id: node.id,
                    title: node.title,
                    forked_from: node.forked_from,
                    forked_at_seq: node.forked_at_seq,
                    created_at: node.created_at,
                })
                .collect::<Vec<_>>(),
        ),
        _ => err_response(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not read session tree",
        ),
    }
}

/// One row of `GET /api/sessions/past` — a persisted session the user could resurrect. Distinct
/// from [`SessionRow`] (which describes a LIVE driver): these come straight from the store, so
/// there is no busy/waiting/context state to report, only the durable metadata.
#[derive(serde::Serialize)]
struct PastSessionRow {
    id: String,
    title: String,
    cwd: String,
    worktree: Option<String>,
    /// `true` if the session was explicitly archived (the archive button, not just orphaned by
    /// a daemon restart). The page marks these with an "archived" badge; they resume the same
    /// way as any other past session (`POST /api/sessions {resume:<id>}` un-archives them).
    archived: bool,
    message_count: i64,
    cost_usd: f64,
    last_activity: i64,
    created_at: i64,
    /// First user message — a one-line hint of what the session was about.
    preview: Option<String>,
    starred: bool,
    done_at: Option<i64>,
}

#[derive(serde::Deserialize)]
struct SessionSearchParams {
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

#[derive(serde::Serialize)]
struct SessionSearchResponseRow {
    id: String,
    title: String,
    cwd: String,
    archived: bool,
    running: bool,
    message_count: i64,
    cost_usd: f64,
    last_activity: i64,
    match_source: String,
    match_seq: Option<i64>,
    match_role: Option<String>,
    match_excerpt: Option<String>,
}

async fn search_sessions(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<SessionSearchParams>,
) -> Response {
    let query = params.q.trim();
    let query_chars = query.chars().count();
    if query_chars < 2 {
        return json_response(&Vec::<SessionSearchResponseRow>::new());
    }
    if query_chars > MAX_SESSION_SEARCH_QUERY_CHARS {
        return err_response(
            axum::http::StatusCode::BAD_REQUEST,
            "search query is too long",
        );
    }
    let limit = params
        .limit
        .unwrap_or(30)
        .clamp(1, MAX_SESSION_SEARCH_RESULTS);
    let running: std::collections::HashSet<String> = state
        .registry
        .all()
        .await
        .into_iter()
        .map(|handle| handle.session_id.clone())
        .collect();
    let store = state.store.clone();
    let query = query.to_string();
    match tokio::task::spawn_blocking(move || store.search_sessions(&query, limit)).await {
        Ok(Ok(rows)) => json_response(
            &rows
                .into_iter()
                .map(|row| SessionSearchResponseRow {
                    running: running.contains(&row.id),
                    id: row.id,
                    title: row.title.unwrap_or_default(),
                    cwd: row.cwd,
                    archived: row.archived,
                    message_count: row.message_count,
                    cost_usd: row.total_cost_usd,
                    last_activity: row.last_activity,
                    match_source: row.match_source,
                    match_seq: row.match_seq,
                    match_role: row.match_role,
                    match_excerpt: row.match_excerpt,
                })
                .collect::<Vec<_>>(),
        ),
        Ok(Err(error)) => err_response(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("searching sessions failed: {error}"),
        ),
        Err(error) => err_response(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("search task failed: {error}"),
        ),
    }
}

/// Query for `GET /api/sessions/past` — cursor pagination over most-recently-used past sessions.
#[derive(serde::Deserialize)]
struct PastParams {
    /// Max rows to return (clamped 1..=200, default 50).
    limit: Option<usize>,
    /// Return only sessions with `last_activity` strictly before this unix-seconds cursor.
    before: Option<i64>,
}

/// `GET /api/sessions/past` — persisted top-level sessions that are NOT currently running, newest
/// activity first, so the page can browse and resurrect one (`POST /api/sessions {resume:<id>}`).
/// Uses [`forge_store::Store::list_sessions_for_resume`] (MRU-ordered, subagent rows excluded,
/// but — unlike `list_sessions` — archived rows INCLUDED and flagged) and simply drops the ids
/// the registry is actively driving.
async fn past_sessions(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<PastParams>,
) -> Response {
    let limit = params.limit.unwrap_or(50).clamp(1, 200);
    let before = params.before;
    // Ids the daemon is currently driving — these are shown by `/api/sessions`, not here.
    let mut running: std::collections::HashSet<String> = state
        .registry
        .all()
        .await
        .into_iter()
        .map(|h| h.session_id.clone())
        .collect();
    let store = state.store.clone();
    let rows: Vec<PastSessionRow> = tokio::task::spawn_blocking(move || {
        // Terminal-local sessions are also shown by `/api/sessions` (read-only) rather than here,
        // even though the daemon isn't driving them — without this a locally-live session would
        // appear in BOTH lists until its heartbeat went stale.
        if let Ok(local) = store.local_live_sessions() {
            running.extend(local.into_iter().map(|row| row.id));
        }
        // Running ids can occupy at most `running.len()` of the fetched rows, so this many extra
        // rows always leaves a full page after they are dropped.
        let page: Vec<_> = store
            .list_sessions_for_resume_page(before, limit + running.len())
            .unwrap_or_default()
            .into_iter()
            .filter(|s| !running.contains(&s.id))
            .take(limit)
            .collect();
        let ids: Vec<String> = page.iter().map(|s| s.id.clone()).collect();
        let lifecycle = store.session_lifecycle(&ids).unwrap_or_default();
        page.into_iter()
            .map(|s| PastSessionRow {
                starred: lifecycle.get(&s.id).is_some_and(|l| l.0),
                done_at: lifecycle.get(&s.id).and_then(|l| l.1),
                // A saved title wins; an untitled session (most of them — only the daemon
                // driver, the rename route, and subagents ever write `session.title`) falls
                // back to its opening prompt instead of showing nothing, the same fallback the
                // CLI's own session picker and the live fleet's terminal-local rows already use
                // (`run::support::restore::session_title`, `Store::local_live_sessions`) — without
                // it the page showed a bare `#<id-prefix>` for the common case.
                title: s
                    .title
                    .clone()
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| {
                        crate::cli::commands::run::session_title(s.preview.as_deref())
                    }),
                cwd: s.cwd,
                worktree: s.worktree_path,
                archived: s.archived,
                message_count: s.message_count,
                cost_usd: s.total_cost_usd,
                last_activity: s.last_activity,
                created_at: s.created_at,
                preview: s.preview.map(|p| p.chars().take(140).collect()),
                id: s.id,
            })
            .collect()
    })
    .await
    .unwrap_or_default();
    json_response(&rows)
}

pub(crate) use crate::serve_worktree_start::worktree_repo_and_branch;

/// Tracked, staged-or-modified files in the base repo (`--untracked-files=no` so registered
/// worktree dirs and other untracked cruft never count). A non-empty list means merging would
/// apply a patch on top of uncommitted work — the merge route refuses rather than do that
/// silently. Best-effort: a git failure returns empty (the 3-way apply is the real safety net).
/// `Err` when git could not answer (an `index.lock`, a broken repo): a merge must then refuse,
/// because its conflict path ends in `reset --hard` and would discard work it never saw.
pub(crate) fn base_dirty_tracked(repo_root: &std::path::Path) -> Result<Vec<String>, String> {
    let out = std::process::Command::new("git")
        .args([
            "-C",
            repo_root.to_str().unwrap_or("."),
            "status",
            "--porcelain",
            "--untracked-files=no",
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| l.get(3..).map(str::to_string))
            .collect()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Remove a session's worktree directory and its branch. Uses `--force` on the worktree (the
/// snapshot commit already captured its edits) and `branch -D` on the branch. Returns any git
/// stderr so the caller can surface a partial failure. Callers MUST have stopped the driver
/// first (its cwd is inside the worktree).
fn remove_worktree(repo_root: &std::path::Path, worktree: &str, branch: &str) -> Vec<String> {
    crate::serve_worktree_start::run_cleanup(repo_root, std::path::Path::new(worktree), branch);
    let root = repo_root.to_str().unwrap_or(".");
    let mut errs = Vec::new();
    for args in [
        vec!["-C", root, "worktree", "remove", "--force", worktree],
        vec!["-C", root, "branch", "-D", branch],
    ] {
        match std::process::Command::new("git").args(&args).output() {
            Ok(o) if !o.status.success() => {
                errs.push(String::from_utf8_lossy(&o.stderr).trim().to_string());
            }
            Err(e) => errs.push(e.to_string()),
            _ => {}
        }
    }
    errs
}

/// Outcome of the blocking git merge sequence (snapshot → 3-way apply → conditional cleanup).
enum MergeOutcome {
    /// Applied cleanly; the worktree + branch were removed. Staged (uncommitted) in the base.
    Clean,
    /// Overlapping edits — nothing removed, files listed for a manual resolution.
    Conflicts(Vec<String>),
    /// A hard git error (not a conflict); state left intact.
    Error(String),
    /// The checkout is behind where the session started; it is reported, never moved.
    BaseBehind(String),
}

/// Run `git -C <root> <args>`, returning trimmed stdout on success.
pub(crate) fn git_stdout(root: &std::path::Path, args: &[&str]) -> Result<String, String> {
    git_stdout_with(root, args, false)
}

/// [`git_stdout`] for a command whose hooks the user relies on (a commit).
pub(crate) fn git_stdout_hooked(root: &std::path::Path, args: &[&str]) -> Result<String, String> {
    git_stdout_with(root, args, true)
}

fn git_stdout_with(root: &std::path::Path, args: &[&str], hooks: bool) -> Result<String, String> {
    let mut full: Vec<String> = forge_core::git_guard::config_args(hooks)
        .into_iter()
        .map(str::to_string)
        .collect();
    full.extend(["-C".into(), root.to_str().unwrap_or(".").into()]);
    full.extend(forge_core::git_guard::with_diff_flags(args));
    let out = std::process::Command::new("git")
        .args(&full)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Parse the conflicted-file list `git apply --3way` prints to stderr, tolerating both the modern
/// `Applied patch to 'FILE' with conflicts.` and older `Applied patch FILE with conflicts.`
/// wordings plus `error: patch failed: FILE:N`.
fn parse_apply_conflicts(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|line| {
            if let Some(rest) = line
                .strip_prefix("Applied patch ")
                .and_then(|r| r.strip_suffix(" with conflicts."))
            {
                let rest = rest.strip_prefix("to ").unwrap_or(rest);
                return Some(rest.trim_matches(['\'', '"']).to_string());
            }
            if let Some(rest) = line.strip_prefix("error: patch failed: ") {
                return rest.rsplit_once(':').map(|(p, _)| p.to_string());
            }
            if let Some(file) = line.strip_prefix("error: ").and_then(|r| {
                r.strip_suffix(": does not exist in index")
                    .or_else(|| r.strip_suffix(": already exists in index"))
            }) {
                return Some(file.to_string());
            }
            None
        })
        .collect()
}

/// The blocking git merge sequence: snapshot the worktree's uncommitted edits onto its branch,
/// then 3-way-apply the branch's changes SINCE THE FORK POINT (`merge-base`, not HEAD — so a base
/// that advanced since the fork is 3-way-merged, never silently overwritten) onto the base tree.
/// On a clean apply the changes are staged and the worktree + branch removed. On conflict the base
/// tree is restored to its pre-merge state (`reset --hard`, safe because the caller guaranteed it
/// was clean) so nothing is left half-applied, and the worktree + branch are kept for manual work.
#[cfg(test)]
fn run_merge(repo_root: &std::path::Path, worktree: &str, branch: &str) -> MergeOutcome {
    run_merge_noted(repo_root, worktree, branch).0
}

/// [`run_merge`] plus an optional line for the result.
fn run_merge_noted(
    repo_root: &std::path::Path,
    worktree: &str,
    branch: &str,
) -> (MergeOutcome, Option<String>) {
    let mut note = None;
    let outcome = run_merge_inner(repo_root, worktree, branch, &mut note);
    (outcome, note)
}

fn run_merge_inner(
    repo_root: &std::path::Path,
    worktree: &str,
    branch: &str,
    note: &mut Option<String>,
) -> MergeOutcome {
    if let Err(e) = forge_core::worktree::commit_worktree(std::path::Path::new(worktree)) {
        return MergeOutcome::Error(format!("snapshotting the worktree failed: {e}"));
    }
    let Some(mergebase) = forge_core::worktree_base::fork_point(repo_root, branch) else {
        return MergeOutcome::Error(format!("finding the fork point of {branch} failed"));
    };
    match forge_core::worktree_base::sync_checkout_to_fork(repo_root, &mergebase) {
        Ok(n) => *note = n,
        Err(msg) => return MergeOutcome::BaseBehind(msg),
    }
    let diff = std::process::Command::new("git")
        .args([
            "-C",
            repo_root.to_str().unwrap_or("."),
            "diff",
            // `--binary` so images and other blobs carry full index lines `git apply` can use;
            // `T` so a file turned into a symlink (or back) is not mistaken for an empty patch,
            // which would take the no-op path below and delete the branch with the work on it.
            "--binary",
            "--diff-filter=ACDMRT",
            &mergebase,
            branch,
        ])
        .output();
    let patch = match diff {
        Ok(o) if o.status.success() => o.stdout,
        Ok(o) => return MergeOutcome::Error(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => return MergeOutcome::Error(e.to_string()),
    };
    if patch.is_empty() {
        // The branch adds nothing over the fork point — a no-op merge, cleanly done.
        remove_worktree(repo_root, worktree, branch);
        return MergeOutcome::Clean;
    }
    let apply = std::process::Command::new("git")
        .args([
            "-C",
            repo_root.to_str().unwrap_or("."),
            "apply",
            "--3way",
            "--index",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(&patch)?;
            }
            child.wait_with_output()
        });
    let apply = match apply {
        Ok(o) => o,
        Err(e) => return MergeOutcome::Error(e.to_string()),
    };
    if apply.status.success() {
        remove_worktree(repo_root, worktree, branch);
        return MergeOutcome::Clean;
    }
    // Conflict (or hard error): restore the base tree so it is left exactly as we found it —
    // `git apply --3way` writes conflict markers + a conflicted index otherwise. Safe because the
    // caller refused to start on a dirty base, so HEAD is the pre-merge state.
    let stderr = String::from_utf8_lossy(&apply.stderr).into_owned();
    let restore = std::process::Command::new("git")
        .args([
            "-C",
            repo_root.to_str().unwrap_or("."),
            "reset",
            "--hard",
            "HEAD",
        ])
        .output();
    // This reset is what makes a conflict non-destructive: without it the caller is handed back a
    // tree carrying `git apply --3way`'s conflict markers and a conflicted index. Reporting a plain
    // Conflicts outcome when the restore FAILED tells the user their base is untouched when it is
    // not, so a failed restore has to be its own, louder outcome.
    let restored = matches!(&restore, Ok(out) if out.status.success());
    if !restored {
        let why = match &restore {
            Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
            Err(e) => e.to_string(),
        };
        tracing::error!(repo = %repo_root.display(), error = %why, "merge: could not restore the base tree after a failed apply");
        return MergeOutcome::Error(format!(
            "apply failed AND the working tree could not be restored (conflict markers and a \
             conflicted index may remain in {}): {why}. Original apply error: {}",
            repo_root.display(),
            stderr.trim()
        ));
    }
    let conflicts = parse_apply_conflicts(&stderr);
    if conflicts.is_empty() {
        MergeOutcome::Error(stderr.trim().to_string())
    } else {
        MergeOutcome::Conflicts(conflicts)
    }
}

/// Stop a driver and wait for it to wind down, so its worktree is quiescent before git touches it.
async fn stop_and_join(handle: Arc<SessionDriverHandle>) {
    handle.shutdown();
    handle.join(ARCHIVE_JOIN_TIMEOUT).await;
}

/// `POST /api/sessions/{id}/merge` — stop the session, snapshot its worktree onto the branch, and
/// merge that branch back into the base repo via a 3-way patch. Guards against data loss:
/// - refuses (409) if the base repo has uncommitted TRACKED changes — never a silent merge on top;
/// - snapshots the worktree first ([`forge_core::worktree::commit_worktree`]) so nothing is lost;
/// - on conflict, reports the files and leaves the worktree + branch intact (no auto-resolution);
/// - on any other hard failure (a git error `run_merge` couldn't parse into a conflict list —
///   see `MergeOutcome::Error`), the session is respawned and re-registered exactly like the
///   conflict case. Nothing was merged, so nothing may vanish from the fleet: only `Clean`, where
///   the worktree/branch are already gone, is allowed to archive the session.
///
/// The merged changes are STAGED (not committed) in the base tree for the user to review + commit.
async fn merge_session(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match merge_session_core(&state, &id, true).await {
        SessionMerge::Clean { branch, base, note } => json_response(&serde_json::json!({
            "ok": true, "merged": true, "branch": branch, "base": base, "note": note,
        })),
        SessionMerge::BaseBehind(message) => err_response_coded(
            axum::http::StatusCode::CONFLICT,
            "base_behind_session",
            &message,
        ),
        SessionMerge::Refused(status, message) => err_response(status, &message),
        SessionMerge::Dirty(dirty) => conflict_json(serde_json::json!({
            "error": "the base branch has uncommitted changes — commit or stash them, then merge",
            "dirty_files": dirty,
        })),
        SessionMerge::Conflicts {
            files,
            branch,
            worktree,
        } => conflict_json(serde_json::json!({
            "error": "merge conflicts — resolve them by hand in the worktree; the session remains resumable",
            "conflicts": files, "branch": branch, "worktree": worktree,
        })),
        SessionMerge::Failed(message) => {
            err_response(axum::http::StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
    }
}

pub(crate) fn conflict_json(body: serde_json::Value) -> Response {
    (
        axum::http::StatusCode::CONFLICT,
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        body.to_string(),
    )
        .into_response()
}

/// What [`merge_session_core`] did with one session.
pub(crate) enum SessionMerge {
    /// Applied and staged; the worktree, branch and session are gone.
    Clean {
        branch: String,
        base: String,
        /// A line about the merge's result, when there is one.
        note: Option<String>,
    },
    /// The checkout is behind where the session started; nothing merged, session left running.
    BaseBehind(String),
    /// Refused before anything was touched (unknown session, no worktree, already claimed).
    Refused(axum::http::StatusCode, String),
    /// Refused because the base repo has uncommitted tracked changes; the session is untouched.
    Dirty(Vec<String>),
    /// Nothing merged; the session was respawned and keeps its worktree.
    Conflicts {
        files: Vec<String>,
        branch: String,
        worktree: String,
    },
    /// Nothing merged; the message says whether the session came back.
    Failed(String),
}

/// The body of `POST /api/sessions/{id}/merge`, shared with the dispatch batch merge.
/// `record_item` marks a dispatch worker `merged` through `worker_left`, which takes the dispatch
/// lock — a caller already holding that lock passes `false` and records the item itself.
pub(crate) async fn merge_session_core(
    state: &DaemonState,
    id: &str,
    record_item: bool,
) -> SessionMerge {
    use axum::http::StatusCode;
    let Some(handle) = state.registry.get(id).await else {
        return SessionMerge::Refused(StatusCode::NOT_FOUND, "no such session".into());
    };
    let Some(worktree) = handle.worktree.clone() else {
        return SessionMerge::Refused(
            StatusCode::BAD_REQUEST,
            "session has no worktree to merge".into(),
        );
    };
    let Some((repo_root, branch)) = worktree_repo_and_branch(&worktree) else {
        return SessionMerge::Refused(
            StatusCode::BAD_REQUEST,
            "worktree path is not a recognised forge worktree".into(),
        );
    };

    // Guard BEFORE stopping the session: a refused merge must leave it running untouched.
    let dirty = {
        let root = repo_root.clone();
        tokio::task::spawn_blocking(move || base_dirty_tracked(&root))
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
    };
    match dirty {
        Ok(dirty) if !dirty.is_empty() => return SessionMerge::Dirty(dirty),
        Ok(_) => {}
        Err(why) => {
            return SessionMerge::Refused(
                StatusCode::CONFLICT,
                format!("could not check the base repo for uncommitted changes, so nothing was merged: {why}"),
            )
        }
    }

    // Atomically claim ownership: `remove` is the only serialization point, so a concurrent
    // merge/discard for the same id (a double-tapped button, two clients) gets `None` here and
    // bails — instead of two git sequences contending on the base repo index, which can
    // half-apply/duplicate a merge or `reset --hard` away another request's staged changes (base-
    // repo data loss). The dirty precondition above already ran on the pre-remove handle.
    let Some(handle) = state.registry.remove(id).await else {
        return SessionMerge::Refused(
            StatusCode::CONFLICT,
            "session is already being merged or discarded".into(),
        );
    };
    state.terminals.close_session(id).await;
    let resume_spec = DriverSpec {
        cwd: handle.cwd(),
        worktree: handle.worktree.clone(),
        title: handle.title(),
        mock: state.mock,
        model: state.store.session_last_model(id).ok().flatten(),
        resume: Some(id.to_string()),
        temper: None,
        push: state.push.clone(),
        apns: state.apns.clone(),
        registry: Some(state.registry.clone()),
        dispatch_coordinator: false,
        dispatch_worker: false,
    };
    stop_and_join(handle).await;
    let outcome = {
        let (root, br, wt) = (repo_root.clone(), branch.clone(), worktree.clone());
        tokio::task::spawn_blocking(move || run_merge_noted(&root, &wt, &br))
            .await
            .unwrap_or_else(|e| (MergeOutcome::Error(format!("merge task failed: {e}")), None))
    };
    let (outcome, note) = outcome;
    // Conflicts and hard errors both mean nothing was merged — the worktree + branch are still
    // there (run_merge either never applied anything or reset --hard'd the base back). Both must
    // respawn the driver and re-register the session so it stays visible in the fleet instead of
    // silently vanishing; only `Clean` (worktree + branch already removed by run_merge) archives.
    if !matches!(outcome, MergeOutcome::Clean) {
        let restart = spawn_session_driver(resume_spec).await;
        return match (outcome, restart) {
            (MergeOutcome::Conflicts(files), Ok(handle)) => {
                state.registry.insert(handle, &state.store).await;
                SessionMerge::Conflicts {
                    files,
                    branch,
                    worktree,
                }
            }
            (MergeOutcome::Error(msg), Ok(handle)) => {
                state.registry.insert(handle, &state.store).await;
                SessionMerge::Failed(format!(
                    "merge failed: {msg} — nothing was merged, session left running"
                ))
            }
            (MergeOutcome::Conflicts(_), Err(e)) => {
                SessionMerge::Failed(format!("merge conflicts, but session restart failed: {e}"))
            }
            (MergeOutcome::Error(msg), Err(e)) => SessionMerge::Failed(format!(
                "merge failed: {msg}; additionally the session failed to restart: {e}"
            )),
            (MergeOutcome::BaseBehind(msg), Ok(handle)) => {
                state.registry.insert(handle, &state.store).await;
                SessionMerge::BaseBehind(msg)
            }
            (MergeOutcome::BaseBehind(msg), Err(e)) => SessionMerge::Failed(format!(
                "{msg}; additionally the session failed to restart: {e}"
            )),
            (MergeOutcome::Clean, _) => unreachable!("Clean is filtered out above"),
        };
    }
    let _ = state.store.archive_session(id);
    if record_item {
        crate::serve_dispatch::worker_left(state, id, forge_core::dispatch::item_status::MERGED)
            .await;
    }
    SessionMerge::Clean {
        branch,
        base: repo_root.display().to_string(),
        note,
    }
}

/// `POST /api/sessions/{id}/discard` — stop the session and drop its worktree + branch WITHOUT
/// merging. This force-deletes the branch (unmerged commits and all), so the client MUST confirm
/// with the user first (the page's Discard button does); the request itself is that confirmation,
/// mirroring how the archive button gates its own stop.
async fn discard_session(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let Some(handle) = state.registry.get(&id).await else {
        return err_response(axum::http::StatusCode::NOT_FOUND, "no such session");
    };
    let Some(worktree) = handle.worktree.clone() else {
        return err_response(
            axum::http::StatusCode::BAD_REQUEST,
            "session has no worktree to discard",
        );
    };
    let Some((repo_root, branch)) = worktree_repo_and_branch(&worktree) else {
        return err_response(
            axum::http::StatusCode::BAD_REQUEST,
            "worktree path is not a recognised forge worktree",
        );
    };
    // Atomically claim ownership (see merge_session): a concurrent discard/merge for the same id
    // gets `None` and bails, so the worktree-remove + branch-delete git sequence never races a
    // merge's apply against the same base repo.
    let Some(handle) = state.registry.remove(&id).await else {
        return err_response(
            axum::http::StatusCode::CONFLICT,
            "session is already being merged or discarded",
        );
    };
    state.terminals.close_session(&id).await;
    stop_and_join(handle).await;
    let _ = state.store.archive_session(&id);
    crate::serve_dispatch::worker_left(&state, &id, forge_core::dispatch::item_status::DISCARDED)
        .await;
    let errs = {
        let (root, br, wt) = (repo_root, branch.clone(), worktree);
        tokio::task::spawn_blocking(move || remove_worktree(&root, &wt, &br))
            .await
            .unwrap_or_default()
    };
    json_response(&serde_json::json!({
        "ok": true, "discarded": true, "branch": branch,
        "warnings": errs.into_iter().filter(|e| !e.is_empty()).collect::<Vec<_>>(),
    }))
}

/// Query for the per-session WS handshake.
#[derive(serde::Deserialize)]
struct WsParams {
    #[serde(default)]
    session: String,
    #[serde(default)]
    rev: u64,
}

/// A session open in a terminal TUI is owned by that process: it keeps writing to the session
/// row, so archiving or deleting it from here would pull the rows out from under a live writer
/// (a delete lost the whole history and the TUI then re-created a stub with only what it sent
/// afterwards). Gated the same way the WS input path is, but only when the daemon is not itself
/// driving the session.
pub(crate) async fn reject_if_open_in_terminal(
    state: &DaemonState,
    session_id: &str,
    verb: &str,
) -> Option<Response> {
    if state.registry.get(session_id).await.is_some() {
        return None;
    }
    crate::terminal_owner::terminal_owns_session(&state.store, session_id)
        .await
        .then(|| {
            err_response(
                axum::http::StatusCode::CONFLICT,
                &format!(
                    "session is open in a terminal and cannot be {verb} from here; \
                     close it there first"
                ),
            )
        })
}

/// Defense in depth for the WS input path: a terminal-local session is never in the daemon's
/// registry (no driver task exists for it), so the registry lookup in [`ws_handler`] already
/// fails closed. This turns that failure into a specific, honest error instead of the ambiguous
/// "not found" a made-up id would also get — the client just saw this id, flagged `read_only`, in
/// `GET /api/sessions` (see the [`SessionRow`] doc comment).
fn reject_ws_if_local_read_only(store: &forge_store::Store, session_id: &str) -> Option<Response> {
    if store
        .is_session_local_read_only(session_id)
        .unwrap_or(false)
    {
        Some(err_response(
            axum::http::StatusCode::FORBIDDEN,
            "session is terminal-local and read-only; it has no remote input path",
        ))
    } else {
        None
    }
}

/// Counts one attached WS client for the lifetime of its connection — the push debounce signal
/// (`crate::push::should_push`): any client attached ⇒ someone is watching ⇒ no push.
struct WsClientGuard(Arc<std::sync::atomic::AtomicUsize>);

impl WsClientGuard {
    fn attach(counter: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for WsClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// Web push + notification-action answers
// ---------------------------------------------------------------------------

/// `GET /api/push/key` — the VAPID public key the page hands to `PushManager.subscribe`.
async fn push_key(State(state): State<Arc<DaemonState>>) -> Response {
    match &state.push {
        Some(p) => json_response(&serde_json::json!({ "key": p.public_key_b64url() })),
        None => err_response(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "web push is unavailable (no VAPID key)",
        ),
    }
}

/// Body of `POST /api/answer` — a notification action resolving a permission prompt.
#[derive(serde::Deserialize)]
struct AnswerReq {
    session: String,
    seq: u64,
    allow: bool,
    #[serde(default)]
    note: Option<String>,
}

/// `POST /api/answer` — approve/deny a pending permission prompt WITHOUT a page: the service
/// worker calls this straight from the notification's Allow/Deny buttons. `seq` must echo the
/// prompt's [`remote::Snapshot::prompt_seq`] exactly like the WS path — a stale/unknown seq is
/// a 409 no-op, and the driver re-validates on receipt (so a prompt swapped between our check
/// and the queue drain still can't be mis-approved).
async fn answer(
    State(state): State<Arc<DaemonState>>,
    axum::Json(req): axum::Json<AnswerReq>,
) -> Response {
    let Some(handle) = state.registry.get(&req.session).await else {
        return err_response(axum::http::StatusCode::NOT_FOUND, "no such session");
    };
    let snap = handle.snapshot_rx.borrow().snapshot.clone();
    if snap.permission_prompt.is_none() {
        return err_response(
            axum::http::StatusCode::CONFLICT,
            "no permission prompt is pending",
        );
    }
    if !remote::prompt_seq_current(snap.prompt_seq, req.seq) {
        return err_response(
            axum::http::StatusCode::CONFLICT,
            "stale answer ignored — the prompt changed; review the current one",
        );
    }
    if handle
        .input_tx
        .send(remote::RemoteInput::Allow {
            yes: req.allow,
            seq: req.seq,
            note: req.note,
            scope: None,
        })
        .await
        .is_err()
    {
        return err_response(axum::http::StatusCode::CONFLICT, "session is shutting down");
    }
    json_response(&serde_json::json!({ "ok": true }))
}

/// Query for `POST /api/upload` — which session the files belong to.
#[derive(serde::Deserialize)]
struct UploadParams {
    #[serde(default)]
    session: String,
}

/// `POST /api/upload?session=<id>` — multipart file/image upload (v7). Files are stored under
/// the session's own scratch area (`<session cwd>/.forge/uploads/<id>/`, names sanitized —
/// see [`remote::store_upload`]) and delivered to its driver as [`remote::RemoteInput::Attach`]:
/// images become vision input on the next turn, text files an `@path` mention.
async fn upload(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<UploadParams>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let Some(handle) = state.registry.get(&params.session).await else {
        return err_response(axum::http::StatusCode::NOT_FOUND, "no such session");
    };
    let Some(uploads_root) = unlinked_uploads_root(std::path::Path::new(&handle.cwd())) else {
        return err_response(
            axum::http::StatusCode::FORBIDDEN,
            "the uploads directory is a symlink",
        );
    };
    let dir = uploads_root.join(remote::sanitize_upload_name(&handle.session_id));
    // Keep uploads out of the user's `git status` / broad staging without editing their ignores.
    let _ = forge_core::ensure_dir_git_ignored(&uploads_root);
    let mut stored: Vec<serde_json::Value> = Vec::new();
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return err_response(
                    axum::http::StatusCode::BAD_REQUEST,
                    &format!("malformed multipart body: {e}"),
                );
            }
        };
        let name = field.file_name().unwrap_or("upload").to_string();
        let content_type = field.content_type().map(str::to_string);
        let bytes = match field.bytes().await {
            Ok(b) => b,
            Err(e) => {
                // axum surfaces the body-limit overflow here.
                return err_response(
                    axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                    &format!("upload failed: {e}"),
                );
            }
        };
        match remote::store_upload(&dir, &name, content_type.as_deref(), &bytes) {
            Ok((path, image)) => {
                let path_str = path.display().to_string();
                if handle
                    .input_tx
                    .send(remote::RemoteInput::Attach {
                        path: path_str.clone(),
                        image,
                    })
                    .await
                    .is_err()
                {
                    return err_response(
                        axum::http::StatusCode::CONFLICT,
                        "session is shutting down",
                    );
                }
                stored.push(serde_json::json!({
                    "name": remote::sanitize_upload_name(&name),
                    "path": path_str,
                    "image": image,
                }));
            }
            Err(msg) => {
                return err_response(axum::http::StatusCode::UNPROCESSABLE_ENTITY, &msg);
            }
        }
    }
    if stored.is_empty() {
        return err_response(axum::http::StatusCode::BAD_REQUEST, "no files in the body");
    }
    json_response(&serde_json::json!({ "files": stored }))
}

/// Query for `POST /api/voice/transcribe` — an optional language override for this one clip.
#[derive(serde::Deserialize)]
struct VoiceTranscribeParams {
    language: Option<String>,
}

/// `POST /api/voice/transcribe?language=<code>` — multipart audio in (first field with bytes,
/// any name), `{"text": "..."}` out. Decodes wav/m4a/aac/mp4, downloads the configured whisper
/// model on first use, and transcribes locally (voice.md, V1). Not session-scoped: the model
/// cache lives on `DaemonState`, not any one session.
async fn voice_transcribe(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<VoiceTranscribeParams>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let field = match multipart.next_field().await {
        Ok(Some(f)) => f,
        Ok(None) => {
            return err_response(axum::http::StatusCode::BAD_REQUEST, "no audio in the body")
        }
        Err(e) => {
            return err_response(
                axum::http::StatusCode::BAD_REQUEST,
                &format!("malformed multipart body: {e}"),
            );
        }
    };
    let hint = field
        .file_name()
        .map(str::to_string)
        .or_else(|| field.content_type().map(str::to_string));
    let bytes = match field.bytes().await {
        Ok(b) => b.to_vec(),
        Err(e) => {
            return err_response(
                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                &format!("upload failed: {e}"),
            );
        }
    };

    let models_dir = match crate::voice::models_dir() {
        Ok(d) => d,
        Err(e) => {
            return err_response(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("{e}"),
            )
        }
    };
    let config = forge_config::load().unwrap_or_default();
    match crate::voice::transcribe_upload(
        &state.voice,
        &config.voice,
        &models_dir,
        bytes,
        hint,
        params.language,
    )
    .await
    {
        Ok(text) => json_response(&serde_json::json!({ "text": text })),
        Err(e) => err_response(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            &format!("{e}"),
        ),
    }
}

/// Query for `GET /api/upload` — which session's upload area to serve from, and which stored
/// file inside it.
#[derive(serde::Deserialize)]
struct ServeUploadParams {
    #[serde(default)]
    session: String,
    #[serde(default)]
    path: String,
    /// Thumbnail width: an image is downsampled to at most this many pixels wide (the history
    /// shows 72-point squares; a phone photo upload can be 10 MiB).
    #[serde(default)]
    w: Option<u32>,
}

/// `GET /api/upload?session=<id>&path=<stored-path>` — stream back the raw bytes of a file
/// previously stored by `POST /api/upload` (the `path` in its response, and the same string
/// mirrored into a persisted `@path` mention). `POST /api/upload` only ever accepted bytes; there
/// was previously no way to retrieve them, so a client re-rendering history after a reload (new
/// device, app restart) had no way to show a historical image — it was gone the moment the live
/// optimistic bubble scrolled away.
///
/// Reads the session's cwd straight from the store — like [`history_page`], NOT from the
/// in-memory `SessionRegistry` — so a historical image still renders even after the session's
/// driver has wound down or the daemon restarted. `path` is confined to that session's own
/// `.forge/uploads/` directory with the exact same canonicalize + `starts_with` check used in
/// `handle_remote_attach`/`store_upload`'s callers; anything outside it (or an unknown session,
/// or a missing file) is a 403/404 — never a 500.
/// `<cwd>/.forge/uploads`, or `None` when `.forge` or `uploads` is a symlink. A repo can commit
/// such a link to point uploads (reads and writes) at any directory the daemon can reach.
fn unlinked_uploads_root(cwd: &std::path::Path) -> Option<std::path::PathBuf> {
    let forge = cwd.join(".forge");
    let uploads = forge.join("uploads");
    let linked = |path: &std::path::Path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    };
    (!linked(&forge) && !linked(&uploads)).then_some(uploads)
}

async fn serve_upload(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<ServeUploadParams>,
) -> Response {
    if params.session.is_empty() || params.path.is_empty() {
        return err_response(axum::http::StatusCode::NOT_FOUND, "missing session or path");
    }
    let store = state.store.clone();
    let session = params.session.clone();
    let cwd = match tokio::task::spawn_blocking(move || store.session_cwd(&session))
        .await
        .unwrap_or(Ok(None))
    {
        Ok(Some(cwd)) => cwd,
        _ => return err_response(axum::http::StatusCode::NOT_FOUND, "no such session"),
    };
    let Some(root) = unlinked_uploads_root(std::path::Path::new(&cwd)) else {
        return err_response(
            axum::http::StatusCode::FORBIDDEN,
            "the uploads directory is a symlink",
        );
    };
    let root = root.join(remote::sanitize_upload_name(&params.session));
    let confined = std::fs::canonicalize(&params.path)
        .ok()
        .zip(std::fs::canonicalize(&root).ok())
        .map(|(p, r)| p.starts_with(&r))
        .unwrap_or(false);
    if !confined {
        return err_response(
            axum::http::StatusCode::FORBIDDEN,
            "path is outside this session's uploads",
        );
    }
    if params.w.is_some() && guess_content_type(&params.path).starts_with("image/") {
        return crate::serve_media::serve(
            std::path::PathBuf::from(&params.path),
            params.w,
            "private, max-age=31536000, immutable",
        )
        .await;
    }
    let bytes = match tokio::fs::read(&params.path).await {
        Ok(b) => b,
        Err(_) => return err_response(axum::http::StatusCode::NOT_FOUND, "file not found"),
    };
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                guess_content_type(&params.path),
            ),
            (
                axum::http::header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            ),
        ],
        bytes,
    )
        .into_response()
}

/// Content-Type by file extension — the uploads store only ever accepts images and UTF-8 text
/// ([`remote::store_upload`]), so this only needs to cover those; anything else falls back to a
/// generic binary type rather than guessing wrong.
fn guess_content_type(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" | "md" => "text/plain; charset=utf-8",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

#[derive(serde::Serialize)]
struct HookRow {
    event: String,
    matcher: Option<String>,
    command: String,
    timeout_secs: u64,
    cc_compat: bool,
}
async fn hooks_page() -> Response {
    match tokio::task::spawn_blocking(|| {
        forge_config::load()
            .unwrap_or_default()
            .hooks
            .into_iter()
            .map(|hook| HookRow {
                event: hook.event.cc_name().to_string(),
                matcher: hook.matcher,
                command: hook.command,
                timeout_secs: hook.timeout_secs,
                cc_compat: hook.cc_compat,
            })
            .collect::<Vec<_>>()
    })
    .await
    {
        Ok(hooks) => json_response(&hooks),
        Err(_) => err_response(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "could not read hooks",
        ),
    }
}

#[derive(serde::Serialize)]
struct PlanRow {
    session_id: String,
    session_title: String,
    title: String,
    steps: Vec<remote::SnapPlanStep>,
    notes: Option<String>,
}
async fn plans_page(State(state): State<Arc<DaemonState>>) -> Response {
    let mut plans = Vec::new();
    for handle in state.registry.all().await {
        let snapshot = handle.snapshot_rx.borrow().snapshot.clone();
        if let Some(plan) = snapshot.plan {
            plans.push(PlanRow {
                session_id: handle.session_id.clone(),
                session_title: handle.title(),
                title: plan.title,
                steps: plan.steps,
                notes: plan.notes,
            });
        }
    }
    json_response(&plans)
}

#[derive(serde::Deserialize)]
struct HistoryParams {
    #[serde(default)]
    session: String,
    before: Option<i64>,
    limit: Option<usize>,
    /// Opt in to tool rows (`?include_tools=1`) — same contract as the `/remote` server's route;
    /// see `remote::history_include_tools` for why this is a string, not a bool.
    include_tools: Option<String>,
    /// Only rows whose text contains this (case-insensitive) — Find.
    q: Option<String>,
    /// Only rows of this role (`user` or `assistant`) — the prompt rail.
    role: Option<String>,
    /// The page that ends just past this `seq`, so a jump lands once — see `serve_history`.
    around: Option<i64>,
    /// `?integrity=1` answers `{history_gap}` instead of a page.
    integrity: Option<String>,
}

async fn history_page(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<HistoryParams>,
) -> Response {
    let limit = remote::history_page_limit(params.limit);
    let sid = params.session;
    let before = crate::serve_history::window_before(params.before, params.around);
    let needle = crate::serve_history::needle(params.q.as_deref());
    let role = crate::serve_history::role(params.role.as_deref());
    let filtered = needle.is_some() || role.is_some();
    let include_tools = remote::history_include_tools(params.include_tools.as_deref()) && !filtered;
    let probe = remote::history_include_tools(params.integrity.as_deref());
    let store = state.store.clone();
    if sid.is_empty() {
        return err_response(axum::http::StatusCode::BAD_REQUEST, "session is required");
    }
    {
        let store = store.clone();
        let sid = sid.clone();
        let known = tokio::task::spawn_blocking(move || store.session_cwd(&sid))
            .await
            .map(|r| r.map(|c| c.is_some()));
        match known {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return err_response(axum::http::StatusCode::NOT_FOUND, "no such session")
            }
            _ => {
                return err_response(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "history lookup failed",
                )
            }
        }
    }
    if probe {
        return crate::serve_history::integrity(store, sid).await;
    }
    let rows: Vec<remote::HistoryRow> = {
        tokio::task::spawn_blocking(move || {
            // Same mapping the TUI's `/remote` provider uses, so both routes serve one shape —
            // including the v9 replay fields, whose zero point is the first row OF THE SET this
            // request returns (so the scrubber's origin doesn't move when tools are included).
            let epoch = store
                .history_epoch_with(&sid, include_tools)
                .unwrap_or_default();
            let filter = forge_store::HistoryFilter {
                role,
                needle: needle.as_deref(),
            };
            store
                .load_history_filtered(&sid, before, limit, include_tools, &filter)
                .unwrap_or_default()
                .into_iter()
                .map(|r| crate::cli::commands::run::map_history_row(r, epoch))
                .collect()
        })
        .await
        .unwrap_or_default()
    };
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into()),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// What's New (`GET /api/changelog`)
// ---------------------------------------------------------------------------

pub(crate) fn config_mutation_lock() -> &'static std::sync::Mutex<()> {
    serve_config::mutation_lock()
}

pub(crate) fn json_response<T: serde::Serialize>(value: &T) -> Response {
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::to_string(value).unwrap_or_else(|_| "{}".into()),
    )
        .into_response()
}

pub(crate) fn err_response(status: axum::http::StatusCode, msg: &str) -> Response {
    (
        status,
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::json!({ "error": msg }).to_string(),
    )
        .into_response()
}

/// [`err_response`] with a stable machine-readable `code` alongside the human message, for
/// failures a client can meaningfully branch on (e.g. resume: restore the worktree vs repair the
/// store vs pick another session). Additive — clients reading only `error` see no change.
pub(crate) fn err_response_coded(
    status: axum::http::StatusCode,
    code: &str,
    msg: &str,
) -> Response {
    (
        status,
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::json!({ "error": msg, "code": code }).to_string(),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
struct SetSessionModeReq {
    #[serde(alias = "permission_mode")]
    mode: String,
}

/// `POST /api/sessions/{id}/interrupt` — end the session's current turn and leave it idle, its
/// history and worktree intact. Queued prompts still drain FIFO, exactly as an interrupt from the
/// TUI or an attached WebSocket client behaves.
///
/// Without this, an HTTP client could only stop a running turn by ending the session
/// (archive/merge/discard). A `--steer` message is not a substitute: it is delivered at the next
/// TURN boundary, which a session stuck in a long tool loop never reaches, so the operator had no
/// way to correct a running session short of destroying it.
async fn interrupt_session(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let Some(handle) = state.registry.get(&id).await else {
        return err_response(axum::http::StatusCode::NOT_FOUND, "session not found");
    };
    let was_busy = handle.snapshot_rx.borrow().snapshot.busy;
    if handle
        .input_tx
        .send(remote::RemoteInput::Interrupt)
        .await
        .is_err()
    {
        return err_response(
            axum::http::StatusCode::CONFLICT,
            "session driver is no longer accepting input (it is shutting down)",
        );
    }
    json_response(&serde_json::json!({ "id": id, "interrupted": was_busy }))
}

async fn set_session_mode(
    State(state): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(req): axum::Json<SetSessionModeReq>,
) -> Response {
    let mode = match parse_permission_mode(&req.mode) {
        Ok(mode) => mode,
        Err(message) => return err_response(axum::http::StatusCode::BAD_REQUEST, &message),
    };
    let Some(handle) = state.registry.get(&id).await else {
        return err_response(axum::http::StatusCode::NOT_FOUND, "session not found");
    };
    if let Err(error) = handle.set_permission_mode(mode).await {
        return err_response(
            axum::http::StatusCode::CONFLICT,
            &format!("session mode change failed: {error}"),
        );
    }
    json_response(&serde_json::json!({ "id": id, "permission_mode": mode.key() }))
}

fn parse_permission_mode(raw: &str) -> Result<forge_types::PermissionMode, String> {
    forge_types::PermissionMode::from_key(raw).ok_or_else(|| {
        format!("mode: unknown value {raw:?} — valid values: default, accept-edits, bypass, plan")
    })
}

/// Parse `CreateSessionReq::temper` — case-insensitive, the same names/aliases
/// [`forge_types::PermissionMode::from_label`] accepts for the `/mode` picker. On failure,
/// returns the `400` body text listing every valid name (never silently defaults).
fn parse_temper(raw: &str) -> Result<forge_types::PermissionMode, String> {
    forge_types::PermissionMode::from_label(raw).ok_or_else(|| {
        let valid = forge_types::PermissionMode::all()
            .iter()
            .map(|m| m.label())
            .collect::<Vec<_>>()
            .join(", ");
        format!("temper: unknown value {raw:?} — valid names: {valid}")
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[tokio::test]
    async fn identity_route_is_token_scoped_and_returns_stable_system_hostname() {
        use tower::ServiceExt;

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: "/tmp".into(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        let unauthorized = router
            .clone()
            .oneshot(
                axum::http::Request::get("/api/identity")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), axum::http::StatusCode::NOT_FOUND);

        let response = router
            .clone()
            .oneshot(
                axum::http::Request::get("/tok/api/identity")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["hostname"], crate::anywhere::default_host_name());
        assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(body["protocol"], crate::remote::PROTOCOL_VERSION);
        assert_eq!(body["ship"]["pr"], true);
        assert!(body["ship"]["over_relay"].is_boolean());

        let unauthorized = router
            .clone()
            .oneshot(
                axum::http::Request::get("/api/diagnostics")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), axum::http::StatusCode::NOT_FOUND);

        let response = router
            .oneshot(
                axum::http::Request::get("/tok/api/diagnostics")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["host"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(body["host"]["protocol"], crate::remote::PROTOCOL_VERSION);
        assert!(body.get("resources").is_some());
        assert!(body.get("runtime").is_some());
        assert!(body.get("checks").is_some());
        let encoded = serde_json::to_string(&body).unwrap();
        for forbidden in [
            "token",
            "credential",
            "workspace",
            "prompt",
            "environment",
            "log_contents",
        ] {
            assert!(!encoded.contains(forbidden), "{forbidden} leaked");
        }
    }

    #[tokio::test]
    async fn project_browse_route_is_token_scoped_and_defaults_to_the_first_root() {
        use tower::ServiceExt;

        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("project")).unwrap();
        let canonical_root = root.path().canonicalize().unwrap();
        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: canonical_root.display().to_string(),
            project_roots: vec![canonical_root.clone()],
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let unauthorized = router
            .clone()
            .oneshot(
                axum::http::Request::get("/api/projects/browse")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), axum::http::StatusCode::NOT_FOUND);

        let response = router
            .oneshot(
                axum::http::Request::get("/tok/api/projects/browse")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["path"], canonical_root.display().to_string());
        assert_eq!(body["parent"], serde_json::Value::Null);
        assert_eq!(body["entries"][0]["name"], "project");
    }

    /// `GET /api/sessions` merges the daemon's (empty here) registry with terminal-local presence
    /// rows the store carries, flagging the latter `read_only: true`. This is the same route
    /// remote/Anywhere clients read through the tunnel (see `AnywhereTransport`'s `list_sessions`
    /// mapping) — a plain `forge` chat session with no driver task must still show up there.
    #[tokio::test]
    async fn list_sessions_merges_in_local_presence_as_read_only() {
        use tower::ServiceExt;

        let store = Arc::new(forge_store::Store::open_in_memory().unwrap());
        let local_id = store.create_session("/tmp/local-chat", "default").unwrap();
        store
            .add_message(&local_id, 0, forge_types::Role::User, "hi", None)
            .unwrap();
        store.set_session_local_live(&local_id, true).unwrap();
        store.touch_session_local_presence(&local_id, true).unwrap();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: "/tmp".into(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let response = daemon_router(state)
            .oneshot(
                axum::http::Request::get("/tok/api/sessions")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let rows = json_body(response).await;
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], local_id);
        assert_eq!(
            rows[0]["terminal"], true,
            "this daemon owns none of the session's lifecycle, wherever its input goes"
        );
        assert_eq!(
            rows[0]["read_only"], true,
            "no control channel published: the client must not offer an input box"
        );
        assert_eq!(rows[0]["busy"], true);
        assert_eq!(
            rows[0]["waiting"], false,
            "local presence never reports waiting"
        );
    }

    /// The same route, for a terminal session that DID publish a control channel: it stays
    /// `terminal` (nothing here drives its lifecycle) but stops being `read_only`, which is the
    /// single flag the apps gate their composer on. Without this the phone renders a "read-only —
    /// running in a terminal, view only" bar over a session it can now perfectly well drive.
    #[tokio::test]
    async fn a_terminal_session_with_a_control_channel_is_listed_drivable() {
        use tower::ServiceExt;

        let store = Arc::new(forge_store::Store::open_in_memory().unwrap());
        let local_id = store.create_session("/tmp/local-chat", "default").unwrap();
        store.set_session_local_live(&local_id, true).unwrap();
        store
            .set_session_local_control_url(&local_id, Some("http://127.0.0.1:45001/tok"))
            .unwrap();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: "/tmp".into(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let response = daemon_router(state)
            .oneshot(
                axum::http::Request::get("/tok/api/sessions")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let rows = json_body(response).await;
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["read_only"], false);
        assert_eq!(rows[0]["terminal"], true);
    }

    /// Defense in depth: a remote client that dials `/ws?session=<id>` for a terminal-local id
    /// (e.g. one it just saw in the fleet list) is refused with a specific, honest error — not
    /// silently accepted, and not the ambiguous "not found" a made-up id would also get.
    ///
    /// This exercises [`reject_ws_if_local_read_only`] directly rather than the full `/ws` route:
    /// `WebSocketUpgrade` extraction needs a real hyper connection to populate `OnUpgrade` (it
    /// 426s any request built by hand, headers or not — the extractor itself, not `ws_handler`'s
    /// body, gates that), so `oneshot`-driving the actual route can't reach this check. The
    /// extracted function is the one and only thing `ws_handler` consults for the decision, so
    /// testing it directly still covers the real refusal logic.
    #[test]
    fn reject_ws_if_local_read_only_refuses_a_terminal_local_session() {
        let store = forge_store::Store::open_in_memory().unwrap();
        let local_id = store.create_session("/tmp/local-chat", "default").unwrap();
        store
            .add_message(&local_id, 0, forge_types::Role::User, "hi", None)
            .unwrap();

        // Not yet marked local-live (or an id the daemon should drive itself): no rejection —
        // the registry lookup downstream is the real gate for that case.
        assert!(reject_ws_if_local_read_only(&store, &local_id).is_none());

        store.set_session_local_live(&local_id, true).unwrap();
        let rejection = reject_ws_if_local_read_only(&store, &local_id)
            .expect("a terminal-local session must be refused");
        assert_eq!(rejection.status(), axum::http::StatusCode::FORBIDDEN);

        // Cleared (clean terminal exit): the id is drivable/absent again, not read-only.
        store.set_session_local_live(&local_id, false).unwrap();
        assert!(reject_ws_if_local_read_only(&store, &local_id).is_none());

        // An unknown id must never be reported read-only (that would leak presence information
        // about ids that were never marked local-live in the first place).
        assert!(reject_ws_if_local_read_only(&store, "does-not-exist").is_none());
    }

    #[tokio::test]
    async fn workflow_library_serves_the_runs_this_workspace_actually_had() {
        use tower::ServiceExt;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".forge").join("workflows")).unwrap();
        std::fs::write(
            root.join(".forge").join("workflows").join("audit.js"),
            "export const meta = { description: 'audit the repo' };\nreturn 1;",
        )
        .unwrap();
        std::fs::write(
            root.join(".forge").join("workflows").join("unrun.js"),
            "export const meta = { description: 'never run' };\nreturn 1;",
        )
        .unwrap();

        let store = Arc::new(forge_store::Store::open_in_memory().unwrap());
        let sid = store
            .create_session(&root.display().to_string(), "default")
            .unwrap();
        let key = root.display().to_string();
        store
            .start_workflow_run("run-old", "audit", &sid, &key)
            .unwrap();
        store
            .finish_workflow_run("run-old", true, "AUDIT_OK", 2, 4, 0.25)
            .unwrap();
        store
            .start_workflow_run("run-live", "audit", &sid, &key)
            .unwrap();
        // Another project's identically-named workflow must not bleed into this history.
        let other = store.create_session("/elsewhere", "default").unwrap();
        store
            .start_workflow_run("run-other", "audit", &other, "/elsewhere")
            .unwrap();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store,
            base: "/tok".into(),
            mock: true,
            default_cwd: root.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let response = daemon_router(state)
            .oneshot(
                axum::http::Request::get("/tok/api/workflows")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(body[0]["name"], "audit");
        let runs = body[0]["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2, "only this workspace's runs: {runs:?}");
        // Newest first: the still-open run leads, with no outcome claimed for it.
        assert_eq!(runs[0]["status"], "running");
        assert_eq!(runs[0]["ok"], serde_json::Value::Null);
        assert_eq!(runs[0]["finished_at"], serde_json::Value::Null);
        assert_eq!(runs[0]["session_id"], sid);
        assert_eq!(runs[1]["status"], "ok");
        assert_eq!(runs[1]["ok"], true);
        assert_eq!(runs[1]["summary"], "AUDIT_OK");
        assert_eq!(runs[1]["phases"], 2);
        assert_eq!(runs[1]["agents"], 4);
        assert_eq!(runs[1]["cost_usd"], 0.25);

        // A workflow that has never run says so with an empty strip, not a placeholder row.
        assert_eq!(body[1]["name"], "unrun");
        assert!(body[1]["runs"].as_array().unwrap().is_empty());
    }

    #[test]
    fn generic_attention_push_fires_only_on_waiting_transition() {
        assert!(attention_became_required(false, true));
        assert!(!attention_became_required(true, true));
        assert!(!attention_became_required(true, false));
        assert!(!attention_became_required(false, false));
    }

    #[test]
    fn running_pre_enable_daemon_receives_connector_activation() {
        let (enabled, receiver) = tokio::sync::watch::channel(false);
        signal_anywhere_enable(&enabled);
        assert!(*receiver.borrow());
        // Repeated enable requests attach to the same one-shot supervisor.
        signal_anywhere_enable(&enabled);
        assert!(*receiver.borrow());
    }

    #[test]
    fn parse_temper_accepts_every_picker_name_case_insensitively() {
        use forge_types::PermissionMode;
        for (raw, expect) in [
            ("Read-only", PermissionMode::Plan),
            ("read-ONLY", PermissionMode::Plan),
            ("Ask", PermissionMode::Default),
            ("ASK", PermissionMode::Default),
            ("Auto-edit", PermissionMode::AcceptEdits),
            ("auto-EDIT", PermissionMode::AcceptEdits),
            ("Full", PermissionMode::Bypass),
            ("FULL", PermissionMode::Bypass),
            // Picker-level availability is the bar: Full parses with no extra guard here, same
            // as it's offered (unguarded) as a row by the `/mode` picker.
            ("bypass", PermissionMode::Bypass),
        ] {
            assert_eq!(parse_temper(raw), Ok(expect), "temper {raw:?}");
        }
    }

    #[test]
    fn parse_temper_rejects_unknown_value_listing_every_valid_name() {
        let err = parse_temper("yolo").unwrap_err();
        assert!(err.contains("yolo"), "{err}");
        for label in ["Read-only", "Ask", "Auto-edit", "Full"] {
            assert!(err.contains(label), "{err} missing {label}");
        }
    }

    #[test]
    fn read_daemon_token_never_creates_or_repairs_the_file() {
        let dir = std::env::temp_dir().join(format!("forge-serve-readtok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("serve-token");
        assert!(read_daemon_token_at(&path).is_err());
        assert!(!path.exists(), "a missing token is not minted");
        std::fs::write(&path, "not-hex").unwrap();
        assert!(read_daemon_token_at(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not-hex");
        let token = daemon_token_at(&path, true).unwrap();
        assert_eq!(read_daemon_token_at(&path).unwrap(), token);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_token_persists_and_rotates() {
        let dir = std::env::temp_dir().join(format!("forge-serve-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("serve-token");

        // First call mints a 32-hex token and writes it.
        let t1 = daemon_token_at(&path, false).unwrap();
        assert_eq!(t1.len(), 32);
        assert!(t1.chars().all(|c| c.is_ascii_hexdigit()));
        // Second call returns the SAME token (stable origin is the whole point).
        let t2 = daemon_token_at(&path, false).unwrap();
        assert_eq!(t1, t2, "token is stable across restarts");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(daemon_token_at(&path, false).unwrap(), t1);
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o600,
                "existing token is repaired to owner-only"
            );
        }
        // Rotation mints a fresh one and persists it.
        let t3 = daemon_token_at(&path, true).unwrap();
        assert_ne!(t1, t3, "rotate mints a new token");
        assert_eq!(daemon_token_at(&path, false).unwrap(), t3);
        // 0600 on unix: the token is the daemon's only credential.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "token file is owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serve_state_serializes_expected_shape() {
        let state = ServeState {
            pid: 12345,
            port: 7420,
            exposure: "local".to_string(),
            base_url: "http://127.0.0.1:7420/abc123".to_string(),
            token: "abc123".to_string(),
            started_at: 1_700_000_000,
            store_path: None,
        };
        let parsed: serde_json::Value = serde_json::from_str(&state.to_json()).unwrap();
        assert_eq!(parsed["pid"], 12345);
        assert_eq!(parsed["port"], 7420);
        assert_eq!(parsed["exposure"], "local");
        assert_eq!(parsed["base_url"], "http://127.0.0.1:7420/abc123");
        assert_eq!(parsed["token"], "abc123");
        assert_eq!(parsed["started_at"], 1_700_000_000);
    }

    #[tokio::test]
    async fn fleet_subscribers_observe_registry_invalidations() {
        let registry = SessionRegistry::new();
        let mut subscriber = registry.subscribe_fleet();
        assert_eq!(*subscriber.borrow(), 0);
        registry.notify_fleet();
        subscriber.changed().await.unwrap();
        assert_eq!(*subscriber.borrow_and_update(), 1);
        registry.notify_fleet();
        subscriber.changed().await.unwrap();
        assert_eq!(*subscriber.borrow_and_update(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drain_timeout_records_daemon_shutdown_instead_of_stale_success() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FORGE_DB", dir.path().join("drain-test.db"));

        let registry = SessionRegistry::new();
        let store = forge_store::Store::open_in_memory().unwrap();
        let handle = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: dir.path().display().to_string(),
                    worktree: None,
                    title: "drain-test".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    push: None,
                    apns: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                })
                .await
                .unwrap(),
                &store,
            )
            .await;
        handle
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "mock:write please".into(),
                attachments: None,
            })
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !handle.snapshot_rx.borrow().snapshot.busy {
            assert!(
                tokio::time::Instant::now() < deadline,
                "mock turn never became busy"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        drain_sessions(&registry, std::time::Duration::ZERO).await;

        let snapshot = handle.snapshot_rx.borrow().snapshot.clone();
        assert!(registry.is_draining());
        assert!(!snapshot.busy);
        assert_eq!(snapshot.last_turn_outcome.as_deref(), Some("interrupted"));
        assert_eq!(
            snapshot.last_stop_reason.as_deref(),
            Some("daemon_shutdown")
        );
    }

    #[test]
    fn serve_state_writes_0600_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("forge-serve-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("serve-state.json");
        let state = ServeState {
            pid: std::process::id(),
            port: 7452,
            exposure: "anywhere".to_string(),
            base_url: "https://example.trycloudflare.com/deadbeef".to_string(),
            token: "deadbeef".to_string(),
            started_at: 1_700_000_001,
            store_path: Some("/data/forge.db".to_string()),
        };
        write_state_at(&path, &state).unwrap();
        let read_back: ServeState =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(read_back, state);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "state file is owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_state_reports_cleanup_failure() {
        let dir = tempfile::tempdir().expect("tempdir");

        let error = remove_state_at(dir.path()).expect_err("directory cannot be removed as a file");

        assert!(
            error.to_string().contains("removing daemon state"),
            "unexpected error: {error:?}"
        );
    }

    /// The daemon's core promises, end to end over REAL driver tasks (offline mock provider,
    /// isolated FORGE_DB): registry create/list/archive; two sessions driven CONCURRENTLY over
    /// separate handles with zero cross-talk; sessions keep running with zero clients attached
    /// (nothing ever connects a WS here — input goes straight down each handle's queue); the
    /// per-session event log answers replay like the single-session server's; and archiving
    /// stops the driver + hides the session while keeping its history.
    /// Serializes the tests that point `FORGE_DB` at a scratch database — the env var is
    /// process-wide, so two such tests running in parallel would race each other's stores.
    pub(crate) static FORGE_DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_sessions_are_isolated_and_survive_zero_clients() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // NEVER the real store: everything below writes sessions/messages.
        std::env::set_var("FORGE_DB", dir.join("serve-test.db"));

        let registry = SessionRegistry::new();
        let cwd = dir.display().to_string();
        let mk = |title: &str| DriverSpec {
            cwd: cwd.clone(),
            worktree: None,
            title: title.to_string(),
            mock: true,
            model: None,
            resume: None,
            temper: None,
            push: None,
            apns: None,
            registry: None,
            dispatch_coordinator: false,
            dispatch_worker: false,
        };
        let store_handle = forge_store::Store::open_in_memory().unwrap();
        let a = registry
            .insert(
                spawn_session_driver(mk("alpha")).await.unwrap(),
                &store_handle,
            )
            .await;
        let b = registry
            .insert(
                spawn_session_driver(mk("beta")).await.unwrap(),
                &store_handle,
            )
            .await;
        assert_ne!(a.session_id, b.session_id);
        assert_eq!(registry.all().await.len(), 2, "both sessions listed");

        // Drive both concurrently over their own handles.
        a.input_tx
            .send(remote::RemoteInput::Prompt {
                text: "alpha-marker task".into(),
                attachments: None,
            })
            .await
            .unwrap();
        b.input_tx
            .send(remote::RemoteInput::Prompt {
                text: "beta-marker task".into(),
                attachments: None,
            })
            .await
            .unwrap();

        async fn wait_done(h: &SessionDriverHandle, needle: &str) -> remote::Snapshot {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let s = h.snapshot_rx.borrow().snapshot.clone();
                if !s.busy && s.transcript.join("\n").contains(needle) {
                    return s;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for {needle:?}; snapshot: {s:?}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
        let sa = wait_done(&a, "alpha-marker").await;
        let sb = wait_done(&b, "beta-marker").await;
        // Isolation: neither session's stream carries the other's turn.
        assert!(!sa.transcript.join("\n").contains("beta-marker"));
        assert!(!sb.transcript.join("\n").contains("alpha-marker"));
        assert_eq!(sa.session_id, a.session_id);
        assert_eq!(sb.session_id, b.session_id);
        // v6 identity fields ride in every frame.
        assert_eq!(sa.title, "alpha");
        assert_eq!(sb.title, "beta");
        assert_eq!(sa.cwd, cwd);

        // Zero clients: no WS was ever attached, and the watch receiver we hold is passive —
        // the session still accepts + completes another turn.
        a.input_tx
            .send(remote::RemoteInput::Prompt {
                text: "second-marker follow-up".into(),
                attachments: None,
            })
            .await
            .unwrap();
        let sa2 = wait_done(&a, "second-marker").await;
        assert!(sa2.revision > sa.revision, "state kept advancing");
        // The event log can replay the frames a disconnected client missed.
        let replayed = a
            .events
            .lock()
            .unwrap()
            .replay_after(sa.revision)
            .expect("gap is fillable from the ring");
        assert!(
            replayed.iter().any(|s| s.snapshot.revision == sa2.revision),
            "replay covers the missed frames"
        );

        // Archive beta: driver stops, session is hidden from lists, history survives.
        let store = crate::open_store().unwrap();
        let removed = registry.remove(&b.session_id).await.expect("beta present");
        removed.shutdown();
        store.archive_session(&b.session_id).unwrap();
        if let Ok(h) = Arc::try_unwrap(removed) {
            h.join(std::time::Duration::from_secs(5)).await;
        }
        assert_eq!(registry.all().await.len(), 1, "beta removed from registry");
        assert!(store.session_archived(&b.session_id).unwrap());
        let listed: Vec<String> = store
            .list_sessions()
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert!(!listed.contains(&b.session_id), "archived → hidden");
        assert!(listed.contains(&a.session_id), "alpha still listed");
        assert!(
            !store.load_messages(&b.session_id).unwrap().is_empty(),
            "archive hides, never deletes"
        );
        // The archived driver's last frame tells clients to stop reconnecting. The driver winds
        // down asynchronously (it notices shutdown on its next loop tick, then runs SessionEnd
        // hooks before the final broadcast) — and the `Arc::try_unwrap` join above is skipped
        // whenever the test still holds its own handle clone — so poll instead of racing it
        // (observed flaky on contended CI runners).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !b.snapshot_rx.borrow().snapshot.closed {
            assert!(
                std::time::Instant::now() < deadline,
                "final closed frame never arrived"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `DriverSpec::temper` reaches the session through the same [`forge_core::Session::
    /// set_temper`] setter `picker_accept` calls for `PickerKind::Tempers` — including `Full`
    /// (Bypass), which the `/mode` picker offers unguarded, so the API applies it the same way
    /// with no extra confirmation layered on top.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn driver_spec_temper_sets_the_session_permission_mode() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-temper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("temper-test.db"));

        let handle = spawn_session_driver(DriverSpec {
            cwd: dir.display().to_string(),
            worktree: None,
            title: "temper-e2e".into(),
            mock: true,
            model: None,
            resume: None,
            temper: Some(forge_types::PermissionMode::Bypass),
            push: None,
            apns: None,
            registry: None,
            dispatch_coordinator: false,
            dispatch_worker: false,
        })
        .await
        .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let temper = handle.snapshot_rx.borrow().snapshot.temper.clone();
            if temper == "Full" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "temper never applied — last seen {temper:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        handle.shutdown();
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fork_can_pin_a_different_model_effort_and_temper_without_touching_the_source() {
        use tower::ServiceExt;

        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("fork-api.db"));
        let store = Arc::new(crate::open_store().unwrap());
        let registry = Arc::new(SessionRegistry::new());
        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: vec![dir.clone()],
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        let source = json_body(
            router
                .clone()
                .oneshot(post_json_req(
                    "/api/sessions",
                    serde_json::json!({ "cwd": &dir, "title": "source" }),
                ))
                .await
                .unwrap(),
        )
        .await;
        let source_id = source["id"].as_str().unwrap().to_string();

        let bad = router
            .clone()
            .oneshot(post_json_req(
                &format!("/api/sessions/{source_id}/fork"),
                serde_json::json!({ "at_seq": 0, "temper": "nonsense" }),
            ))
            .await
            .unwrap();
        assert_eq!(bad.status(), axum::http::StatusCode::BAD_REQUEST);

        let forked = router
            .clone()
            .oneshot(post_json_req(
                &format!("/api/sessions/{source_id}/fork"),
                serde_json::json!({
                    "at_seq": 0,
                    "model": "anthropic::claude-sonnet-5-5",
                    "effort": "high",
                    "temper": "Auto-edit",
                    "title": "try another model",
                }),
            ))
            .await
            .unwrap();
        let forked_status = forked.status();
        let forked = json_body(forked).await;
        assert_eq!(forked_status, axum::http::StatusCode::OK, "{forked}");
        let child_id = forked["id"].as_str().unwrap().to_string();
        assert_ne!(child_id, source_id);
        assert_eq!(forked["title"], "try another model");
        assert_eq!(
            store.session_pinned_model(&child_id).unwrap().as_deref(),
            Some("anthropic::claude-sonnet-5-5")
        );
        assert_eq!(
            store.session_pinned_effort(&child_id).unwrap().as_deref(),
            Some("high")
        );
        assert_eq!(store.session_pinned_model(&source_id).unwrap(), None);
        assert!(
            registry.get(&source_id).await.is_some(),
            "source keeps running"
        );

        for handle in registry.all().await {
            handle.shutdown();
        }
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_session_permission_mode_create_list_set_and_validate() {
        use tower::ServiceExt;

        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FORGE_DB", dir.path().join("mode-api.db"));
        std::env::set_var("FORGE_PERMISSION_MODE", "plan");

        let store = Arc::new(forge_store::Store::open_in_memory().unwrap());
        let registry = Arc::new(SessionRegistry::new());
        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store,
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.path().display().to_string(),
            project_roots: vec![dir.path().to_path_buf()],
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        let unknown = router
            .clone()
            .oneshot(post_json_req(
                "/api/sessions",
                serde_json::json!({ "workspace": dir.path() }),
            ))
            .await
            .unwrap();
        assert_eq!(unknown.status(), axum::http::StatusCode::BAD_REQUEST);
        assert!(json_body(unknown).await["error"]
            .as_str()
            .unwrap()
            .contains("workspace"));

        let explicit = router
            .clone()
            .oneshot(post_json_req(
                "/api/sessions",
                serde_json::json!({
                    "cwd": dir.path(),
                    "permission_mode": "bypass",
                    "title": "explicit"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(explicit.status(), axum::http::StatusCode::OK);
        let explicit = json_body(explicit).await;
        assert_eq!(explicit["cwd"], dir.path().display().to_string());
        let explicit_id = explicit["id"].as_str().unwrap().to_string();

        let omitted = router
            .clone()
            .oneshot(post_json_req(
                "/api/sessions",
                serde_json::json!({ "title": "omitted" }),
            ))
            .await
            .unwrap();
        assert_eq!(omitted.status(), axum::http::StatusCode::OK);
        let omitted = json_body(omitted).await;
        assert_eq!(omitted["cwd"], dir.path().display().to_string());
        let omitted_id = omitted["id"].as_str().unwrap().to_string();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let response = router
                .clone()
                .oneshot(
                    axum::http::Request::get("/tok/api/sessions")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let rows = json_body(response).await;
            let mode_for = |id: &str| {
                rows.as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["id"] == id)
                    .and_then(|row| row["permission_mode"].as_str())
                    .map(str::to_string)
            };
            if mode_for(&explicit_id).as_deref() == Some("bypass")
                && mode_for(&omitted_id).as_deref() == Some("plan")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "session modes not projected: {rows}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let changed = router
            .clone()
            .oneshot(post_json_req(
                &format!("/api/sessions/{explicit_id}/mode"),
                serde_json::json!({ "mode": "accept-edits" }),
            ))
            .await
            .unwrap();
        assert_eq!(changed.status(), axum::http::StatusCode::OK);
        assert_eq!(json_body(changed).await["permission_mode"], "accept-edits");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let current = registry
                .get(&explicit_id)
                .await
                .unwrap()
                .snapshot_rx
                .borrow()
                .snapshot
                .permission_mode
                .clone();
            if current == "accept-edits" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "mode change not projected"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let invalid = router
            .clone()
            .oneshot(post_json_req(
                "/api/sessions",
                serde_json::json!({ "mode": "reckless" }),
            ))
            .await
            .unwrap();
        assert_eq!(invalid.status(), axum::http::StatusCode::BAD_REQUEST);
        assert!(json_body(invalid).await["error"]
            .as_str()
            .unwrap()
            .contains("valid values"));

        for handle in registry.all().await {
            handle.shutdown();
        }
        std::env::remove_var("FORGE_PERMISSION_MODE");
        std::env::remove_var("FORGE_DB");
    }

    /// Worktree-backed session create: the worktree exists on disk, is a real git worktree of
    /// the repo, and the driver session runs inside it (cwd + snapshot.worktree agree).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn worktree_session_create_makes_a_real_worktree() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("serve-wt.db"));
        // A tiny real repo with one commit (worktrees branch from HEAD).
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(dir.join("README.md"), "hi\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);

        assert!(forge_core::worktree::is_git_repo(&dir));
        let wt_id = forge_types::new_id().chars().take(12).collect::<String>();
        let guard = forge_core::worktree::WorktreeGuard::create(&dir, &wt_id).unwrap();
        let wt_path = guard.path().display().to_string();
        std::mem::forget(guard); // daemon semantics: the worktree outlives the handle

        let handle = spawn_session_driver(DriverSpec {
            cwd: wt_path.clone(),
            worktree: Some(wt_path.clone()),
            title: "wt".into(),
            mock: true,
            model: None,
            resume: None,
            temper: None,
            push: None,
            apns: None,
            registry: None,
            dispatch_coordinator: false,
            dispatch_worker: false,
        })
        .await
        .unwrap();
        assert!(std::path::Path::new(&wt_path).join(".git").exists());
        handle
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "hello worktree".into(),
                attachments: None,
            })
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let snap = loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            if !s.busy && !s.transcript.is_empty() {
                break s;
            }
            assert!(std::time::Instant::now() < deadline, "turn never finished");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(snap.worktree.as_deref(), Some(wt_path.as_str()));
        assert_eq!(snap.cwd, wt_path);
        // The store row remembers the worktree (survives daemon restarts).
        let store = crate::open_store().unwrap();
        assert_eq!(
            store
                .session_worktree(&handle.session_id)
                .unwrap()
                .as_deref(),
            Some(wt_path.as_str())
        );
        handle.shutdown();
        handle.join(std::time::Duration::from_secs(5)).await;
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pressure_state(repo: &std::path::Path) -> Arc<DaemonState> {
        Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: repo.display().to_string(),
            project_roots: vec![repo.to_path_buf()],
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        })
    }

    async fn call(
        router: &Router,
        request: axum::http::Request<axum::body::Body>,
    ) -> (axum::http::StatusCode, serde_json::Value) {
        use tower::ServiceExt;
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    fn json_post(path: &str, body: serde_json::Value) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::post(path)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    }

    /// Host pressure end to end on the daemon routes: under the hard floor a worktree session is
    /// refused with the reclaim offer and nothing is created; under only the warn threshold it is
    /// created with the warning; the reclaim routes answer for known workspaces only.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn low_disk_warns_then_refuses_new_worktree_sessions_with_a_reclaim_offer() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-press-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let repo = dir.join("repo").canonicalize().unwrap();
        let _git = init_repo(&repo, &[("README.md", "hi\n")]);
        std::env::set_var("FORGE_DB", dir.join("press.db"));
        let old_xdg = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
        let state = pressure_state(&repo);
        let router = daemon_router(state.clone());
        let create = || {
            json_post(
                "/tok/api/sessions",
                serde_json::json!({ "cwd": repo, "worktree": true }),
            )
        };

        // Every filesystem reads as full: below the floor.
        for key in [
            "FORGE_PRESSURE__DISK_WARN_FREE_PERCENT",
            "FORGE_PRESSURE__DISK_FLOOR_FREE_PERCENT",
        ] {
            std::env::set_var(key, "100");
        }
        let (status, body) = call(&router, create()).await;
        assert_eq!(
            status,
            axum::http::StatusCode::INSUFFICIENT_STORAGE,
            "{body}"
        );
        assert_eq!(body["code"], "host_disk_floor");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("reclaim"),
            "{body}"
        );
        assert_eq!(body["pressure"]["level"], "floor");
        assert!(body["pressure"]["reclaimable_bytes"].is_u64(), "{body}");
        assert!(
            !repo.join(".forge/worktrees").exists(),
            "nothing was created"
        );

        // Only the warn threshold: created, with the warning attached.
        std::env::set_var("FORGE_PRESSURE__DISK_FLOOR_FREE_PERCENT", "0");
        std::env::set_var("FORGE_PRESSURE__DISK_FLOOR_FREE_GB", "0");
        let (status, body) = call(&router, create()).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["pressure"]["level"], "warn");
        assert!(body["worktree"].as_str().is_some());

        // Plenty of room: no warning at all.
        std::env::set_var("FORGE_PRESSURE__DISK_WARN_FREE_PERCENT", "0");
        std::env::set_var("FORGE_PRESSURE__DISK_WARN_FREE_GB", "0");
        let (status, body) = call(&router, create()).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(body["pressure"].is_null(), "{body}");

        // The reclaim offer: a preview for a known workspace, a refusal for any other path.
        let (status, body) = call(
            &router,
            axum::http::Request::get(format!("/tok/api/host/pressure?cwd={}", repo.display()))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(body["reclaimable_bytes"].is_u64(), "{body}");
        let (status, _) = call(
            &router,
            axum::http::Request::get("/tok/api/host/pressure?cwd=/etc")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
        let (status, body) = call(
            &router,
            json_post("/tok/api/host/reclaim", serde_json::json!({ "cwd": repo })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(
            body["removed"], 0,
            "live sessions' worktrees are never reclaimed"
        );

        for handle in state.registry.all().await {
            handle.shutdown();
            handle.join(std::time::Duration::from_secs(5)).await;
        }
        for key in [
            "FORGE_PRESSURE__DISK_WARN_FREE_PERCENT",
            "FORGE_PRESSURE__DISK_FLOOR_FREE_PERCENT",
            "FORGE_PRESSURE__DISK_WARN_FREE_GB",
            "FORGE_PRESSURE__DISK_FLOOR_FREE_GB",
            "FORGE_DB",
        ] {
            std::env::remove_var(key);
        }
        match old_xdg {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A minimal real git repo under `dir` with one commit of `files`, returning a `git` runner.
    fn init_repo(dir: &std::path::Path, files: &[(&str, &str)]) -> impl Fn(&[&str]) + use<> {
        let d = dir.to_path_buf();
        let git = move |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&d)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-q"]);
        for (name, content) in files {
            std::fs::write(dir.join(name), content).unwrap();
        }
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        git
    }

    /// Spawn a mock worktree-backed session (leaked guard, daemon semantics) and register it.
    async fn spawn_worktree_session(
        registry: &SessionRegistry,
        repo: &std::path::Path,
    ) -> (Arc<SessionDriverHandle>, String) {
        let wt_id = forge_types::new_id().chars().take(12).collect::<String>();
        let guard = forge_core::worktree::WorktreeGuard::create(repo, &wt_id).unwrap();
        let wt_path = guard.path().display().to_string();
        std::mem::forget(guard);
        let store_handle = forge_store::Store::open_in_memory().unwrap();
        let handle = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: wt_path.clone(),
                    worktree: Some(wt_path.clone()),
                    title: "wt".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    push: None,
                    apns: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                })
                .await
                .unwrap(),
                &store_handle,
            )
            .await;
        (handle, wt_path)
    }

    fn post_req(base_and_path: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::post(base_and_path)
            .body(axum::body::Body::empty())
            .unwrap()
    }

    fn post_json_req(path: &str, body: serde_json::Value) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::post(format!("/tok{path}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    }

    async fn json_body(resp: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    }

    /// The HTTP half of interrupt: the route exists, answers, and leaves the session in the fleet.
    /// It does NOT drive a turn — an idle session has no turn to end, so asserting a stop reason
    /// here would assert nothing. That the interrupt actually aborts a running turn and reports
    /// `Interrupted` is covered at the driver, where a turn can be held open:
    /// `cli::commands::run::driver::tests::aborting_a_busy_turn_does_not_retain_a_previous_success`.
    ///
    /// Before this route existed, an HTTP client could only stop a running turn by ending the
    /// session. `--steer` is not a substitute: it lands at the next TURN boundary, which a session
    /// stuck in a tool loop never reaches.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupt_route_answers_and_leaves_the_session_in_the_fleet() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("forge-serve-interrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("interrupt.db"));

        let store = Arc::new(crate::open_store().unwrap());
        let registry = Arc::new(SessionRegistry::new());
        let live = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: dir.display().to_string(),
                    worktree: None,
                    title: "interruptible".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    push: None,
                    apns: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                })
                .await
                .unwrap(),
                &store,
            )
            .await;

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        let response = router
            .clone()
            .oneshot(post_req(&format!(
                "/tok/api/sessions/{}/interrupt",
                live.session_id
            )))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(
            json_body(response).await["interrupted"],
            false,
            "an idle session had nothing to interrupt"
        );

        // The session is still in the fleet: an interrupt ends a turn, not the session.
        assert!(registry.get(&live.session_id).await.is_some());

        let missing = router
            .oneshot(post_req("/tok/api/sessions/does-not-exist/interrupt"))
            .await
            .unwrap();
        assert_eq!(missing.status(), axum::http::StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_search_and_lifecycle_routes_cover_running_and_past_sessions() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!(
            "forge-serve-session-lifecycle-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("lifecycle.db"));

        let store = Arc::new(crate::open_store().unwrap());
        let past_id = store
            .create_session(dir.to_str().unwrap(), "default")
            .unwrap();
        store.set_session_title(&past_id, "Past original").unwrap();
        store
            .add_message(
                &past_id,
                0,
                forge_types::Role::User,
                "shared needle in persisted history",
                None,
            )
            .unwrap();

        let registry = Arc::new(SessionRegistry::new());
        let live = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: dir.display().to_string(),
                    worktree: None,
                    title: "Running original".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    push: None,
                    apns: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                })
                .await
                .unwrap(),
                &store,
            )
            .await;
        store
            .add_message(
                &live.session_id,
                0,
                forge_types::Role::User,
                "shared needle in a live session",
                None,
            )
            .unwrap();

        let blocked_id = store
            .create_session(dir.to_str().unwrap(), "default")
            .unwrap();
        store
            .add_message(
                &blocked_id,
                0,
                forge_types::Role::User,
                "worktree owner",
                None,
            )
            .unwrap();
        let existing_worktree = dir.join("managed-worktree");
        std::fs::create_dir_all(&existing_worktree).unwrap();
        store
            .set_session_worktree(&blocked_id, existing_worktree.to_str().unwrap())
            .unwrap();

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        let response = router
            .clone()
            .oneshot(
                axum::http::Request::get("/tok/api/sessions/search?q=shared%20needle&limit=1000")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let rows = json_body(response).await;
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|row| row["id"] == live.session_id && row["running"] == true));
        assert!(rows
            .iter()
            .any(|row| row["id"] == past_id && row["match_source"] == "message"));

        let patch = |id: &str, title: &str| {
            axum::http::Request::builder()
                .method(axum::http::Method::PATCH)
                .uri(format!("/tok/api/sessions/{id}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({ "title": title }).to_string(),
                ))
                .unwrap()
        };
        let response = router
            .clone()
            .oneshot(patch(&live.session_id, "Running renamed"))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(live.title(), "Running renamed");
        assert_eq!(
            store.session_title(&live.session_id).unwrap().as_deref(),
            Some("Running renamed")
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if live.snapshot_rx.borrow().snapshot.title == "Running renamed" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("renamed title must reach the live session snapshot");

        let response = router
            .clone()
            .oneshot(
                axum::http::Request::delete(format!("/tok/api/sessions/{}", live.session_id))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);

        let response = router
            .clone()
            .oneshot(post_req(&format!(
                "/tok/api/sessions/{}/archive",
                live.session_id
            )))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(registry.get(&live.session_id).await.is_none());
        assert!(store.session_archived(&live.session_id).unwrap());

        let response = router
            .clone()
            .oneshot(patch(&past_id, "Past renamed"))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let response = router
            .clone()
            .oneshot(post_req(&format!("/tok/api/sessions/{past_id}/archive")))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(store.session_archived(&past_id).unwrap());

        let response = router
            .clone()
            .oneshot(
                axum::http::Request::delete(format!("/tok/api/sessions/{blocked_id}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);

        let response = router
            .oneshot(
                axum::http::Request::delete(format!("/tok/api/sessions/{past_id}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(!store.session_exists(&past_id).unwrap());
        assert!(store.load_all_messages(&past_id).unwrap().is_empty());

        drop(live);
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `POST /api/sessions/{id}/message` (the `forge send` / bridge `message_session` transport):
    /// an unknown target 404s; a live target is delivered immediately (the pending row is marked
    /// delivered); and — the persistence promise (forge-store migration 25) — a message enqueued
    /// for a target that ISN'T live yet stays pending until that session (re)joins the registry,
    /// exactly what happens across a real `forge serve` restart via `resurrect_fleet`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fleet_message_delivers_live_and_survives_until_the_target_rejoins() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("forge-serve-fleet-msg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("fleet-msg.db"));

        let store = Arc::new(crate::open_store().unwrap());
        let registry = Arc::new(SessionRegistry::new());
        let target = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: dir.display().to_string(),
                    worktree: None,
                    title: "target".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    push: None,
                    apns: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                })
                .await
                .unwrap(),
                &store,
            )
            .await;

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        let post_message = |target: &str, text: &str, mode: &str| {
            axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri(format!("/tok/api/sessions/{target}/message"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({ "text": text, "mode": mode, "sender_kind": "cli" })
                        .to_string(),
                ))
                .unwrap()
        };

        // Unknown target: 404, and nothing is persisted for it.
        let response = router
            .clone()
            .oneshot(post_message("no-such-session", "hi", "follow_up"))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);

        // A live (idle) target: delivered immediately — handed to its input queue and marked
        // delivered in the same request, so nothing is left pending.
        let response = router
            .clone()
            .oneshot(post_message(&target.session_id, "hello there", "follow_up"))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(store
            .pending_fleet_messages_for(&target.session_id)
            .unwrap()
            .is_empty());

        let response = router
            .clone()
            .oneshot(post_message(&target.session_id, "urgent", "steer"))
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(store
            .pending_fleet_messages_for(&target.session_id)
            .unwrap()
            .is_empty());

        // Persistence across a restart: a message enqueued for a session id that ISN'T in THIS
        // registry yet (simulating a daemon that hasn't resurrected it — or hasn't even restarted
        // — since the message was queued) stays pending...
        let offline_id = store
            .create_session(&dir.display().to_string(), "Default")
            .unwrap();
        store
            .enqueue_fleet_message(
                &forge_types::new_id(),
                "cli",
                None,
                "cli",
                &offline_id,
                "still here?",
                "follow_up",
            )
            .unwrap();
        assert_eq!(
            store.pending_fleet_messages_for(&offline_id).unwrap().len(),
            1
        );

        // ...until that session (re)joins the registry — exactly what `resurrect_fleet` does on a
        // real restart (via `create_session { resume: Some(id) }`) — at which point
        // `SessionRegistry::insert` drains the backlog for it.
        let resurrected = spawn_session_driver(DriverSpec {
            cwd: dir.display().to_string(),
            worktree: None,
            title: "resurrected".into(),
            mock: true,
            model: None,
            resume: Some(offline_id.clone()),
            temper: None,
            push: None,
            apns: None,
            registry: None,
            dispatch_coordinator: false,
            dispatch_worker: false,
        })
        .await
        .unwrap();
        assert_eq!(resurrected.session_id, offline_id);
        registry.insert(resurrected, &store).await;
        assert!(store
            .pending_fleet_messages_for(&offline_id)
            .unwrap()
            .is_empty());

        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clean worktree merge: the branch's new file applies onto the base tree (staged), and the
    /// worktree directory + branch are removed. Runs over the REAL router + a REAL driver.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn worktree_merge_clean_applies_and_removes() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("merge.db"));
        let git = init_repo(&dir, &[("README.md", "hi\n")]);
        // The commit route runs git as the daemon would, so the repo needs its own identity: a CI
        // runner has no global one.
        git(&["config", "user.name", "t"]);
        git(&["config", "user.email", "t@t"]);

        let registry = Arc::new(SessionRegistry::new());
        let (handle, wt_path) = spawn_worktree_session(&registry, &dir).await;
        // A brand-new file in the worktree — the change we expect to see merged back.
        std::fs::write(
            std::path::Path::new(&wt_path).join("added.txt"),
            "from worktree\n",
        )
        .unwrap();

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(crate::open_store().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        state
            .store
            .set_session_worktree(&handle.session_id, &wt_path)
            .unwrap();
        let router = daemon_router(state);
        let resp = router
            .clone()
            .oneshot(post_req(&format!(
                "/tok/api/sessions/{}/merge",
                handle.session_id
            )))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::OK,
            "clean merge is 200"
        );
        let j = json_body(resp).await;
        assert_eq!(j["merged"], true);
        let base = j["base"].as_str().expect("merge reports the base repo");
        assert_eq!(
            std::fs::canonicalize(base).unwrap(),
            std::fs::canonicalize(&dir).unwrap()
        );
        // The change landed in the base tree, staged for review, not committed.
        assert!(
            dir.join("added.txt").exists(),
            "merged file is in the base tree"
        );
        let staged = std::process::Command::new("git")
            .args([
                "-C",
                dir.to_str().unwrap(),
                "diff",
                "--cached",
                "--name-only",
            ])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&staged.stdout).contains("added.txt"),
            "the merged change is staged"
        );
        // The deleted worktree no longer hides the staged merge from the git dock: status and
        // commit resolve to the base repo.
        let status = router
            .clone()
            .oneshot(
                axum::http::Request::get(format!(
                    "/tok/api/git/status?session={}",
                    handle.session_id
                ))
                .body(axum::body::Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(status.status(), axum::http::StatusCode::OK);
        assert!(
            json_body(status).await.to_string().contains("added.txt"),
            "staged file listed from the base repo"
        );
        let commit = router
            .clone()
            .oneshot(post_json_req(
                "/api/git/commit",
                serde_json::json!({"session": handle.session_id, "message": "merge work"}),
            ))
            .await
            .unwrap();
        let commit_status = commit.status();
        let commit_body = json_body(commit).await;
        assert_eq!(
            commit_status,
            axum::http::StatusCode::OK,
            "commit of the merged change failed: {commit_body}"
        );
        let staged_after = std::process::Command::new("git")
            .args([
                "-C",
                dir.to_str().unwrap(),
                "diff",
                "--cached",
                "--name-only",
            ])
            .output()
            .unwrap();
        assert!(
            staged_after.stdout.is_empty(),
            "commit consumed the staged merge"
        );
        let log = std::process::Command::new("git")
            .args(["-C", dir.to_str().unwrap(), "log", "-1", "--format=%s"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "merge work");
        // Worktree + branch are gone.
        assert!(
            !std::path::Path::new(&wt_path).exists(),
            "worktree dir removed"
        );
        let branch = worktree_repo_and_branch(&wt_path).unwrap().1;
        let exists = std::process::Command::new("git")
            .args([
                "-C",
                dir.to_str().unwrap(),
                "rev-parse",
                "--verify",
                &branch,
            ])
            .output()
            .unwrap();
        assert!(!exists.status.success(), "branch removed after clean merge");
        // Idempotent-ish: a second merge on the now-unknown session is a 404, never a panic.
        let resp = router
            .oneshot(post_req(&format!(
                "/tok/api/sessions/{}/merge",
                handle.session_id
            )))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Set up a repo plus a session-style worktree on its own branch, let `edit` change the
    /// worktree, and run the merge sequence directly.
    fn merge_with(
        tag: &str,
        edit: impl Fn(&std::path::Path),
    ) -> (std::path::PathBuf, MergeOutcome) {
        let dir = std::env::temp_dir().join(format!("forge-merge-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = init_repo(&repo, &[("README.md", "hi\n"), ("target.txt", "t\n")]);
        std::fs::write(repo.join("logo.bin"), [0u8, 159, 146, 150, 0, 1, 2]).unwrap();
        git(&["add", "logo.bin"]);
        git(&["commit", "-qm", "binary"]);
        let wt = dir.join("wt");
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "forge/merge-test",
            wt.to_str().unwrap(),
        ]);
        edit(&wt);
        let outcome = run_merge(&repo, wt.to_str().unwrap(), "forge/merge-test");
        (dir, outcome)
    }

    /// A bare origin with `main`, the user's checkout (`mine`) and a clone (`other`) that pushes
    /// three commits (one adds `up.txt`) the checkout has not pulled. A session worktree is cut
    /// from the fetched `origin/main` tip, as a fresh-base daemon session is.
    fn stale_checkout_with_fresh_session(
    ) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let run = |cwd: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        let seed = root.join("seed");
        std::fs::create_dir(&seed).unwrap();
        let _ = init_repo(&seed, &[("README.md", "hi\n")]);
        run(&seed, &["branch", "-M", "main"]);
        run(&root, &["clone", "-q", "--bare", "seed", "origin.git"]);
        run(&root, &["clone", "-q", "origin.git", "mine"]);
        run(&root, &["clone", "-q", "origin.git", "other"]);
        let (mine, other) = (root.join("mine"), root.join("other"));
        std::fs::write(other.join("up.txt"), "one\n").unwrap();
        run(&other, &["add", "."]);
        run(&other, &["commit", "-qm", "up"]);
        for n in ["a", "b"] {
            std::fs::write(other.join(n), n).unwrap();
            run(&other, &["add", "."]);
            run(&other, &["commit", "-qm", n]);
        }
        run(&other, &["push", "-q", "origin", "main"]);
        run(&mine, &["fetch", "-q", "origin"]);
        let wt = root.join("wt");
        run(
            &mine,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "forge/fresh",
                wt.to_str().unwrap(),
                "origin/main",
            ],
        );
        std::fs::write(wt.join("up.txt"), "one\nmine\n").unwrap();
        (dir, mine, wt)
    }

    #[test]
    fn a_stale_checkout_on_the_default_branch_is_reported_behind_never_fast_forwarded() {
        let (_dir, mine, wt) = stale_checkout_with_fresh_session();
        let before = git_stdout(&mine, &["rev-parse", "HEAD"]).unwrap();
        let (outcome, note) = run_merge_noted(&mine, wt.to_str().unwrap(), "forge/fresh");
        let MergeOutcome::BaseBehind(msg) = outcome else {
            panic!("expected a base-behind refusal");
        };
        assert!(
            msg.contains("3 commit(s) behind") && msg.contains("pull, then merge"),
            "{msg}"
        );
        assert!(note.is_none());
        assert_eq!(git_stdout(&mine, &["rev-parse", "HEAD"]).unwrap(), before);
        assert!(!mine.join("up.txt").exists());
        assert!(!mine.join("a").exists());
    }

    #[test]
    fn a_fresh_base_session_is_refused_when_the_stale_checkout_is_on_another_branch() {
        let (_dir, mine, wt) = stale_checkout_with_fresh_session();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(&mine)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["checkout", "-q", "-b", "side"]);
        let before = git_stdout(&mine, &["rev-parse", "HEAD"]).unwrap();
        let (outcome, _) = run_merge_noted(&mine, wt.to_str().unwrap(), "forge/fresh");
        let MergeOutcome::BaseBehind(msg) = outcome else {
            panic!("expected a base-behind refusal");
        };
        assert!(
            msg.contains("3 commit(s) behind") && msg.contains("pull, then merge"),
            "{msg}"
        );
        assert_eq!(git_stdout(&mine, &["rev-parse", "HEAD"]).unwrap(), before);
        assert!(!mine.join("up.txt").exists());
    }

    #[test]
    fn index_refusals_from_git_apply_are_conflicts_not_server_errors() {
        let stderr =
            "error: up.txt: does not exist in index\nerror: new.txt: already exists in index\n";
        assert_eq!(parse_apply_conflicts(stderr), vec!["up.txt", "new.txt"]);
    }

    #[test]
    fn the_dirty_base_check_fails_closed_when_git_cannot_answer() {
        let not_a_repo = tempfile::tempdir().unwrap();
        assert!(base_dirty_tracked(not_a_repo.path()).is_err());
        let repo = tempfile::tempdir().unwrap();
        let _ = init_repo(repo.path(), &[("a.txt", "a\n")]);
        assert_eq!(
            base_dirty_tracked(repo.path()).unwrap(),
            Vec::<String>::new()
        );
        std::fs::write(repo.path().join("a.txt"), "changed\n").unwrap();
        assert_eq!(
            base_dirty_tracked(repo.path()).unwrap(),
            vec!["a.txt".to_string()]
        );
    }

    #[test]
    fn worktree_merge_carries_binary_files() {
        let (dir, outcome) = merge_with("bin", |wt| {
            std::fs::write(wt.join("logo.bin"), [0u8, 1, 2, 3, 255, 0, 7]).unwrap();
            std::fs::write(wt.join("new.png"), [137u8, 80, 78, 71, 0, 0, 0, 13]).unwrap();
        });
        assert!(
            matches!(outcome, MergeOutcome::Clean),
            "binary edits merge cleanly"
        );
        let repo = dir.join("repo");
        assert_eq!(
            std::fs::read(repo.join("logo.bin")).unwrap(),
            [0u8, 1, 2, 3, 255, 0, 7]
        );
        assert_eq!(
            std::fs::read(repo.join("new.png")).unwrap(),
            [137u8, 80, 78, 71, 0, 0, 0, 13]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn worktree_merge_keeps_a_type_change_instead_of_discarding_it() {
        let (dir, outcome) = merge_with("type", |wt| {
            std::fs::remove_file(wt.join("README.md")).unwrap();
            std::os::unix::fs::symlink("target.txt", wt.join("README.md")).unwrap();
        });
        assert!(
            matches!(outcome, MergeOutcome::Clean),
            "a type change merges"
        );
        let link = dir.join("repo/README.md");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the symlink landed in the base tree"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A conflicting merge: the base committed a different edit to the same lines, so the 3-way
    /// apply conflicts — the route reports the file and leaves the worktree + branch INTACT.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn worktree_merge_conflict_reports_and_preserves() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-conf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("conf.db"));
        let git = init_repo(&dir, &[("f.txt", "l1\nl2\nl3\n")]);

        let registry = Arc::new(SessionRegistry::new());
        let (handle, wt_path) = spawn_worktree_session(&registry, &dir).await;
        // Worktree edits the middle line one way…
        std::fs::write(
            std::path::Path::new(&wt_path).join("f.txt"),
            "l1\nWORKTREE\nl3\n",
        )
        .unwrap();
        // …while the base COMMITS a different middle line (clean tree, but conflicting content).
        std::fs::write(dir.join("f.txt"), "l1\nBASE\nl3\n").unwrap();
        git(&["commit", "-qam", "base edit"]);

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let resp = router
            .oneshot(post_req(&format!(
                "/tok/api/sessions/{}/merge",
                handle.session_id
            )))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::CONFLICT,
            "conflict is 409"
        );
        let j = json_body(resp).await;
        assert!(
            j["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "f.txt"),
            "the conflicting file is reported: {j}"
        );
        // Nothing destroyed: worktree + branch survive for a manual resolution.
        assert!(
            std::path::Path::new(&wt_path).exists(),
            "worktree kept on conflict"
        );
        let branch = worktree_repo_and_branch(&wt_path).unwrap().1;
        let exists = std::process::Command::new("git")
            .args([
                "-C",
                dir.to_str().unwrap(),
                "rev-parse",
                "--verify",
                &branch,
            ])
            .output()
            .unwrap();
        assert!(exists.status.success(), "branch kept on conflict");
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A dirty base tree refuses the merge (409) and leaves the session RUNNING — never a silent
    /// apply on top of uncommitted work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn worktree_merge_refuses_dirty_base() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("dirty.db"));
        let _ = init_repo(&dir, &[("f.txt", "base\n")]);

        let registry = Arc::new(SessionRegistry::new());
        let (handle, wt_path) = spawn_worktree_session(&registry, &dir).await;
        std::fs::write(std::path::Path::new(&wt_path).join("x.txt"), "wt\n").unwrap();
        // Uncommitted TRACKED edit in the base tree.
        std::fs::write(dir.join("f.txt"), "dirty edit\n").unwrap();

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let resp = router
            .oneshot(post_req(&format!(
                "/tok/api/sessions/{}/merge",
                handle.session_id
            )))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
        let j = json_body(resp).await;
        assert!(j["dirty_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "f.txt"));
        // Refusal is non-destructive: the session is still registered and running.
        assert!(
            registry.get(&handle.session_id).await.is_some(),
            "session untouched"
        );
        assert!(std::path::Path::new(&wt_path).exists());
        handle.shutdown();
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Discard drops the worktree + branch without merging.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn worktree_discard_drops_worktree_and_branch() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-disc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("disc.db"));
        let _ = init_repo(&dir, &[("README.md", "hi\n")]);

        let registry = Arc::new(SessionRegistry::new());
        let (handle, wt_path) = spawn_worktree_session(&registry, &dir).await;
        std::fs::write(
            std::path::Path::new(&wt_path).join("junk.txt"),
            "throwaway\n",
        )
        .unwrap();
        let branch = worktree_repo_and_branch(&wt_path).unwrap().1;

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let resp = router
            .oneshot(post_req(&format!(
                "/tok/api/sessions/{}/discard",
                handle.session_id
            )))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(json_body(resp).await["discarded"], true);
        assert!(!std::path::Path::new(&wt_path).exists(), "worktree removed");
        assert!(
            !dir.join("junk.txt").exists(),
            "worktree edit is NOT in the base tree"
        );
        let exists = std::process::Command::new("git")
            .args([
                "-C",
                dir.to_str().unwrap(),
                "rev-parse",
                "--verify",
                &branch,
            ])
            .output()
            .unwrap();
        assert!(!exists.status.success(), "branch removed on discard");
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The past-session browser lists persisted, non-running sessions and excludes the ones the
    /// daemon is actively driving.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn past_sessions_lists_persisted_not_running() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-past-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("past.db"));

        let mk = |title: &str| DriverSpec {
            cwd: dir.display().to_string(),
            worktree: None,
            title: title.to_string(),
            mock: true,
            model: None,
            resume: None,
            temper: None,
            push: None,
            apns: None,
            registry: None,
            dispatch_coordinator: false,
            dispatch_worker: false,
        };
        // A "past" session: driven to completion (so it has a user message) but NOT registered.
        let past = Arc::new(spawn_session_driver(mk("gone")).await.unwrap());
        past.input_tx
            .send(remote::RemoteInput::Prompt {
                text: "past-marker".into(),
                attachments: None,
            })
            .await
            .unwrap();
        // A "running" session: registered in the registry, so it must be excluded from the list.
        let registry = Arc::new(SessionRegistry::new());
        let store_handle = forge_store::Store::open_in_memory().unwrap();
        let running = registry
            .insert(
                spawn_session_driver(mk("live")).await.unwrap(),
                &store_handle,
            )
            .await;
        running
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "live-marker".into(),
                attachments: None,
            })
            .await
            .unwrap();

        let wait_idle = |h: Arc<SessionDriverHandle>| async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let s = h.snapshot_rx.borrow().snapshot.clone();
                if !s.busy && !s.transcript.is_empty() {
                    return;
                }
                assert!(std::time::Instant::now() < deadline, "turn never finished");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        wait_idle(past.clone()).await;
        wait_idle(running.clone()).await;

        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(crate::open_store().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let resp = router
            .oneshot(
                axum::http::Request::get("/tok/api/sessions/past?limit=50")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let rows = json_body(resp).await;
        let ids: Vec<&str> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert!(
            ids.contains(&past.session_id.as_str()),
            "past session listed: {rows}"
        );
        assert!(
            !ids.contains(&running.session_id.as_str()),
            "the actively-driven session is NOT in the past list"
        );

        past.shutdown();
        running.shutdown();
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session open in a terminal TUI belongs to that process: archiving or deleting it from the
    /// daemon pulled the rows out from under a live writer (the delete lost the whole history),
    /// and resuming it put a second driver on the same session.
    #[tokio::test]
    async fn a_terminal_open_session_cannot_be_archived_deleted_or_resumed_by_the_daemon() {
        let store = Arc::new(forge_store::Store::open_in_memory().unwrap());
        let dir =
            std::env::temp_dir().join(format!("forge-serve-local-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = store
            .create_session(&dir.display().to_string(), "default")
            .unwrap();
        store
            .add_message(
                &id,
                0,
                forge_types::Role::User,
                "typed in the terminal",
                None,
            )
            .unwrap();
        store.set_session_local_live(&id, true).unwrap();
        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        let resp = router
            .clone()
            .oneshot(
                axum::http::Request::post(format!("/tok/api/sessions/{id}/archive"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
        assert!(
            !store.session_archived(&id).unwrap(),
            "archive must not have happened"
        );

        let resp = router
            .clone()
            .oneshot(
                axum::http::Request::delete(format!("/tok/api/sessions/{id}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
        assert_eq!(
            store.load_messages(&id).unwrap().len(),
            1,
            "history untouched"
        );

        let resp = router
            .oneshot(
                axum::http::Request::post("/tok/api/sessions")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({ "resume": id }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
        let body = json_body(resp).await;
        assert_eq!(body["code"], "session_open_in_terminal", "{body}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session hidden by the archive button (not just orphaned by a daemon restart) is ALSO
    /// browsable from `/api/sessions/past`, flagged `archived: true` — and resuming it works and
    /// un-archives it, so it stops being hidden once it's live again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn past_sessions_includes_archived_and_resume_unarchives() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("forge-serve-past-arch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stored_dir = dir.join("durable-workspace");
        std::fs::create_dir_all(&stored_dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("past-arch.db"));

        let mk = |title: &str| DriverSpec {
            cwd: stored_dir.display().to_string(),
            worktree: None,
            title: title.to_string(),
            mock: true,
            model: None,
            resume: None,
            temper: None,
            push: None,
            apns: None,
            registry: None,
            dispatch_coordinator: false,
            dispatch_worker: false,
        };
        let archived = Arc::new(spawn_session_driver(mk("was-archived")).await.unwrap());
        archived
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "archived-marker".into(),
                attachments: None,
            })
            .await
            .unwrap();

        let wait_idle = |h: Arc<SessionDriverHandle>| async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let s = h.snapshot_rx.borrow().snapshot.clone();
                if !s.busy && !s.transcript.is_empty() {
                    return;
                }
                assert!(std::time::Instant::now() < deadline, "turn never finished");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        wait_idle(archived.clone()).await;
        let archived_id = archived.session_id.clone();

        // Stop the driver and archive it, mirroring `POST .../archive`'s effect on the store.
        archived.shutdown();
        if let Ok(h) = Arc::try_unwrap(archived) {
            h.join(std::time::Duration::from_secs(5)).await;
        }
        let store = crate::open_store().unwrap();
        store
            .set_session_worktree(&archived_id, &stored_dir.display().to_string())
            .unwrap();
        store.archive_session(&archived_id).unwrap();
        assert!(store.session_archived(&archived_id).unwrap());

        let registry = Arc::new(SessionRegistry::new());
        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(crate::open_store().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        // (1) It's listed, flagged `archived: true` — distinct from the merely-orphaned case.
        let resp = router
            .clone()
            .oneshot(
                axum::http::Request::get("/tok/api/sessions/past?limit=50")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let rows = json_body(resp).await;
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == archived_id)
            .expect("archived session listed in past-sessions");
        assert_eq!(row["archived"], true, "flagged archived: {row}");

        // (2) Resuming it succeeds and un-archives it.
        let post_json = |path: &str, body: String| {
            axum::http::Request::post(format!("/tok{path}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        };
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/sessions",
                serde_json::json!({ "resume": archived_id }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK, "resume succeeds");
        let body = json_body(resp).await;
        assert_eq!(body["id"], archived_id, "resumed the same session");
        assert_eq!(body["title"], "was-archived");
        assert_eq!(
            body["cwd"],
            stored_dir.display().to_string(),
            "resume-only restores the durable workspace rather than daemon default"
        );
        let resumed = registry
            .get(&archived_id)
            .await
            .expect("resumed driver registered");
        assert_eq!(resumed.title(), "was-archived");
        assert_eq!(resumed.cwd(), stored_dir.display().to_string());
        assert_eq!(
            resumed.worktree.as_deref(),
            Some(stored_dir.to_str().unwrap())
        );

        let store = crate::open_store().unwrap();
        assert!(
            !store.session_archived(&archived_id).unwrap(),
            "resume un-archives the session"
        );

        if let Some(h) = registry.remove(&archived_id).await {
            h.shutdown();
            if let Ok(h) = Arc::try_unwrap(h) {
                h.join(std::time::Duration::from_secs(5)).await;
            }
        }
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An untitled session (nothing ever called `/title` or the daemon rename route — the common
    /// case) must not show up on `/api/sessions/past` as a bare id: the title falls back to the
    /// opening prompt, the same fallback the CLI's own session picker and the live fleet's
    /// terminal-local rows already use. A session that DOES have a stored title keeps it
    /// untouched. Synthetic store rows only — no real driver/turn involved.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn past_sessions_falls_back_to_the_first_prompt_when_untitled() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("forge-serve-past-title-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("past-title.db"));

        let store = crate::open_store().unwrap();
        let untitled = store
            .create_session(&dir.display().to_string(), "default")
            .unwrap();
        store
            .add_message(
                &untitled,
                0,
                forge_types::Role::User,
                "  please   fix the   flaky retry test\nit fails about half the time  ",
                None,
            )
            .unwrap();

        let titled = store
            .create_session(&dir.display().to_string(), "default")
            .unwrap();
        store
            .set_session_title(&titled, "Retry test flake")
            .unwrap();
        store
            .add_message(&titled, 0, forge_types::Role::User, "go", None)
            .unwrap();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(crate::open_store().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let resp = router
            .oneshot(
                axum::http::Request::get("/tok/api/sessions/past?limit=50")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let rows = json_body(resp).await;
        let rows = rows.as_array().unwrap();

        let untitled_row = rows
            .iter()
            .find(|r| r["id"] == untitled)
            .expect("untitled session listed");
        assert_eq!(
            untitled_row["title"], "please fix the flaky retry test it fails about half the time",
            "falls back to the collapsed opening prompt, not a bare id: {untitled_row}"
        );

        let titled_row = rows
            .iter()
            .find(|r| r["id"] == titled)
            .expect("titled session listed");
        assert_eq!(
            titled_row["title"], "Retry test flake",
            "a real stored title is never overridden by the prompt: {titled_row}"
        );

        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use p256::elliptic_curve::sec1::ToSec1Point;
    use tower::util::ServiceExt;

    /// A daemon state + router over an in-memory store with NO push configured — the push
    /// routes must degrade to 503 (and `/api/answer` to 404 for unknown sessions), never panic.
    #[tokio::test]
    async fn push_routes_degrade_cleanly_without_a_vapid_key() {
        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: ".".into(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let get_key = axum::http::Request::get("/tok/api/push/key")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = router.clone().oneshot(get_key).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        let answer = axum::http::Request::post("/tok/api/answer")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"session":"nope","seq":1,"allow":true}"#,
            ))
            .unwrap();
        let resp = router.clone().oneshot(answer).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
    }

    /// A device-token (APNs) or Live Activity subscribe attempt with no APNs key configured
    /// degrades to a 503 — same contract as the Web Push routes above, never a panic.
    #[tokio::test]
    async fn apns_routes_degrade_cleanly_without_a_key() {
        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: ".".into(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let post_json = |path: &str, body: String| {
            axum::http::Request::post(format!("/tok{path}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        };
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/subscribe",
                serde_json::json!({ "device_token": "abc", "environment": "sandbox" }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/subscribe",
                serde_json::json!({
                    "session_id": "s1", "push_token": "tok", "environment": "sandbox"
                })
                .to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
    }

    /// A throwaway PKCS8 EC test key (`openssl ecparam -genkey -name prime256v1 | openssl pkcs8
    /// -topk8 -nocrypt`) — not a real Apple credential, purely so tests can construct a real
    /// `ApnsNotifier` without touching the filesystem or a real Apple account.
    #[cfg(test)]
    const TEST_APNS_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
        MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQggdRyR/MhlcExmPgF\n\
        bvIV3tJ+Aa3erm2iVpWJnKOfBRWhRANCAATERnMvcXzCXFTZmK+y7nBo+w+1DKDY\n\
        Zr6aHkQuv2itYFWLLjJmaTE17aL3i0yDIvQ3G1FZIPWcsyL2qfK1T5el\n\
        -----END PRIVATE KEY-----\n";

    /// The three subscribe shapes (Web Push, APNs device token, Live Activity token) route to
    /// the right store table via the untagged `SubscribeReq` discriminator, and each unsubscribe
    /// actually removes what its subscribe stored.
    #[tokio::test]
    async fn apns_and_live_activity_subscribe_unsubscribe_round_trip() {
        let store = Arc::new(forge_store::Store::open_in_memory().unwrap());
        let apns_config = crate::apns::ApnsConfig::from_pem_for_test(
            TEST_APNS_KEY_PEM,
            "TEAM123456",
            "KEY7890AB",
        );
        let apns =
            Arc::new(crate::apns::ApnsNotifier::new_direct(store.clone(), apns_config).unwrap());
        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: ".".into(),
            project_roots: Vec::new(),
            push: None,
            apns: Some(apns),
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let post_json = |path: &str, body: String| {
            axum::http::Request::post(format!("/tok{path}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        };

        for invalid_body in [
            serde_json::json!({ "device_token": "not-an-apns-token", "environment": "production" }),
            serde_json::json!({
                "session_id": "sess-invalid",
                "push_token": "not-a-live-activity-token",
                "environment": "sandbox"
            }),
        ] {
            let resp = router
                .clone()
                .oneshot(post_json("/api/push/subscribe", invalid_body.to_string()))
                .await
                .unwrap();
            assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
        }
        assert!(store.list_apns_subscriptions().unwrap().is_empty());
        assert!(store
            .get_live_activity_token("sess-invalid")
            .unwrap()
            .is_none());

        // APNs device token: subscribe stores it, unsubscribe removes it.
        let device_token = "a0".repeat(32);
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/subscribe",
                serde_json::json!({ "device_token": device_token, "environment": "production" })
                    .to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(store.list_apns_subscriptions().unwrap().len(), 1);
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/unsubscribe",
                serde_json::json!({ "device_token": device_token }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(store.list_apns_subscriptions().unwrap().is_empty());

        // An end-to-end notification key rides along; a malformed one is refused, not downgraded.
        let secret = p256::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let point =
            p256::elliptic_curve::sec1::ToSec1Point::to_sec1_point(&secret.public_key(), false);
        let p256dh = crate::push::b64url(point.as_bytes());
        let auth = crate::push::b64url(&[3u8; 16]);
        for bad in [
            serde_json::json!({ "p256dh": "AAAA", "auth": auth }),
            serde_json::json!({ "p256dh": crate::push::b64url(&[4u8; 65]), "auth": auth }),
            serde_json::json!({ "p256dh": p256dh, "auth": "AAAA" }),
        ] {
            let resp = router
                .clone()
                .oneshot(post_json(
                    "/api/push/subscribe",
                    serde_json::json!({ "device_token": device_token, "keys": bad }).to_string(),
                ))
                .await
                .unwrap();
            assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
        }
        assert!(store.list_apns_subscriptions().unwrap().is_empty());
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/subscribe",
                serde_json::json!({
                    "device_token": device_token,
                    "environment": "production",
                    "keys": { "p256dh": p256dh, "auth": auth }
                })
                .to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let stored = store.list_apns_subscriptions().unwrap();
        assert_eq!(
            stored[0].e2e,
            Some(forge_store::ApnsE2eKey { p256dh, auth })
        );

        // Live Activity token: subscribe stores it keyed by session, unsubscribe removes it.
        let activity_token = "b1".repeat(32);
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/subscribe",
                serde_json::json!({
                    "session_id": "sess-1", "push_token": activity_token, "environment": "sandbox"
                })
                .to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(
            store
                .get_live_activity_token("sess-1")
                .unwrap()
                .expect("stored")
                .push_token,
            activity_token
        );
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/unsubscribe",
                serde_json::json!({
                    "session_id": "sess-1", "push_token": activity_token
                })
                .to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(store.get_live_activity_token("sess-1").unwrap().is_none());
    }

    /// `GET /api/upload` (v7 history-image playback): serves back a file previously stored by
    /// `POST /api/upload` — success, path-traversal rejection, and an unknown session all in one
    /// pass, since they share the same confinement check.
    #[tokio::test]
    async fn serve_upload_streams_a_stored_file_and_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!("forge-serve-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let store = Arc::new(forge_store::Store::open_in_memory().unwrap());
        let session_id = store
            .create_session(&dir.display().to_string(), "safe")
            .unwrap();

        // Stash a file exactly where `remote::store_upload` would have put it.
        let uploads = dir
            .join(".forge")
            .join("uploads")
            .join(remote::sanitize_upload_name(&session_id));
        std::fs::create_dir_all(&uploads).unwrap();
        let file_path = uploads.join("123-photo.png");
        std::fs::write(&file_path, b"fake-png-bytes").unwrap();
        let path_str = file_path.display().to_string();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);

        // Successful serve: 200, right bytes, content-type inferred from the extension.
        let req = axum::http::Request::get(format!(
            "/tok/api/upload?session={session_id}&path={path_str}"
        ))
        .body(axum::body::Body::empty())
        .unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::CONTENT_TYPE)
                .unwrap(),
            "image/png"
        );
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"fake-png-bytes");

        // With `w`, an image upload comes back downsampled for a thumbnail.
        let big = uploads.join("124-big.png");
        image::RgbImage::new(400, 300).save(&big).unwrap();
        let req = axum::http::Request::get(format!(
            "/tok/api/upload?session={session_id}&path={}&w=64",
            big.display()
        ))
        .body(axum::body::Body::empty())
        .unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let thumb = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(image::load_from_memory(&thumb).unwrap().width(), 64);

        // A path outside THIS session's `.forge/uploads/` (a traversal / wrong-session attempt)
        // is a 403, never a 500 — even though the file genuinely exists on disk.
        let outside = dir.join("secret.txt");
        std::fs::write(&outside, b"nope").unwrap();
        let req = axum::http::Request::get(format!(
            "/tok/api/upload?session={session_id}&path={}",
            outside.display()
        ))
        .body(axum::body::Body::empty())
        .unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);

        // An unknown session is a 404, never a 500.
        let req = axum::http::Request::get(format!(
            "/tok/api/upload?session=nope-not-a-real-session&path={path_str}"
        ))
        .body(axum::body::Body::empty())
        .unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);

        // A repo whose `.forge/uploads` is a symlink must not turn the route into a file reader.
        #[cfg(unix)]
        {
            let linked = std::env::temp_dir()
                .join(format!("forge-serve-upload-link-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&linked);
            std::fs::create_dir_all(linked.join(".forge")).unwrap();
            std::os::unix::fs::symlink(&dir, linked.join(".forge").join("uploads")).unwrap();
            let linked_session = store
                .create_session(&linked.display().to_string(), "safe")
                .unwrap();
            let req = axum::http::Request::get(format!(
                "/tok/api/upload?session={linked_session}&path={}",
                outside.display()
            ))
            .body(axum::body::Body::empty())
            .unwrap();
            let resp = router.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
            let _ = std::fs::remove_dir_all(&linked);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole Phase-5 promise, end to end over a REAL driver (offline mock provider,
    /// isolated FORGE_DB **and** isolated config so the temper is the safe default that asks
    /// before writes) and a REAL local push endpoint standing in for the browser vendor:
    ///
    /// 1. a browser subscription stored through `POST /api/push/subscribe` (garbage rejected),
    /// 2. a turn hits a permission prompt with ZERO clients attached → an **encrypted** POST
    ///    arrives at the push endpoint carrying a verifiable VAPID JWT + TTL, and the body
    ///    decrypts (with the receiver's keys) to the permission payload with the right seq,
    /// 3. `POST /api/answer` rejects a wrong session (404) and a stale seq (409), accepts the
    ///    current seq (200) — resolving the prompt exactly like a WS Allow,
    /// 4. with a client attached, the turn-done transition is debounced: NO push,
    /// 5. with the client gone, the next completed turn pushes `"done"`,
    /// 6. `POST /api/push/unsubscribe` forgets the subscription.
    // 4 workers: this test parks one in `block_in_place` (the turn's pending confirm), runs the
    // driver loop, the mock push HTTP service, AND reqwest deliveries concurrently — headroom
    // matters on CI's small, contended runners.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn permission_prompt_pushes_encrypted_notification_and_debounces() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("push-test.db"));
        // Isolated config dir + a PINNED permission temper. The pin matters: config loading
        // merges `./.forge/config.toml` with figment's parent-directory search, so a dev
        // machine's (gitignored) repo config — or the shipped AcceptEdits default on CI —
        // would otherwise decide whether write_file prompts. `FORGE_PERMISSION_MODE` is the
        // env layer (highest precedence), so "ask before writes" holds everywhere. Both are
        // restored below; the only tests that build sessions serialize on FORGE_DB_LOCK.
        let old_xdg = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
        std::env::set_var("FORGE_PERMISSION_MODE", "default");
        // The test binary's cwd is inside the Forge workspace, so autofix's project-structure
        // auto-detection would run `cargo check --all-targets` against the WHOLE WORKSPACE after
        // the allowed write — minutes on a cold CI cache (the diagnosed "turn never completed").
        std::env::set_var("FORGE_AUTOFIX__AUTO_DETECT", "false");

        // The stand-in for the browser vendor's push service: captures every POST it receives.
        let (cap_tx, mut cap_rx) =
            tokio::sync::mpsc::unbounded_channel::<(axum::http::HeaderMap, Vec<u8>)>();
        let push_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let push_addr = push_listener.local_addr().unwrap();
        let push_service = Router::new().route(
            "/wp/{id}",
            post(
                move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let tx = cap_tx.clone();
                    async move {
                        let _ = tx.send((headers, body.to_vec()));
                        axum::http::StatusCode::CREATED
                    }
                },
            ),
        );
        tokio::spawn(async move {
            if let Err(error) = axum::serve(push_listener, push_service).await {
                panic!("push test listener terminated unexpectedly: {error}");
            }
        });

        // The "browser": a fixed receiver keypair + auth secret we can decrypt with.
        let ua_secret = p256::SecretKey::from_slice(&[42u8; 32]).unwrap();
        let ua_public = ua_secret.public_key().to_sec1_point(false);
        let auth: [u8; 16] = [7u8; 16];
        let endpoint = format!("http://{push_addr}/wp/sub1");

        let store = Arc::new(crate::open_store().unwrap());
        let vapid_public;
        let notifier = {
            let n = Arc::new(
                crate::push::PushNotifier::with_key(
                    store.clone(),
                    crate::push::VapidKey::from_scalar(&[9u8; 32]),
                )
                .unwrap()
                .permit_any_endpoint(),
            );
            vapid_public = n.public_key_b64url();
            n
        };

        // A real driver with push wired, hosted behind the real daemon router.
        let registry = Arc::new(SessionRegistry::new());
        let handle = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: dir.display().to_string(),
                    worktree: None,
                    title: "push-e2e".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    push: Some(notifier.clone()),
                    apns: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                })
                .await
                .unwrap(),
                &store,
            )
            .await;
        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: Some(notifier),
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let post_json = |path: &str, body: String| {
            axum::http::Request::post(format!("/tok{path}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        };

        // (1) The advertised key is the VAPID public key; the subscription stores through the
        // route (and a garbage one is rejected at the door).
        let resp = router
            .clone()
            .oneshot(
                axum::http::Request::get("/tok/api/push/key")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["key"], vapid_public);

        let sub_body = serde_json::json!({
            "endpoint": endpoint,
            "keys": {
                "p256dh": crate::push::b64url(ua_public.as_bytes()),
                "auth": crate::push::b64url(&auth),
            },
        })
        .to_string();
        let resp = router
            .clone()
            .oneshot(post_json("/api/push/subscribe", sub_body.clone()))
            .await
            .unwrap();
        // The route only accepts real push services over https; the loopback mock endpoint
        // is stored directly, as the route would have.
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
        store
            .upsert_push_subscription(
                &endpoint,
                &crate::push::b64url(ua_public.as_bytes()),
                &crate::push::b64url(&auth),
            )
            .unwrap();
        assert_eq!(store.list_push_subscriptions().unwrap().len(), 1);
        let bad = serde_json::json!({
            "endpoint": endpoint, "keys": {"p256dh": "bogus", "auth": "AAAA"}
        });
        let resp = router
            .clone()
            .oneshot(post_json("/api/push/subscribe", bad.to_string()))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);

        // (2) Run a turn that hits a permission prompt with zero clients attached.
        handle
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "mock:write please".into(),
                attachments: None,
            })
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let pending = loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            if s.permission_prompt.is_some() {
                break s;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no permission prompt appeared; snapshot: {s:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        };
        let (headers, sealed) =
            tokio::time::timeout(std::time::Duration::from_secs(30), cap_rx.recv())
                .await
                .expect("a push must arrive at the (mock) push service")
                .expect("capture channel open");
        assert_eq!(
            headers.get("ttl").unwrap().to_str().unwrap(),
            "300",
            "decision TTL"
        );
        assert_eq!(
            headers.get("content-encoding").unwrap().to_str().unwrap(),
            "aes128gcm"
        );
        assert_eq!(headers.get("urgency").unwrap().to_str().unwrap(), "high");
        let authz = headers.get("authorization").unwrap().to_str().unwrap();
        let t = authz
            .strip_prefix("vapid t=")
            .and_then(|r| r.split(", k=").next())
            .expect("vapid t= present");
        assert_eq!(
            authz.split(", k=").nth(1),
            Some(vapid_public.as_str()),
            "k= advertises OUR key"
        );
        // The JWT verifies with the advertised key and targets the push service's origin.
        let seg: Vec<&str> = t.split('.').collect();
        assert_eq!(seg.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&crate::push::b64url_decode(seg[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], format!("http://{push_addr}"));
        use p256::ecdsa::signature::Verifier;
        let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(
            &crate::push::b64url_decode(&vapid_public).unwrap(),
        )
        .unwrap();
        let sig = p256::ecdsa::Signature::from_slice(&crate::push::b64url_decode(seg[2]).unwrap())
            .unwrap();
        vk.verify(format!("{}.{}", seg[0], seg[1]).as_bytes(), &sig)
            .expect("VAPID JWT verifies");
        // The body is REAL ciphertext that only the receiver's keys open — and it says exactly
        // which prompt needs answering.
        let payload = crate::push::decrypt_payload(&ua_secret, &auth, &sealed).unwrap();
        let p: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(p["kind"], "permission");
        assert_eq!(p["session"], handle.session_id.as_str());
        assert_eq!(p["seq"], pending.prompt_seq);
        assert!(
            p["body"].as_str().unwrap().contains("write_file"),
            "payload names the tool: {p}"
        );

        // (3) /api/answer: wrong session 404; stale seq 409 (prompt survives); current seq 200.
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/answer",
                format!(
                    r#"{{"session":"ghost","seq":{},"allow":true}}"#,
                    pending.prompt_seq
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/answer",
                format!(
                    r#"{{"session":"{}","seq":{},"allow":true}}"#,
                    handle.session_id,
                    pending.prompt_seq + 1
                ),
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::CONFLICT,
            "a stale seq can never approve"
        );
        assert!(
            handle
                .snapshot_rx
                .borrow()
                .snapshot
                .permission_prompt
                .is_some(),
            "the prompt survives a stale answer"
        );
        // (4) Attach a "client" BEFORE approving so the coming turn-done edge is debounced.
        handle
            .ws_clients
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/answer",
                format!(
                    r#"{{"session":"{}","seq":{},"allow":true}}"#,
                    handle.session_id, pending.prompt_seq
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        // Generous deadline: CI runners execute the whole suite in parallel on few cores, so
        // wall-clock here includes heavy scheduler contention, not just the (instant) mock turn.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            if !s.busy && s.permission_prompt.is_none() && !s.transcript.is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "turn never completed after the remote allow; last snapshot: busy={} prompt={:?} \
                 question={:?} seq={} notes={:?} transcript_tail={:?}",
                s.busy,
                s.permission_prompt,
                s.question,
                s.prompt_seq,
                s.notes,
                s.transcript.iter().rev().take(3).collect::<Vec<_>>()
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        assert!(
            !handle
                .snapshot_rx
                .borrow()
                .snapshot
                .transcript
                .iter()
                .any(|l| l.contains("autofix")),
            "FORGE_AUTOFIX__AUTO_DETECT=false must keep the workspace-wide check out of the turn"
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(
            cap_rx.try_recv().is_err(),
            "turn-done must NOT push while a client is connected"
        );

        // A prompt that arrives later must not be answerable with a replay of the first prompt's
        // Allow. This is the end-to-end boundary the unit-level seq comparison cannot cover: the
        // real driver has rotated its pending decision and the HTTP notification path must keep
        // the newer write behind its own sequence.
        handle
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "mock:write again".into(),
                attachments: None,
            })
            .await
            .unwrap();
        let second_deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let second_pending = loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            if s.permission_prompt.is_some() {
                break s;
            }
            assert!(
                std::time::Instant::now() < second_deadline,
                "second permission prompt never appeared; snapshot: {s:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        };
        assert_ne!(
            second_pending.prompt_seq, pending.prompt_seq,
            "each pending decision needs a fresh replay-protection sequence"
        );
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/answer",
                format!(
                    r#"{{"session":"{}","seq":{},"allow":true}}"#,
                    handle.session_id, pending.prompt_seq
                ),
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::CONFLICT,
            "replaying the first Allow cannot authorize a later prompt"
        );
        assert!(
            handle
                .snapshot_rx
                .borrow()
                .snapshot
                .permission_prompt
                .is_some(),
            "the second prompt survives a replayed Allow"
        );
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/answer",
                format!(
                    r#"{{"session":"{}","seq":{},"allow":true}}"#,
                    handle.session_id, second_pending.prompt_seq
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let second_deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            if !s.busy && s.permission_prompt.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < second_deadline,
                "second prompt never resolved; snapshot: {s:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/answer",
                format!(
                    r#"{{"session":"{}","seq":{},"allow":true}}"#,
                    handle.session_id, second_pending.prompt_seq
                ),
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            axum::http::StatusCode::CONFLICT,
            "replaying an already-consumed Allow cannot authorize anything"
        );

        // (5) Client gone → the next completed turn pushes "done".
        handle
            .ws_clients
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        handle
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "quick check".into(),
                attachments: None,
            })
            .await
            .unwrap();
        let (headers, sealed) =
            tokio::time::timeout(std::time::Duration::from_secs(60), cap_rx.recv())
                .await
                .expect("a done push must arrive once no client is attached")
                .unwrap();
        assert_eq!(
            headers.get("ttl").unwrap().to_str().unwrap(),
            "3600",
            "completion TTL"
        );
        let payload = crate::push::decrypt_payload(&ua_secret, &auth, &sealed).unwrap();
        let p: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(p["kind"], "done");

        // (6) Unsubscribe forgets the row.
        let resp = router
            .clone()
            .oneshot(post_json(
                "/api/push/unsubscribe",
                serde_json::json!({ "endpoint": endpoint }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(store.list_push_subscriptions().unwrap().is_empty());

        handle.shutdown();
        std::env::remove_var("FORGE_AUTOFIX__AUTO_DETECT");
        std::env::remove_var("FORGE_PERMISSION_MODE");
        match old_xdg {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fleet_rows_sort_waiting_first_and_carry_the_v7_fields() {
        let mk = |id: &str, waiting: bool, created_at: i64| SessionRow {
            id: id.into(),
            title: String::new(),
            cwd: "/w".into(),
            worktree: None,
            busy: !waiting,
            waiting,
            last_turn_outcome: Some("failed".into()),
            last_stop_reason: Some("no_output".into()),
            outage: None,
            cost_usd: 0.5,
            context_tokens: 18_200,
            context_limit: Some(200_000),
            model: "m".into(),
            permission_mode: Some("default".into()),
            created_at,
            last_activity: created_at,
            read_only: false,
            terminal: false,
            dispatch: Default::default(),
            meta: Default::default(),
        };
        let mut rows = vec![
            mk("new-idle", false, 30),
            mk("old-wait", true, 10),
            mk("mid", false, 20),
        ];
        sort_session_rows(&mut rows);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["old-wait", "new-idle", "mid"],
            "waiting-on-decision beats recency; the rest stay newest-first"
        );
        // Same-second creations (created_at has second granularity) must order deterministically
        // — by id — so the dashboard doesn't shuffle rows between polls with map iteration order.
        let mut ties = vec![
            mk("bbb", false, 30),
            mk("aaa", false, 30),
            mk("ccc", false, 30),
        ];
        sort_session_rows(&mut ties);
        assert_eq!(
            ties.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["aaa", "bbb", "ccc"],
            "created-at ties break by id, stably"
        );
        // The wire shape carries the fleet fields the dashboard reads.
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&rows[0]).unwrap()).unwrap();
        assert_eq!(v["waiting"], true);
        assert_eq!(v["context_tokens"], 18_200);
        assert_eq!(v["context_limit"], 200_000);
        assert_eq!(v["cost_usd"], 0.5);
        assert_eq!(v["last_activity"], 10);
        // A finished turn's outcome must be readable from the fleet list itself: `busy: false`
        // alone cannot tell "did the work" from "did literally nothing".
        assert_eq!(v["last_turn_outcome"], "failed");
        assert_eq!(v["last_stop_reason"], "no_output");
    }

    #[test]
    fn a_session_waiting_out_an_outage_sorts_after_decisions_and_carries_its_provider() {
        let mk = |id: &str, waiting: bool, down: bool, created_at: i64| SessionRow {
            id: id.into(),
            title: String::new(),
            cwd: "/w".into(),
            worktree: None,
            busy: true,
            waiting,
            last_turn_outcome: None,
            last_stop_reason: None,
            outage: down.then(|| crate::remote::SnapOutage {
                model: "inferhub::flash".into(),
                provider: "inferhub".into(),
                since_unix: 1_700_000_000,
                next_try_unix: 1_700_000_300,
                until_unix: 1_700_028_800,
                attempts: 3,
                reason: "503 no_capacity".into(),
            }),
            cost_usd: 0.0,
            context_tokens: 0,
            context_limit: None,
            model: "m".into(),
            permission_mode: Some("default".into()),
            created_at,
            last_activity: created_at,
            read_only: false,
            terminal: false,
            dispatch: Default::default(),
            meta: Default::default(),
        };
        let mut rows = vec![
            mk("newest-busy", false, false, 30),
            mk("down", false, true, 10),
            mk("asks", true, false, 5),
        ];
        sort_session_rows(&mut rows);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["asks", "down", "newest-busy"]
        );
        let v: serde_json::Value = serde_json::to_value(&rows[1]).unwrap();
        assert_eq!(v["outage"]["provider"], "inferhub");
        assert_eq!(v["outage"]["since_unix"], 1_700_000_000_u64);
        let quiet = serde_json::to_value(&rows[2]).unwrap();
        assert!(
            quiet.get("outage").is_none(),
            "absent when the provider is up"
        );
    }

    #[test]
    fn fleet_rows_sort_terminal_sessions_after_every_daemon_hosted_one() {
        let mk =
            |id: &str, terminal: bool, waiting: bool, busy: bool, created_at: i64| SessionRow {
                id: id.into(),
                title: String::new(),
                cwd: "/w".into(),
                worktree: None,
                busy,
                waiting,
                last_turn_outcome: None,
                last_stop_reason: None,
                outage: None,
                cost_usd: 0.0,
                context_tokens: 0,
                context_limit: None,
                model: "m".into(),
                permission_mode: if terminal {
                    None
                } else {
                    Some("default".into())
                },
                created_at,
                last_activity: created_at,
                read_only: false,
                terminal,
                dispatch: Default::default(),
                meta: Default::default(),
            };
        // A terminal session that is BOTH waiting and newer than every daemon-hosted session must
        // still sort last. It is drivable now, but the daemon publishes no `waiting` state for it
        // and owns none of its lifecycle, so it must not crowd out the sessions this daemon does
        // host and does report a decision-pending signal for.
        let mut rows = vec![
            mk("local-waiting", true, true, false, 999),
            mk("driven-idle", false, false, false, 1),
            mk("driven-busy", false, false, true, 2),
        ];
        sort_session_rows(&mut rows);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["driven-busy", "driven-idle", "local-waiting"],
            "daemon-hosted sessions (waiting > busy > idle) sort ahead of every terminal one"
        );

        // Within the terminal tier, busy still beats idle.
        let mut local_rows = vec![
            mk("local-idle", true, false, false, 5),
            mk("local-busy", true, false, true, 1),
        ];
        sort_session_rows(&mut local_rows);
        assert_eq!(
            local_rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["local-busy", "local-idle"]
        );
    }

    #[test]
    fn fleet_row_read_only_defaults_false_so_a_pre_flag_snapshot_still_parses() {
        // An old server (or a cached response) never emitted `read_only` at all. `#[serde(default)]`
        // is what lets a NEW client still parse it, degrading to "drivable" rather than erroring —
        // the whole point of an additive field instead of a protocol version bump.
        let legacy = serde_json::json!({
            "id": "s1",
            "title": "",
            "cwd": "/w",
            "worktree": null,
            "busy": false,
            "waiting": false,
            "cost_usd": 0.0,
            "context_tokens": 0,
            "context_limit": null,
            "model": "m",
            "created_at": 1,
            "last_activity": 1
        });
        #[derive(serde::Deserialize)]
        struct Wire {
            #[serde(default)]
            read_only: bool,
        }
        let parsed: Wire = serde_json::from_value(legacy).unwrap();
        assert!(!parsed.read_only);
    }

    /// The whole upload promise over a REAL driver + the REAL router: a multipart POST with a
    /// hostile filename lands sanitized inside the session's `.forge/uploads/<id>/` scratch
    /// area, the driver attaches it, and the NEXT prompt carries the file's content (`@path`
    /// expansion) — plus an image upload arming vision input, and the reject paths (unknown
    /// session, non-UTF-8 non-image).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upload_stores_sanitized_and_rides_the_next_prompt() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("upload-test.db"));

        let registry = Arc::new(SessionRegistry::new());
        let store_handle = forge_store::Store::open_in_memory().unwrap();
        let handle = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: dir.display().to_string(),
                    worktree: None,
                    title: "upload-e2e".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    push: None,
                    apns: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                })
                .await
                .unwrap(),
                &store_handle,
            )
            .await;
        let state = Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let multipart = |session: &str, filename: &str, ctype: &str, body: &[u8]| {
            let b = "XFORGEBOUNDARY";
            let mut payload = format!(
                "--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
                 Content-Type: {ctype}\r\n\r\n"
            )
            .into_bytes();
            payload.extend_from_slice(body);
            payload.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
            axum::http::Request::post(format!("/tok/api/upload?session={session}"))
                .header("content-type", format!("multipart/form-data; boundary={b}"))
                .body(axum::body::Body::from(payload))
                .unwrap()
        };

        // Unknown session → 404 (session-scoped like every other route).
        let resp = router
            .clone()
            .oneshot(multipart("ghost", "a.txt", "text/plain", b"x"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);

        // A traversal-shaped filename stores FLATTENED inside the session's upload dir.
        let resp = router
            .clone()
            .oneshot(multipart(
                &handle.session_id,
                "../../escape attempt.txt",
                "text/plain",
                b"upload-marker-content",
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let stored = std::path::PathBuf::from(v["files"][0]["path"].as_str().unwrap());
        let updir = dir
            .join(".forge")
            .join("uploads")
            .join(remote::sanitize_upload_name(&handle.session_id));
        assert!(
            stored.starts_with(&updir),
            "stored inside the session scratch area: {stored:?}"
        );
        assert!(stored
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-escape_attempt.txt"));
        assert_eq!(v["files"][0]["image"], false);
        assert_eq!(
            std::fs::read(&stored).unwrap(),
            b"upload-marker-content",
            "content stored verbatim"
        );

        // …and an image upload alongside it (fake bytes are fine: images aren't UTF-8-gated).
        let resp = router
            .clone()
            .oneshot(multipart(
                &handle.session_id,
                "shot.png",
                "image/png",
                &crate::image_input::test_png(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);

        // The driver noted both attaches (📎 text mention + 🖼 vision input).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            let t = s.transcript.join("\n");
            if t.contains("📎 attached") && t.contains("🖼 image attached") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "attach notes never appeared; transcript: {t}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }

        // The NEXT prompt rides with the text file @-mentioned — its content reaches the turn.
        handle
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "use the attached notes".into(),
                attachments: None,
            })
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            let t = s.transcript.join("\n");
            if !s.busy && t.contains("📎 included") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the uploaded file was never included; transcript: {t}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }

        // Reject path: a non-image, non-UTF-8 body has no injection path → 422.
        let resp = router
            .clone()
            .oneshot(multipart(
                &handle.session_id,
                "prog.bin",
                "application/octet-stream",
                &[0x00, 0xff, 0xfe],
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);

        handle.shutdown();
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The plan card end to end over a REAL driver (mock provider): `/plan` → the snapshot
    /// carries `plan` + the approval question whose option 1 is "Build it" — and a remote
    /// Answer("1") (exactly what the page's Approve button sends) approves it, restoring the
    /// exact pre-Plan temper and running the build turn, identical to a local choice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plan_card_projects_and_remote_approve_builds() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("plan-test.db"));

        let handle = spawn_session_driver(DriverSpec {
            cwd: dir.display().to_string(),
            worktree: None,
            title: "plan-e2e".into(),
            mock: true,
            model: None,
            resume: None,
            // Ask for Full explicitly instead of inheriting whatever `permission_mode` the
            // ambient config resolves to. Without this the assertion below depends on the
            // developer's own config: forge-config walks UP from the cwd, so running this
            // suite from a worktree nested inside another Forge repo picks that repo's
            // `.forge/config.toml` up and the session starts in Ask, not Full.
            temper: Some(forge_types::PermissionMode::Bypass),
            push: None,
            apns: None,
            registry: None,
            dispatch_coordinator: false,
            dispatch_worker: false,
        })
        .await
        .unwrap();
        handle
            .input_tx
            .send(remote::RemoteInput::Prompt {
                text: "/plan mock:plan the feature".into(),
                attachments: None,
            })
            .await
            .unwrap();

        // The proposal lands in the snapshot together with its approval question.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let pending = loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            if s.plan.is_some() && s.question.is_some() {
                break s;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "plan card + approval question never appeared; snapshot: {s:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        };
        let plan = pending.plan.as_ref().unwrap();
        assert!(!plan.title.is_empty());
        assert!(!plan.steps.is_empty(), "steps rode the wire: {plan:?}");
        assert_eq!(
            pending.question_options.first().map(|o| o.label.as_str()),
            Some("Build it"),
            "the page's Approve button answers THIS option by number"
        );

        // Approve exactly like the page does: Answer("1") with the current seq.
        handle
            .input_tx
            .send(remote::RemoteInput::Answer {
                text: "1".into(),
                seq: pending.prompt_seq,
            })
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let s = handle.snapshot_rx.borrow().snapshot.clone();
            let t = s.transcript.join("\n");
            if !s.busy && t.contains("plan approved — building with Full permissions") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "approval never built; transcript: {t}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }

        handle.shutdown();
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The git review dock over the REAL router and a REAL repository: status buckets a staged
    /// add and an untracked file, the per-file diff carries hunks, stage/unstage move a file
    /// between buckets, commit returns a real sha — and a traversal path is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn git_dock_reads_and_mutates_only_the_sessions_own_repo() {
        use tower::ServiceExt;

        let _env = FORGE_DB_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("forge-serve-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("git-test.db"));
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .expect("git must be on PATH for this test");
            assert!(ok.status.success(), "git {args:?}: {ok:?}");
        };
        git(&["init", "-q", "."]);
        git(&["config", "user.email", "test@forge.local"]);
        git(&["config", "user.name", "Forge Test"]);
        // No hooks: `forge git setup` may have installed a prepare-commit-msg hook globally.
        std::fs::create_dir_all(dir.join("no-hooks")).unwrap();
        git(&["config", "core.hooksPath", "no-hooks"]);
        std::fs::write(dir.join("tracked.txt"), "one\ntwo\n").unwrap();
        git(&["add", "tracked.txt"]);
        git(&["commit", "-qm", "init"]);
        let initial_branch = git_stdout(&dir, &["branch", "--show-current"]).unwrap();
        std::fs::write(dir.join("tracked.txt"), "one\nTWO\nthree\n").unwrap();
        std::fs::write(dir.join("fresh.txt"), "brand new\n").unwrap();

        let registry = Arc::new(SessionRegistry::new());
        let store_handle = forge_store::Store::open_in_memory().unwrap();
        let handle = registry
            .insert(
                spawn_session_driver(DriverSpec {
                    cwd: dir.display().to_string(),
                    worktree: None,
                    title: "git-dock".into(),
                    mock: true,
                    model: None,
                    resume: None,
                    temper: None,
                    registry: None,
                    dispatch_coordinator: false,
                    dispatch_worker: false,
                    push: None,
                    apns: None,
                })
                .await
                .unwrap(),
                &store_handle,
            )
            .await;
        let sid = handle.session_id.clone();
        let router = daemon_router(Arc::new(DaemonState {
            registry: registry.clone(),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: Arc::new(forge_store::Store::open_in_memory().unwrap()),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        }));
        let json = |router: Router, request: axum::http::Request<axum::body::Body>| async move {
            let response = router.oneshot(request).await.unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default(),
            )
        };
        let get = |path: String| {
            axum::http::Request::get(path)
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let post = |path: &str, body: serde_json::Value| {
            axum::http::Request::post(path)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap()
        };
        let put = |path: &str, body: serde_json::Value| {
            axum::http::Request::put(path)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap()
        };

        // Unknown session → 404, exactly like every other session-scoped route.
        let (status, _) = json(
            router.clone(),
            get("/tok/api/git/status?session=ghost".into()),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND);

        let (status, body) = json(
            router.clone(),
            get(format!("/tok/api/git/status?session={sid}")),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        // The mock driver writes its own `.forge/` scratch into the cwd, so buckets are checked
        // by membership, not by index.
        let paths = |bucket: &serde_json::Value| {
            bucket
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
        };
        let row = |bucket: &serde_json::Value, want: &str| {
            bucket
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["path"] == want)
                .cloned()
                .unwrap_or_default()
        };
        let tracked = row(&body["unstaged"], "tracked.txt");
        assert_eq!(tracked["status"], "M");
        assert_eq!(tracked["adds"], 2);
        assert_eq!(tracked["dels"], 1);
        assert!(paths(&body["untracked"]).contains(&"fresh.txt".to_string()));
        assert!(paths(&body["staged"]).is_empty());

        // A tracked file's working-tree diff carries real hunks with gutter-prefixed lines.
        let (status, body) = json(
            router.clone(),
            get(format!(
                "/tok/api/git/diff?session={sid}&path=tracked.txt&staged=false"
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body["files"][0]["adds"], 2);
        assert!(body["files"][0]["hunks"][0]["header"]
            .as_str()
            .unwrap()
            .starts_with("@@"));

        // An untracked file has no git diff at all — it renders as all-additions, not as empty.
        let (_, body) = json(
            router.clone(),
            get(format!(
                "/tok/api/git/diff?session={sid}&path=fresh.txt&staged=false"
            )),
        )
        .await;
        assert_eq!(body["files"][0]["kind"], "created");
        assert_eq!(body["files"][0]["hunks"][0]["lines"][0], "+brand new");

        // Traversal is refused before git ever runs.
        let (status, body) = json(
            router.clone(),
            get(format!(
                "/tok/api/git/diff?session={sid}&path=../../etc/passwd"
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("inside"));
        let (status, _) = json(
            router.clone(),
            post(
                "/tok/api/git/stage",
                serde_json::json!({ "session": sid, "paths": ["/etc/passwd"] }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

        // Committing with nothing staged is a 400, not an empty commit.
        let (status, _) = json(
            router.clone(),
            post(
                "/tok/api/git/commit",
                serde_json::json!({ "session": sid, "message": "nope" }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

        // Stage → the file moves buckets; unstage → it moves back.
        let (status, _) = json(
            router.clone(),
            post(
                "/tok/api/git/stage",
                serde_json::json!({ "session": sid, "paths": ["tracked.txt", "fresh.txt"] }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        let (_, body) = json(
            router.clone(),
            get(format!("/tok/api/git/status?session={sid}")),
        )
        .await;
        let staged = paths(&body["staged"]);
        assert!(staged.contains(&"tracked.txt".to_string()));
        assert!(staged.contains(&"fresh.txt".to_string()));
        assert!(!paths(&body["untracked"]).contains(&"fresh.txt".to_string()));

        let (status, _) = json(
            router.clone(),
            post(
                "/tok/api/git/unstage",
                serde_json::json!({ "session": sid, "paths": ["fresh.txt"] }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        let (_, body) = json(
            router.clone(),
            get(format!("/tok/api/git/status?session={sid}")),
        )
        .await;
        assert_eq!(paths(&body["staged"]), vec!["tracked.txt".to_string()]);
        assert!(paths(&body["untracked"]).contains(&"fresh.txt".to_string()));

        // Commit only what is staged, and report the real sha.
        let (status, body) = json(
            router.clone(),
            post(
                "/tok/api/git/commit",
                serde_json::json!({ "session": sid, "message": "dock commit" }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        let sha = body["sha"].as_str().unwrap().to_string();
        assert_eq!(sha.len(), 40, "a real object id, not a placeholder");
        assert_eq!(body["summary"], "dock commit");
        assert_eq!(
            git_stdout(&dir, &["rev-parse", "HEAD"]).unwrap(),
            sha,
            "the daemon reported the commit git actually made"
        );

        // A session with no worktree has no fork point — the cross-session diff refuses rather
        // than inventing a base.
        let (status, _) = json(router.clone(), get(format!("/tok/api/sessions/{sid}/diff"))).await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

        // Workspace browsing/search/editing resolves from this same session root. Repository
        // metadata is hidden, traversal is rejected, and a stale hash cannot overwrite a file.
        let (status, body) = json(
            router.clone(),
            get(format!("/tok/api/workspace/entries?session={sid}&path=")),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        let workspace_paths = body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["path"].as_str())
            .collect::<Vec<_>>();
        assert!(workspace_paths.contains(&"tracked.txt"));
        assert!(!workspace_paths.contains(&".git"));

        let (status, opened) = json(
            router.clone(),
            get(format!(
                "/tok/api/workspace/file?session={sid}&path=tracked.txt"
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        let opened_hash = opened["hash"].as_str().unwrap().to_string();
        assert_eq!(opened["content"], "one\nTWO\nthree\n");

        let (status, body) = json(
            router.clone(),
            get(format!(
                "/tok/api/workspace/search?session={sid}&q=tracked&mode=files"
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(body["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|result| result["path"] == "tracked.txt"));

        let (status, _) = json(
            router.clone(),
            get(format!(
                "/tok/api/workspace/file?session={sid}&path=../../etc/passwd"
            )),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

        let (status, body) = json(
            router.clone(),
            put(
                "/tok/api/workspace/file",
                serde_json::json!({
                    "session": sid,
                    "path": "tracked.txt",
                    "content": "stale write\n",
                    "expected_hash": "not-the-opened-hash"
                }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CONFLICT);
        assert!(body["error"].as_str().unwrap().contains("changed"));
        assert_eq!(
            std::fs::read_to_string(dir.join("tracked.txt")).unwrap(),
            "one\nTWO\nthree\n"
        );

        let (status, body) = json(
            router.clone(),
            put(
                "/tok/api/workspace/file",
                serde_json::json!({
                    "session": sid,
                    "path": "tracked.txt",
                    "content": "saved from workspace\n",
                    "expected_hash": opened_hash
                }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body["content"], "saved from workspace\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("tracked.txt")).unwrap(),
            "saved from workspace\n"
        );

        // Branch/worktree browser is session-scoped and refuses mutation while this shared
        // workspace is dirty. Once clean, create+switch and switch-back are real git operations.
        let (status, body) = json(
            router.clone(),
            get(format!("/tok/api/git/branches?session={sid}")),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body["current"].as_str(), Some(initial_branch.as_str()));
        assert!(body["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |branch| branch["name"].as_str() == Some(initial_branch.as_str())
                    && branch["current"] == true
            ));
        assert!(body["actions_blocked_reason"].is_string());

        std::fs::write(dir.join(".git/info/exclude"), ".forge/\ngit-test.db*\n").unwrap();
        git(&["add", "tracked.txt", "fresh.txt"]);
        git(&["commit", "-qm", "workspace save"]);
        let (status, body) = json(
            router.clone(),
            get(format!("/tok/api/git/branches?session={sid}")),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(body["actions_blocked_reason"].is_null());

        let (status, body) = json(
            router.clone(),
            post(
                "/tok/api/git/branches",
                serde_json::json!({ "session": sid, "name": "feature/branch-ui" }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body["branch"], "feature/branch-ui");
        assert_eq!(
            git_stdout(&dir, &["branch", "--show-current"]).unwrap(),
            "feature/branch-ui"
        );

        let (status, body) = json(
            router.clone(),
            post(
                "/tok/api/git/switch",
                serde_json::json!({ "session": sid, "branch": initial_branch.clone() }),
            ),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body["branch"].as_str(), Some(initial_branch.as_str()));
        assert_eq!(
            git_stdout(&dir, &["branch", "--show-current"]).unwrap(),
            initial_branch
        );

        // The changelog route is session-independent and returns parsed releases.
        let (status, body) = json(router.clone(), get("/tok/api/changelog?limit=2".into())).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 2);
        assert!(!body[0]["entries"].as_array().unwrap().is_empty());

        // Schedules list the REAL registry — empty here (in-memory store), never mock rows.
        let (status, body) = json(router.clone(), get("/tok/api/schedules".into())).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(body.as_array().unwrap().is_empty());

        // Workflow rows now carry the metadata fields, with `runs` honestly empty.
        let (status, body) = json(
            router.clone(),
            get(format!("/tok/api/workflows?session={sid}")),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(body.is_array());

        handle.shutdown();
        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session the chat can show (persisted) but the registry has not loaded must still answer
    /// the git dock, including a detached-HEAD worktree; only an id the store has never seen is a
    /// 404, and that 404 carries a JSON error the client can show.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn git_dock_resolves_persisted_sessions_the_registry_has_not_loaded() {
        use tower::ServiceExt;

        let _env = FORGE_DB_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("forge-serve-git-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("git-store.db"));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .output()
                .expect("git must be on PATH for this test");
            assert!(ok.status.success(), "git {args:?}: {ok:?}");
        };
        git(&repo, &["init", "-q", "."]);
        git(&repo, &["config", "user.email", "test@forge.local"]);
        git(&repo, &["config", "user.name", "Forge Test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("tracked.txt"), "one\n").unwrap();
        git(&repo, &["add", "tracked.txt"]);
        git(
            &repo,
            &["-c", "core.hooksPath=/dev/null", "commit", "-qm", "init"],
        );
        let detached = dir.join("detached");
        git(
            &repo,
            &["worktree", "add", "--detach", detached.to_str().unwrap()],
        );
        std::fs::write(detached.join("tracked.txt"), "one\nchanged\n").unwrap();

        let store = Arc::new(crate::open_store().unwrap());
        let plain = store
            .create_session(repo.to_str().unwrap(), "default")
            .unwrap();
        let wt = store
            .create_session(repo.to_str().unwrap(), "default")
            .unwrap();
        store
            .set_session_worktree(&wt, detached.to_str().unwrap())
            .unwrap();
        let gone = store
            .create_session(dir.join("missing").to_str().unwrap(), "default")
            .unwrap();

        let router = daemon_router(Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        }));
        let get = |path: String| {
            let router = router.clone();
            async move {
                let response = router
                    .oneshot(
                        axum::http::Request::get(path)
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default(),
                )
            }
        };

        let (status, body) = get(format!("/tok/api/git/status?session={plain}")).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["branch"].as_str().map(str::is_empty), Some(false));

        let (status, body) = get(format!("/tok/api/git/status?session={wt}")).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["branch"], "HEAD");
        assert_eq!(body["unstaged"][0]["path"], "tracked.txt");

        let (status, body) = get(format!("/tok/api/git/branches?session={wt}")).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");

        let (status, body) = get(format!(
            "/tok/api/git/diff?session={wt}&path=tracked.txt&staged=false"
        ))
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");

        let (status, body) = get(format!("/tok/api/git/status?session={gone}")).await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("no working directory"));

        let (status, body) = get("/tok/api/git/status?session=ghost".into()).await;
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "no such session");

        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn daemon_token_rejects_a_corrupted_file() {
        let dir = std::env::temp_dir().join(format!("forge-serve-token2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("serve-token");
        std::fs::write(&path, "not hex at all!!").unwrap();
        let t = daemon_token_at(&path, false).unwrap();
        assert_eq!(t.len(), 32, "corrupted token is replaced, not trusted");
        assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Resume failures are classified with stable `code`s: a deleted recorded workspace and a
    /// deleted recorded worktree are different remedies (restore that directory / pick another
    /// session) than a mistyped request `cwd`, and neither path deletes or rewrites the
    /// session's recorded data.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_classifies_missing_workspace_and_worktree() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("forge-serve-resume-cls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("FORGE_DB", dir.join("resume-cls.db"));
        let store = Arc::new(crate::open_store().unwrap());

        // A session whose recorded workspace has since been deleted.
        let gone_ws = dir.join("gone-workspace");
        std::fs::create_dir_all(&gone_ws).unwrap();
        let ws_id = store
            .create_session(gone_ws.to_str().unwrap(), "default")
            .unwrap();
        std::fs::remove_dir_all(&gone_ws).unwrap();

        // A session whose workspace exists but whose recorded worktree is gone.
        let live_ws = dir.join("live-workspace");
        std::fs::create_dir_all(&live_ws).unwrap();
        let wt_sess = store
            .create_session(live_ws.to_str().unwrap(), "default")
            .unwrap();
        store
            .set_session_worktree(&wt_sess, dir.join("gone-worktree").to_str().unwrap())
            .unwrap();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state);
        let resume = |id: &str| {
            axum::http::Request::post("/tok/api/sessions")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({ "resume": id }).to_string(),
                ))
                .unwrap()
        };

        let resp = router.clone().oneshot(resume(&ws_id)).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::GONE);
        assert_eq!(json_body(resp).await["code"], "resume_workspace_missing");

        let resp = router.clone().oneshot(resume(&wt_sess)).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::GONE);
        assert_eq!(json_body(resp).await["code"], "resume_worktree_missing");

        // Nothing was deleted or rewritten: both records still name the missing paths.
        assert_eq!(
            store.session_cwd(&ws_id).unwrap().unwrap(),
            gone_ws.to_str().unwrap()
        );
        assert!(store.session_worktree(&wt_sess).unwrap().is_some());

        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A restart that finds a transcript cut off mid-turn says so in the history and re-drives the
    /// session once; a finished session and one the user stopped on purpose are left alone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restore_redrives_a_cut_off_turn_but_not_finished_or_user_stopped_ones() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FORGE_DB", dir.path().join("restore-redrive.db"));
        let store = Arc::new(crate::open_store().unwrap());
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let mk = |prompt: &str| {
            let id = store
                .create_session(ws.to_str().unwrap(), "default")
                .unwrap();
            store
                .add_message(&id, 0, forge_types::Role::User, prompt, None)
                .unwrap();
            store.set_session_daemon_live(&id, true).unwrap();
            id
        };
        let cut_off = mk("long task");
        let finished = mk("short task");
        store
            .add_message(&finished, 1, forge_types::Role::Assistant, "done", None)
            .unwrap();
        let stopped = mk("stopped task");
        store.note_user_interrupt(&stopped).unwrap();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.path().display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        resurrect_fleet(state.clone()).await;

        let continued = |id: &str| {
            store.load_all_messages(id).unwrap().iter().any(|m| {
                m.role == forge_types::Role::User
                    && m.content == crate::serve_restart_redrive::CONTINUE_PROMPT
            })
        };
        let noted = |id: &str| {
            store
                .load_all_messages(id)
                .unwrap()
                .iter()
                .any(|m| m.content.starts_with(forge_store::RESTART_INTERRUPT_NOTE))
        };
        assert!(
            noted(&cut_off),
            "the history says a restart cut the turn off"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !continued(&cut_off) {
            assert!(
                std::time::Instant::now() < deadline,
                "the cut-off session was never re-driven: {:?}",
                store
                    .load_all_messages(&cut_off)
                    .unwrap()
                    .iter()
                    .map(|m| (
                        m.role,
                        m.visibility,
                        m.content.chars().take(60).collect::<String>()
                    ))
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        for id in [&finished, &stopped] {
            assert!(!noted(id) && !continued(id), "left alone");
        }
        let count = store
            .load_all_messages(&cut_off)
            .unwrap()
            .iter()
            .filter(|m| m.content == crate::serve_restart_redrive::CONTINUE_PROMPT)
            .count();
        assert_eq!(count, 1, "re-driven exactly once");

        std::env::remove_var("FORGE_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon restart must not drop what a session had lined up behind its running turn, nor a
    /// session that was created but never prompted: both come back, and the queue runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restore_brings_back_queued_prompts_and_never_prompted_sessions() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FORGE_DB", dir.path().join("restore-queue.db"));
        let store = Arc::new(crate::open_store().unwrap());
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let queued_id = store
            .create_session(ws.to_str().unwrap(), "default")
            .unwrap();
        store
            .add_message(&queued_id, 0, forge_types::Role::User, "first", None)
            .unwrap();
        store
            .set_session_queued_prompts(
                &queued_id,
                &[forge_store::QueuedPrompt::text("queued before the restart")],
            )
            .unwrap();
        let imaged_id = store
            .create_session(ws.to_str().unwrap(), "default")
            .unwrap();
        store
            .add_message(&imaged_id, 0, forge_types::Role::User, "first", None)
            .unwrap();
        store
            .set_session_queued_prompts(
                &imaged_id,
                &[forge_store::QueuedPrompt {
                    text: "what is in this screenshot".into(),
                    had_images: true,
                }],
            )
            .unwrap();
        store.set_session_daemon_live(&imaged_id, true).unwrap();
        store.set_session_daemon_live(&queued_id, true).unwrap();
        let never_prompted = store
            .create_session(ws.to_str().unwrap(), "default")
            .unwrap();
        store
            .set_session_daemon_live(&never_prompted, true)
            .unwrap();

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.path().display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        resurrect_fleet(state.clone()).await;

        assert!(state.registry.get(&never_prompted).await.is_some());
        assert!(state.registry.get(&queued_id).await.is_some());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let ran = store.load_messages(&queued_id).unwrap().iter().any(|m| {
                m.role == forge_types::Role::User && m.content == "queued before the restart"
            });
            if ran {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the restored queue never ran"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let ran = store.load_messages(&imaged_id).unwrap().iter().any(|m| {
                m.role == forge_types::Role::User
                    && m.content.contains("images that were lost")
                    && m.content.ends_with("what is in this screenshot")
            });
            if ran {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the imaged prompt ran without saying its images were lost"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        for _ in 0..50 {
            if store.session_queued_prompts(&queued_id).unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            store.session_queued_prompts(&queued_id).unwrap().is_empty(),
            "a prompt that ran is no longer persisted as queued"
        );

        std::env::remove_var("FORGE_DB");
    }

    /// A session whose recorded workspace is gone fails every restore with 410. It must be
    /// dropped from the restored fleet (record kept) so later restarts skip it, and it must not
    /// spend the restore budget that live sessions behind it need.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restore_tombstones_gone_sessions_and_still_reaches_live_ones() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FORGE_DB", dir.path().join("restore-tomb.db"));
        let store = Arc::new(crate::open_store().unwrap());

        let live_ws = dir.path().join("live-workspace");
        std::fs::create_dir_all(&live_ws).unwrap();
        let live_id = store
            .create_session(live_ws.to_str().unwrap(), "default")
            .unwrap();
        store
            .add_message(&live_id, 0, forge_types::Role::User, "hi", None)
            .unwrap();
        store.set_session_daemon_live(&live_id, true).unwrap();
        let mut dead = Vec::new();
        for n in 0..RESURRECT_LIMIT + 1 {
            let ws = dir.path().join(format!("dead-{n}"));
            std::fs::create_dir_all(&ws).unwrap();
            let id = store
                .create_session(ws.to_str().unwrap(), "default")
                .unwrap();
            std::fs::remove_dir_all(&ws).unwrap();
            store
                .add_message(&id, 0, forge_types::Role::User, "hi", None)
                .unwrap();
            store.set_session_daemon_live(&id, true).unwrap();
            dead.push(id);
        }

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.path().display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });

        resurrect_fleet(state.clone()).await;

        assert!(
            state.registry.get(&live_id).await.is_some(),
            "dead sessions ahead of it must not exhaust the restore budget"
        );
        let still_live = store.daemon_live_sessions().unwrap();
        assert!(
            dead.iter().all(|id| !still_live.contains(id)),
            "410 sessions must be tombstoned: {still_live:?}"
        );
        assert!(still_live.contains(&live_id));
        assert!(
            dead.iter().all(|id| store.session_exists(id).unwrap()),
            "the session records themselves are kept"
        );

        std::env::remove_var("FORGE_DB");
    }

    /// The restarted daemon's restore must leave a session a terminal still has open with that
    /// terminal. A chat whose loop is stalled stops beating for longer than the staleness window
    /// while its process and control channel live on; resuming the session beside it put two
    /// drivers on one transcript and cleared the chat's presence for good.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restore_leaves_a_stalled_but_live_terminal_its_session() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("restore-terminal.db");
        std::env::set_var("FORGE_DB", &db);
        let store = Arc::new(crate::open_store().unwrap());
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        // The chat's control channel: answers on its token path, like `remote::start` does.
        let control = axum::Router::new().route("/tok", axum::routing::get(|| async { "page" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let control_url = format!("http://{}/tok", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, control).await.unwrap();
        });

        let backdate = |id: &str| {
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute(
                    "UPDATE session SET local_last_seen = strftime('%s','now') - 300 WHERE id = ?1",
                    [id],
                )
                .unwrap();
        };
        let mk = |text: &str| {
            let id = store
                .create_session(ws.to_str().unwrap(), "default")
                .unwrap();
            store
                .add_message(&id, 0, forge_types::Role::User, text, None)
                .unwrap();
            store.set_session_daemon_live(&id, true).unwrap();
            id
        };
        // Held by a chat that stopped beating five minutes ago but still answers.
        let stalled = mk("typed in a stalled chat");
        store.set_session_local_live(&stalled, true).unwrap();
        store
            .set_session_local_control_url(&stalled, Some(&control_url))
            .unwrap();
        backdate(&stalled);
        // Held by a chat that was killed: stale, and nothing listens where it was.
        let killed = mk("typed in a killed chat");
        store.set_session_local_live(&killed, true).unwrap();
        store
            .set_session_local_control_url(&killed, Some("http://127.0.0.1:1/tok"))
            .unwrap();
        backdate(&killed);
        // No terminal at all: the daemon's own.
        let hosted = mk("started in the daemon");

        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.path().display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        resurrect_fleet(state.clone()).await;

        assert!(
            state.registry.get(&stalled).await.is_none(),
            "a session the stalled-but-live chat holds must not get a second driver"
        );
        assert!(
            store.local_claim(&stalled).unwrap().is_some(),
            "the chat's claim is untouched, not cleared by a resume"
        );
        assert!(
            !store.daemon_live_sessions().unwrap().contains(&stalled),
            "the daemon stops claiming a session that lives in a terminal"
        );
        assert!(
            state.registry.get(&killed).await.is_some(),
            "a dead terminal's leftover claim must not strand the session"
        );
        assert!(state.registry.get(&hosted).await.is_some());

        std::env::remove_var("FORGE_DB");
    }

    /// `POST /api/sessions` with a `prompt` runs the session's first turn immediately — the
    /// server-side counterpart of a client sending `RemoteInput::Prompt` over the WS right after
    /// create, added so the app never has to win a race between "the new session's socket
    /// reaches open" and "the screen is still mounted" just to deliver the very first prompt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_session_runs_its_first_turn_from_the_prompt_field() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FORGE_DB", dir.path().join("prompt-turn.db"));
        let store = Arc::new(crate::open_store().unwrap());
        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.path().display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state.clone());

        let resp = router
            .clone()
            .oneshot(post_json_req(
                "/api/sessions",
                serde_json::json!({ "prompt": "mock:write please" }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let id = json_body(resp).await["id"]
            .as_str()
            .expect("create-session response carries an id")
            .to_string();

        let handle = state
            .registry
            .get(&id)
            .await
            .expect("the created session is registered live");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !handle.snapshot_rx.borrow().snapshot.busy {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the prompt field never started a turn"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        std::env::remove_var("FORGE_DB");
    }

    /// A blank/whitespace-only `prompt` is exactly "no prompt" — it must not start a turn (an
    /// empty first message would otherwise burn a step on nothing).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_session_ignores_a_blank_prompt() {
        let _env = FORGE_DB_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FORGE_DB", dir.path().join("prompt-blank.db"));
        let store = Arc::new(crate::open_store().unwrap());
        let state = Arc::new(DaemonState {
            registry: Arc::new(SessionRegistry::new()),
            terminals: Arc::new(crate::serve_terminal::TerminalRegistry::new()),
            store: store.clone(),
            base: "/tok".into(),
            mock: true,
            default_cwd: dir.path().display().to_string(),
            project_roots: Vec::new(),
            push: None,
            apns: None,
            voice: crate::voice::VoiceState::new(),
            anywhere_enable: tokio::sync::watch::channel(false).0,
        });
        let router = daemon_router(state.clone());

        let resp = router
            .clone()
            .oneshot(post_json_req(
                "/api/sessions",
                serde_json::json!({ "prompt": "   " }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let id = json_body(resp).await["id"]
            .as_str()
            .expect("create-session response carries an id")
            .to_string();
        let handle = state
            .registry
            .get(&id)
            .await
            .expect("the created session is registered live");

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !handle.snapshot_rx.borrow().snapshot.busy,
            "a blank prompt must not start a turn"
        );

        std::env::remove_var("FORGE_DB");
    }

    #[test]
    fn daemon_token_reports_unwritable_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("not-a-directory");
        std::fs::write(&parent, b"occupied").unwrap();
        let error = daemon_token_at(&parent.join("serve-token"), false)
            .expect_err("token creation must fail when its parent is a file");
        let message = error.to_string();
        assert!(message.contains("creating token directory"), "{message}");
        assert!(message.contains("not-a-directory"), "{message}");
    }
}
