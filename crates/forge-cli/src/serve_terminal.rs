//! `forge serve` terminal sessions.
//!
//! A terminal is owned by the daemon, not by one WebSocket. Clients attach to a stable
//! `(session, terminal)` key, receive a bounded history snapshot, and can disconnect/reconnect
//! without killing the PTY. Up to [`MAX_TERMINALS_PER_SESSION`] shells may exist per Forge session.
//!
//! Wire protocol:
//! - `WS {base}/ws/terminal?session=<id>&terminal=term-1[&cols=&rows=&restart=true]`
//! - client text: `input`, `resize`, `clear`, or `close` tagged JSON frames
//! - server binary: raw PTY bytes
//! - server text: bounded `status` (with `exit_code` once a shell has exited on its own) and
//!   `cleared` control frames
//! - a `close` frame discards the terminal and its snapshot, including after its shell has exited
//!
//! Security: the client never supplies a cwd. The live Forge session determines the worktree/cwd,
//! and terminal ids are validated as short opaque labels. The daemon token already grants agent
//! command execution on the same machine, so this endpoint adds no broader privilege.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::Response;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use tokio::sync::{broadcast, mpsc, Mutex};

use crate::serve::{err_response, json_response, DaemonState};
use crate::serve_terminal_util::{
    action_of_terminal, clamp_size, now_ms, terminal_id_order, terminal_shell, valid_terminal_id,
};
#[cfg(test)]
use crate::serve_terminal_util::{MAX_COLS, MAX_ROWS, MAX_TERMINAL_ID_BYTES};

const READ_CHUNK_BYTES: usize = 8 * 1024;
const OUTPUT_CHANNEL_CHUNKS: usize = 64;
const COMMAND_CHANNEL_CHUNKS: usize = 64;
const BROADCAST_CHANNEL_EVENTS: usize = 256;
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_HISTORY_BYTES: usize = 2 * 1024 * 1024;
const MAX_TERMINALS_PER_SESSION: usize = 8;
const EXIT_DRAIN_MS: u64 = 250;
/// How long a socket stays open after its shell exited, so the client can discard the terminal.
const EXIT_LINGER: std::time::Duration = std::time::Duration::from_secs(30);
const NO_EXIT_CODE: i64 = -1;

mod actions;

fn default_terminal_id() -> String {
    "term-1".to_string()
}

#[derive(serde::Deserialize)]
pub(crate) struct TerminalQuery {
    #[serde(default)]
    session: String,
    #[serde(default = "default_terminal_id")]
    terminal: String,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
    #[serde(default)]
    restart: bool,
}

#[derive(serde::Deserialize)]
pub(crate) struct TerminalListQuery {
    #[serde(default)]
    session: String,
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TerminalFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
    Clear,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum TerminalStatus {
    Running,
    Exited,
}

impl TerminalStatus {
    fn as_u8(self) -> u8 {
        match self {
            Self::Running => 1,
            Self::Exited => 2,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Running,
            _ => Self::Exited,
        }
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TerminalServerFrame {
    Status {
        status: TerminalStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i64>,
    },
    Cleared,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct TerminalSummary {
    terminal_id: String,
    status: TerminalStatus,
    clients: usize,
    updated_at_ms: u64,
    /// Bumps on every output chunk or clear, so a client can tell a tab it is not looking at has
    /// printed something since it last looked.
    sequence: u64,
    /// The shell's own exit code. Absent while it runs and when it was killed rather than exiting.
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<String>,
}

#[derive(Clone, Eq)]
struct TerminalKey {
    session_id: String,
    terminal_id: String,
}

impl PartialEq for TerminalKey {
    fn eq(&self, other: &Self) -> bool {
        self.session_id == other.session_id && self.terminal_id == other.terminal_id
    }
}

impl Hash for TerminalKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.session_id.hash(state);
        self.terminal_id.hash(state);
    }
}

struct TerminalHistory {
    bytes: VecDeque<u8>,
    sequence: u64,
}

impl TerminalHistory {
    fn new() -> Self {
        Self {
            bytes: VecDeque::new(),
            sequence: 0,
        }
    }

    fn append(&mut self, bytes: &[u8]) -> u64 {
        self.sequence = self.sequence.saturating_add(1);
        self.bytes.extend(bytes.iter().copied());
        while self.bytes.len() > MAX_HISTORY_BYTES {
            self.bytes.pop_front();
        }
        self.sequence
    }

    fn clear(&mut self) -> u64 {
        self.sequence = self.sequence.saturating_add(1);
        self.bytes.clear();
        self.sequence
    }

    fn snapshot(&self) -> (u64, Vec<u8>) {
        (self.sequence, self.bytes.iter().copied().collect())
    }
}

#[derive(Clone)]
enum TerminalEvent {
    Output { sequence: u64, bytes: Vec<u8> },
    Cleared { sequence: u64 },
    Status(TerminalStatus),
}

enum TerminalCommand {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Kill,
}

struct TerminalHandle {
    key: TerminalKey,
    commands: mpsc::Sender<TerminalCommand>,
    events: broadcast::Sender<TerminalEvent>,
    history: Arc<Mutex<TerminalHistory>>,
    status: Arc<AtomicU8>,
    clients: AtomicUsize,
    updated_at_ms: AtomicU64,
    sequence: AtomicU64,
    exit_code: AtomicI64,
    pid: Option<u32>,
}

impl TerminalHandle {
    fn exit_code(&self) -> Option<i64> {
        let code = self.exit_code.load(Ordering::Acquire);
        (code != NO_EXIT_CODE).then_some(code)
    }

    fn status_frame(&self, status: TerminalStatus) -> TerminalServerFrame {
        TerminalServerFrame::Status {
            exit_code: if status == TerminalStatus::Exited {
                self.exit_code()
            } else {
                None
            },
            status,
        }
    }

    fn status(&self) -> TerminalStatus {
        TerminalStatus::from_u8(self.status.load(Ordering::Acquire))
    }

    fn touch(&self) {
        self.updated_at_ms.store(now_ms(), Ordering::Release);
    }

    async fn clear(&self) {
        let sequence = self.history.lock().await.clear();
        self.sequence.store(sequence, Ordering::Release);
        self.touch();
        let _ = self.events.send(TerminalEvent::Cleared { sequence });
    }

    fn summary(&self) -> TerminalSummary {
        TerminalSummary {
            terminal_id: self.key.terminal_id.clone(),
            status: self.status(),
            clients: self.clients.load(Ordering::Acquire),
            updated_at_ms: self.updated_at_ms.load(Ordering::Acquire),
            sequence: self.sequence.load(Ordering::Acquire),
            exit_code: self.exit_code(),
            action: action_of_terminal(&self.key.terminal_id).map(str::to_string),
        }
    }
}

mod guard;
mod scrollback;

use guard::TerminalClientGuard;

#[derive(Default)]
pub(crate) struct TerminalRegistry {
    terminals: Mutex<HashMap<TerminalKey, Arc<TerminalHandle>>>,
}

impl TerminalRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    async fn ensure(
        &self,
        key: TerminalKey,
        cwd: String,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<TerminalHandle>, String> {
        self.ensure_within(key, cwd, cols, rows, 0)
            .await
            .map_err(|refusal| match refusal {
                Refusal::HostCap(message) | Refusal::Other(message) => message,
            })
    }

    /// [`Self::ensure`] under the host-wide `[host] max_terminals` ceiling (`0` = none). Terminals
    /// whose shell has exited do not count against it.
    async fn ensure_within(
        &self,
        key: TerminalKey,
        cwd: String,
        cols: u16,
        rows: u16,
        host_limit: u32,
    ) -> Result<Arc<TerminalHandle>, Refusal> {
        let mut terminals = self.terminals.lock().await;
        if let Some(existing) = terminals.get(&key) {
            return Ok(existing.clone());
        }
        let open = terminals
            .values()
            .filter(|handle| handle.status() != TerminalStatus::Exited)
            .count();
        if let Some(message) = crate::host_caps::terminals_refusal(open, host_limit) {
            return Err(Refusal::HostCap(message));
        }
        let count = terminals
            .keys()
            .filter(|candidate| candidate.session_id == key.session_id)
            .count();
        if count >= MAX_TERMINALS_PER_SESSION {
            return Err(Refusal::Other(format!(
                "a session may have at most {MAX_TERMINALS_PER_SESSION} terminals"
            )));
        }
        let handle = spawn_terminal(key.clone(), cwd, cols, rows, None).map_err(Refusal::Other)?;
        terminals.insert(key, handle.clone());
        Ok(handle)
    }

    async fn close(&self, key: &TerminalKey) -> bool {
        let handle = self.terminals.lock().await.remove(key);
        if let Some(handle) = handle {
            let _ = handle.commands.send(TerminalCommand::Kill).await;
            true
        } else {
            false
        }
    }

    /// Start the session's first terminal before anyone asks for it, so opening the dock attaches
    /// to a shell that is already running. A host that caps terminals is left alone: an unused
    /// shell must not use up a slot a person asked for.
    pub(crate) async fn prewarm(&self, session_id: &str, cwd: String) {
        if cwd.is_empty()
            || crate::host_caps::terminal_limit() != 0
            || !forge_config::load().unwrap_or_default().terminal.prewarm
        {
            return;
        }
        let key = TerminalKey {
            session_id: session_id.to_string(),
            terminal_id: default_terminal_id(),
        };
        let _ = self.ensure_within(key, cwd, 80, 24, 0).await;
    }

    pub(crate) async fn close_session(&self, session_id: &str) {
        let handles = {
            let mut terminals = self.terminals.lock().await;
            let keys: Vec<_> = terminals
                .keys()
                .filter(|key| key.session_id == session_id)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| terminals.remove(&key))
                .collect::<Vec<_>>()
        };
        for handle in handles {
            let _ = handle.commands.send(TerminalCommand::Kill).await;
        }
    }

    pub(crate) async fn diagnostic_counts(&self) -> (usize, usize) {
        let terminals = self.terminals.lock().await;
        let clients = terminals
            .values()
            .map(|handle| handle.clients.load(Ordering::Acquire))
            .sum();
        (terminals.len(), clients)
    }

    async fn list(&self, session_id: &str) -> Vec<TerminalSummary> {
        let handles = self
            .terminals
            .lock()
            .await
            .iter()
            .filter(|(key, _)| key.session_id == session_id)
            .map(|(_, handle)| handle.clone())
            .collect::<Vec<_>>();
        let mut summaries = handles
            .into_iter()
            .map(|handle| handle.summary())
            .collect::<Vec<_>>();
        summaries.sort_by(|left, right| terminal_id_order(&left.terminal_id, &right.terminal_id));
        summaries
    }
}

fn spawn_terminal(
    key: TerminalKey,
    cwd: String,
    cols: u16,
    rows: u16,
    run: Option<&str>,
) -> Result<Arc<TerminalHandle>, String> {
    let size = PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system()
        .openpty(size)
        .map_err(|error| format!("failed to open a pty: {error}"))?;

    let (shell, shell_args) = terminal_shell();
    let run_args = run.map(|line| actions::run_args(&shell, line));
    let mut command = CommandBuilder::new(shell);
    command.args(run_args.unwrap_or(shell_args));
    command.cwd(&cwd);
    command.env("TERM", "xterm-256color");
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| format!("failed to start a shell in {cwd}: {error}"))?;
    drop(pair.slave);
    let pid = child.process_id();

    let mut reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(error) => {
            let _ = child.kill();
            return Err(format!("failed to attach terminal reader: {error}"));
        }
    };
    let writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(error) => {
            let _ = child.kill();
            return Err(format!("failed to attach terminal writer: {error}"));
        }
    };
    let mut killer = child.clone_killer();
    let master = pair.master;

    let (output_tx, mut output_rx) = mpsc::channel::<Vec<u8>>(OUTPUT_CHANNEL_CHUNKS);
    // Plain threads, not the runtime's blocking pool: these block on the pty and the shell, which
    // outside processes can hold open (a shell that ignores EOF, a daemon its rc file started).
    // A runtime waits for every blocking-pool task when it shuts down, so one such terminal left
    // a test runtime, or the daemon's, waiting forever. A detached thread ends with the process.
    let reader_thread = std::thread::Builder::new()
        .name("terminal-reader".into())
        .spawn(move || {
            let mut buffer = [0u8; READ_CHUNK_BYTES];
            loop {
                match std::io::Read::read(&mut reader, &mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        if output_tx.blocking_send(buffer[..read].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

    let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(COMMAND_CHANNEL_CHUNKS);
    let writer_thread = std::thread::Builder::new()
        .name("terminal-writer".into())
        .spawn(move || {
            let mut writer = writer;
            while let Some(chunk) = input_rx.blocking_recv() {
                use std::io::Write;
                if writer.write_all(&chunk).is_err() || writer.flush().is_err() {
                    break;
                }
            }
        });

    let (exit_tx, mut exit_rx) = mpsc::channel::<Option<i64>>(1);
    let wait_thread = std::thread::Builder::new()
        .name("terminal-wait".into())
        .spawn(move || {
            let code = child
                .wait()
                .ok()
                .map(|status| i64::from(status.exit_code()));
            let _ = exit_tx.blocking_send(code);
        });
    if let Some(error) = [reader_thread.err(), writer_thread.err(), wait_thread.err()]
        .into_iter()
        .flatten()
        .next()
    {
        let _ = killer.kill();
        return Err(format!("failed to start a terminal thread: {error}"));
    }

    let (commands, mut command_rx) = mpsc::channel(COMMAND_CHANNEL_CHUNKS);
    let (events, _) = broadcast::channel(BROADCAST_CHANNEL_EVENTS);
    let history = Arc::new(Mutex::new(TerminalHistory::new()));
    let status = Arc::new(AtomicU8::new(TerminalStatus::Running.as_u8()));
    let handle = Arc::new(TerminalHandle {
        key,
        commands,
        events: events.clone(),
        history: history.clone(),
        status: status.clone(),
        clients: AtomicUsize::new(0),
        updated_at_ms: AtomicU64::new(now_ms()),
        sequence: AtomicU64::new(0),
        exit_code: AtomicI64::new(NO_EXIT_CODE),
        pid,
    });
    let runtime_handle = handle.clone();
    let is_action = run.is_some();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                output = output_rx.recv() => {
                    let Some(bytes) = output else {
                        // The pty closed, which is how a shell exiting shows up first; its exit
                        // status follows within moments.
                        let wait = std::time::Duration::from_millis(EXIT_DRAIN_MS * 4);
                        if let Ok(Some(Some(code))) = tokio::time::timeout(wait, exit_rx.recv()).await {
                            runtime_handle.exit_code.store(code, Ordering::Release);
                        }
                        break;
                    };
                    let sequence = history.lock().await.append(&bytes);
                    runtime_handle.sequence.store(sequence, Ordering::Release);
                    runtime_handle.touch();
                    let _ = events.send(TerminalEvent::Output { sequence, bytes });
                }
                command = command_rx.recv() => {
                    match command {
                        Some(TerminalCommand::Input(bytes)) => {
                            runtime_handle.touch();
                            if input_tx.send(bytes).await.is_err() {
                                break;
                            }
                        }
                        Some(TerminalCommand::Resize { cols, rows }) => {
                            let (cols, rows) = clamp_size(Some(cols), Some(rows));
                            let _ = master.resize(PtySize {
                                rows,
                                cols,
                                pixel_width: 0,
                                pixel_height: 0,
                            });
                        }
                        Some(TerminalCommand::Kill) | None => {
                            if is_action {
                                actions::terminate_group(pid);
                            }
                            let _ = killer.kill();
                            break;
                        }
                    }
                }
                code = exit_rx.recv() => {
                    // The shell is gone but its last words may still sit in the pipe; a client
                    // that attaches later replays them from the snapshot, so they must land.
                    let drain = std::time::Duration::from_millis(EXIT_DRAIN_MS);
                    while let Ok(Some(bytes)) = tokio::time::timeout(drain, output_rx.recv()).await {
                        let sequence = history.lock().await.append(&bytes);
                        runtime_handle.sequence.store(sequence, Ordering::Release);
                        let _ = events.send(TerminalEvent::Output { sequence, bytes });
                    }
                    if let Some(code) = code.flatten() {
                        runtime_handle.exit_code.store(code, Ordering::Release);
                    }
                    break;
                }
            }
        }

        status.store(TerminalStatus::Exited.as_u8(), Ordering::Release);
        runtime_handle.touch();
        let _ = events.send(TerminalEvent::Status(TerminalStatus::Exited));
        drop(input_tx);
        if is_action {
            actions::terminate_group(pid);
        }
        drop(master);
        let _ = killer.kill();
    });

    Ok(handle)
}

pub(crate) async fn terminal_list(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<TerminalListQuery>,
) -> Response {
    if state.registry.get(&params.session).await.is_none() {
        return err_response(axum::http::StatusCode::NOT_FOUND, "session not found");
    }
    json_response(&state.terminals.list(&params.session).await)
}

pub(crate) async fn terminal_ws(
    State(state): State<Arc<DaemonState>>,
    axum::Extension(auth): axum::Extension<crate::serve_clients::ClientAuth>,
    Query(params): Query<TerminalQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(session) = state.registry.get(&params.session).await else {
        return err_response(axum::http::StatusCode::NOT_FOUND, "session not found");
    };
    if !valid_terminal_id(&params.terminal) {
        return err_response(axum::http::StatusCode::BAD_REQUEST, "invalid terminal id");
    }
    let cwd = session.worktree.clone().unwrap_or_else(|| session.cwd());
    if cwd.is_empty() {
        return err_response(
            axum::http::StatusCode::BAD_REQUEST,
            "session has no working directory",
        );
    }

    let key = TerminalKey {
        session_id: params.session,
        terminal_id: params.terminal,
    };
    let (cols, rows) = clamp_size(params.cols, params.rows);
    if let Some(refusal) = actions::prepare_terminal(&state, &key, params.restart).await {
        return refusal;
    }
    let terminal = match state
        .terminals
        .ensure_within(
            key.clone(),
            cwd,
            cols,
            rows,
            crate::host_caps::terminal_limit(),
        )
        .await
    {
        Ok(terminal) => terminal,
        Err(Refusal::HostCap(message)) => {
            // A refused upgrade carries no body a browser socket can read, so accept it and
            // close at once with an application code the client turns into a notice.
            return ws.on_upgrade(move |mut socket| async move {
                let _ = socket
                    .send(WsMessage::Close(Some(axum::extract::ws::CloseFrame {
                        code: crate::host_caps::TERMINAL_CLOSE_CODE,
                        reason: message.into(),
                    })))
                    .await;
            });
        }
        Err(Refusal::Other(error)) => {
            return err_response(axum::http::StatusCode::BAD_REQUEST, &error)
        }
    };
    let registry = state.terminals.clone();
    let going_away = state.registry.signals.going_away_rx();
    crate::serve_access::upgrade_until_revoked(ws, auth, move |socket| {
        attach_terminal(socket, terminal, registry, key, going_away)
    })
}

async fn send_server_frame(socket: &mut WebSocket, frame: TerminalServerFrame) -> bool {
    let Ok(json) = serde_json::to_string(&frame) else {
        return false;
    };
    socket.send(WsMessage::Text(json.into())).await.is_ok()
}

async fn send_history(socket: &mut WebSocket, handle: &TerminalHandle) -> Option<u64> {
    let (sequence, history) = handle.history.lock().await.snapshot();
    if !history.is_empty()
        && socket
            .send(WsMessage::Binary(history.into()))
            .await
            .is_err()
    {
        return None;
    }
    Some(sequence)
}

/// Why [`TerminalRegistry::ensure_within`] would not open another terminal.
enum Refusal {
    HostCap(String),
    Other(String),
}

/// An exited shell keeps its snapshot so the tab can still be read. The client either discards it
/// (a `close` frame: the shell ended cleanly and the tab goes away) or reattaches with `restart`;
/// nothing else is accepted, and a client that does neither is let go after [`EXIT_LINGER`].
async fn linger_after_exit(socket: &mut WebSocket, registry: &TerminalRegistry, key: &TerminalKey) {
    let waiting = async {
        while let Some(Ok(message)) = socket.recv().await {
            match message {
                WsMessage::Text(text) => {
                    if matches!(
                        serde_json::from_str::<TerminalFrame>(&text),
                        Ok(TerminalFrame::Close)
                    ) {
                        registry.close(key).await;
                        return;
                    }
                }
                WsMessage::Close(_) => return,
                _ => {}
            }
        }
    };
    let _ = tokio::time::timeout(EXIT_LINGER, waiting).await;
}

async fn attach_terminal(
    mut socket: WebSocket,
    terminal: Arc<TerminalHandle>,
    registry: Arc<TerminalRegistry>,
    key: TerminalKey,
    mut going_away: tokio::sync::watch::Receiver<bool>,
) {
    let _client = TerminalClientGuard::new(terminal.clone());
    let mut events = terminal.events.subscribe();
    let initial_status = terminal.status();
    if !send_server_frame(&mut socket, terminal.status_frame(initial_status)).await {
        return;
    }
    let Some(mut delivered_sequence) = send_history(&mut socket, &terminal).await else {
        return;
    };
    if initial_status == TerminalStatus::Exited {
        linger_after_exit(&mut socket, &registry, &key).await;
        let _ = socket.send(WsMessage::Close(None)).await;
        return;
    }

    loop {
        tokio::select! {
            event = events.recv() => {
                match event {
                    Ok(TerminalEvent::Output { sequence, bytes }) => {
                        if sequence <= delivered_sequence {
                            continue;
                        }
                        delivered_sequence = sequence;
                        if socket.send(WsMessage::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(TerminalEvent::Cleared { sequence }) => {
                        delivered_sequence = sequence;
                        if !send_server_frame(&mut socket, TerminalServerFrame::Cleared).await {
                            break;
                        }
                    }
                    Ok(TerminalEvent::Status(status)) => {
                        if !send_server_frame(&mut socket, terminal.status_frame(status)).await {
                            break;
                        }
                        if status == TerminalStatus::Exited {
                            linger_after_exit(&mut socket, &registry, &key).await;
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !send_server_frame(&mut socket, TerminalServerFrame::Cleared).await {
                            break;
                        }
                        let Some(sequence) = send_history(&mut socket, &terminal).await else {
                            break;
                        };
                        delivered_sequence = sequence;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = crate::remote::wait_going_away(&mut going_away) => {
                let _ = socket.send(crate::remote::host_restarting_close()).await;
                return;
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        match serde_json::from_str::<TerminalFrame>(&text) {
                            Ok(TerminalFrame::Input { data }) => {
                                if data.len() <= MAX_INPUT_BYTES
                                    && terminal
                                        .commands
                                        .send(TerminalCommand::Input(data.into_bytes()))
                                        .await
                                        .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(TerminalFrame::Resize { cols, rows }) => {
                                if terminal
                                    .commands
                                    .send(TerminalCommand::Resize { cols, rows })
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(TerminalFrame::Clear) => terminal.clear().await,
                            Ok(TerminalFrame::Close) => {
                                registry.close(&key).await;
                                break;
                            }
                            Err(_) => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }

    let _ = socket.send(WsMessage::Close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn key(session_id: &str, terminal_id: &str) -> TerminalKey {
        TerminalKey {
            session_id: session_id.to_string(),
            terminal_id: terminal_id.to_string(),
        }
    }

    async fn wait_for_history(handle: &TerminalHandle, needle: &[u8]) -> Vec<u8> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (_, history) = handle.history.lock().await.snapshot();
                if history.windows(needle.len()).any(|window| window == needle) {
                    return history;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("terminal emitted expected output")
    }

    async fn wait_for_exit(handle: &TerminalHandle) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if handle.status() == TerminalStatus::Exited {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("terminal child exited after registry close");
    }

    #[test]
    fn sizes_are_clamped_to_sane_geometry() {
        assert_eq!(clamp_size(None, None), (80, 24));
        assert_eq!(clamp_size(Some(0), Some(0)), (1, 1));
        assert_eq!(clamp_size(Some(9_000), Some(9_000)), (MAX_COLS, MAX_ROWS));
    }

    #[test]
    fn frames_parse_by_kind_tag() {
        let input: TerminalFrame =
            serde_json::from_str(r#"{"kind":"input","data":"ls\n"}"#).unwrap();
        assert!(matches!(input, TerminalFrame::Input { data } if data == "ls\n"));
        let resize: TerminalFrame =
            serde_json::from_str(r#"{"kind":"resize","cols":120,"rows":40}"#).unwrap();
        assert!(matches!(
            resize,
            TerminalFrame::Resize {
                cols: 120,
                rows: 40
            }
        ));
        assert!(matches!(
            serde_json::from_str::<TerminalFrame>(r#"{"kind":"clear"}"#).unwrap(),
            TerminalFrame::Clear
        ));
        assert!(serde_json::from_str::<TerminalFrame>(r#"{"kind":"exec"}"#).is_err());
    }

    #[test]
    fn terminal_ids_are_strict_and_bounded() {
        assert!(valid_terminal_id("term-1"));
        assert!(valid_terminal_id("dev_server"));
        assert!(!valid_terminal_id(""));
        assert!(!valid_terminal_id("../term-1"));
        assert!(!valid_terminal_id(&"x".repeat(MAX_TERMINAL_ID_BYTES + 1)));
    }

    #[test]
    fn history_is_bounded_and_sequence_is_monotonic() {
        let mut history = TerminalHistory::new();
        assert_eq!(history.append(b"one"), 1);
        assert_eq!(history.clear(), 2);
        assert_eq!(history.append(&vec![b'x'; MAX_HISTORY_BYTES + 128]), 3);
        let (sequence, bytes) = history.snapshot();
        assert_eq!(sequence, 3);
        assert_eq!(bytes.len(), MAX_HISTORY_BYTES);
    }

    #[test]
    fn numeric_terminal_ids_sort_for_humans() {
        let mut ids = ["term-10", "term-2", "custom", "term-1"];
        ids.sort_by(|left, right| terminal_id_order(left, right));
        assert_eq!(ids, ["custom", "term-1", "term-2", "term-10"]);
    }

    #[tokio::test]
    async fn daemon_registry_reuses_a_detached_terminal_and_preserves_history() {
        let cwd = tempfile::tempdir().unwrap();
        let registry = TerminalRegistry::new();
        let terminal_key = key("session-a", "term-1");
        let first = registry
            .ensure(
                terminal_key.clone(),
                cwd.path().display().to_string(),
                80,
                24,
            )
            .await
            .unwrap();
        first
            .commands
            .send(TerminalCommand::Input(
                b"echo __FORGE_TERMINAL_HISTORY__\r\n".to_vec(),
            ))
            .await
            .unwrap();
        let history = wait_for_history(&first, b"__FORGE_TERMINAL_HISTORY__").await;
        assert!(history
            .windows(b"__FORGE_TERMINAL_HISTORY__".len())
            .any(|window| window == b"__FORGE_TERMINAL_HISTORY__"));

        // A socket detach only drops its client guard. Re-attaching resolves the same daemon
        // handle, whose bounded history is sent before live events.
        let second = registry
            .ensure(terminal_key, cwd.path().display().to_string(), 120, 40)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let (_, replay) = second.history.lock().await.snapshot();
        assert_eq!(replay, history);
        registry.close_session("session-a").await;
        wait_for_exit(&first).await;
        assert_eq!(registry.diagnostic_counts().await, (0, 0));
    }

    fn use_plain_sh() {
        // An empty HOME sends zsh into its first-run wizard, which eats the keystrokes.
        std::env::set_var("SHELL", "/bin/sh");
    }

    #[tokio::test]
    async fn a_shell_that_exits_reports_its_code_and_keeps_its_last_words() {
        use_plain_sh();
        let cwd = tempfile::tempdir().unwrap();
        let registry = TerminalRegistry::new();
        let terminal = registry
            .ensure(
                key("exits", "term-1"),
                cwd.path().display().to_string(),
                80,
                24,
            )
            .await
            .unwrap();
        assert_eq!(terminal.summary().exit_code, None);
        terminal
            .commands
            .send(TerminalCommand::Input(
                b"echo __LAST_WORDS__; exit 3\r\n".to_vec(),
            ))
            .await
            .unwrap();
        wait_for_exit(&terminal).await;
        let summary = terminal.summary();
        assert_eq!(summary.exit_code, Some(3));
        assert!(summary.sequence > 0);
        let (_, snapshot) = terminal.history.lock().await.snapshot();
        assert!(snapshot
            .windows(b"__LAST_WORDS__".len())
            .any(|window| window == b"__LAST_WORDS__"));
        let frame = serde_json::to_value(terminal.status_frame(TerminalStatus::Exited)).unwrap();
        assert_eq!(frame["exit_code"], 3);
        let running = serde_json::to_value(terminal.status_frame(TerminalStatus::Running)).unwrap();
        assert!(running.get("exit_code").is_none());
        assert!(registry.close(&key("exits", "term-1")).await);
    }

    #[tokio::test]
    async fn a_clean_exit_reports_code_zero_and_a_kill_reports_none() {
        use_plain_sh();
        let cwd = tempfile::tempdir().unwrap();
        let registry = TerminalRegistry::new();
        let clean = registry
            .ensure(
                key("clean", "term-1"),
                cwd.path().display().to_string(),
                80,
                24,
            )
            .await
            .unwrap();
        clean
            .commands
            .send(TerminalCommand::Input(b"exit\r\n".to_vec()))
            .await
            .unwrap();
        wait_for_exit(&clean).await;
        assert_eq!(clean.summary().exit_code, Some(0));

        let killed = registry
            .ensure(
                key("killed", "term-1"),
                cwd.path().display().to_string(),
                80,
                24,
            )
            .await
            .unwrap();
        assert!(registry.close(&key("killed", "term-1")).await);
        wait_for_exit(&killed).await;
        assert_eq!(killed.summary().exit_code, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_process_holding_the_pty_does_not_hold_up_runtime_shutdown() {
        // The pty's reader returns only once every process on the slave side lets go. On the
        // blocking pool that made dropping the runtime wait for them: a test hung for 80 minutes
        // on a prewarmed shell, and a daemon would hang the same way on exit.
        let cwd = tempfile::tempdir().unwrap();
        let dir = cwd.path().display().to_string();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let pid = runtime.block_on(async {
                let handle =
                    spawn_terminal(key("held", "term-1"), dir, 80, 24, Some("sleep 30")).unwrap();
                tokio::time::sleep(Duration::from_millis(300)).await;
                handle.pid
            });
            drop(runtime);
            let _ = done_tx.send(pid);
        });
        let pid = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("dropping the runtime waited on the terminal's process");
        if let Some(pid) = pid.filter(|pid| *pid > 1) {
            // SAFETY: kill(2) on the test's own pty process group; no memory is touched.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
    }

    #[tokio::test]
    async fn prewarm_starts_the_first_terminal_once() {
        let cwd = tempfile::tempdir().unwrap();
        let registry = TerminalRegistry::new();
        registry
            .prewarm("warm", cwd.path().display().to_string())
            .await;
        registry
            .prewarm("warm", cwd.path().display().to_string())
            .await;
        let listed = registry.list("warm").await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].terminal_id, "term-1");
        registry.prewarm("blank", String::new()).await;
        assert!(registry.list("blank").await.is_empty());
        registry.close_session("warm").await;
    }

    #[tokio::test]
    async fn terminal_ids_are_isolated_and_close_removes_only_the_target() {
        let cwd = tempfile::tempdir().unwrap();
        let registry = TerminalRegistry::new();
        let first_key = key("session-a", "term-1");
        let second_key = key("session-a", "term-2");
        let first = registry
            .ensure(first_key.clone(), cwd.path().display().to_string(), 80, 24)
            .await
            .unwrap();
        let second = registry
            .ensure(second_key.clone(), cwd.path().display().to_string(), 80, 24)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        first.clear().await;
        assert_ne!(
            first.history.lock().await.snapshot().0,
            second.history.lock().await.snapshot().0
        );

        assert!(registry.close(&first_key).await);
        let summaries = registry.list("session-a").await;
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].terminal_id, "term-2");
        assert!(!registry.close(&first_key).await);
        assert!(registry.close(&second_key).await);
    }

    #[tokio::test]
    async fn registry_enforces_the_per_session_terminal_cap() {
        let cwd = tempfile::tempdir().unwrap();
        let registry = TerminalRegistry::new();
        for index in 1..=MAX_TERMINALS_PER_SESSION {
            registry
                .ensure(
                    key("capped", &format!("term-{index}")),
                    cwd.path().display().to_string(),
                    80,
                    24,
                )
                .await
                .unwrap();
        }
        let error = registry
            .ensure(
                key("capped", "term-overflow"),
                cwd.path().display().to_string(),
                80,
                24,
            )
            .await
            .err()
            .expect("ninth terminal is rejected");
        assert!(error.contains("at most 8 terminals"));
        registry.close_session("capped").await;
    }
}
