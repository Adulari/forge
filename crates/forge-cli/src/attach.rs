//! `forge attach <id>` — a thin terminal client for a running `forge serve` daemon.
//!
//! It CONSUMES the daemon's public surface (it never imports the driver): `GET /api/sessions`
//! to discover/resolve a session, the per-session WebSocket `/ws?session=<id>&rev=<n>` for the
//! live [`crate::remote::Snapshot`] stream, and `RemoteInput` JSON back over the same socket to
//! submit prompts and answer permission prompts / questions. Auth is exactly the web PWA's: the
//! daemon token is the leading path segment (`/<token>/…`); a wrong token is a 404. Defaults
//! target the local daemon (loopback + the persisted `serve-token`); `--url` / `--token` override.

use anyhow::{bail, Context, Result};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

#[path = "attach_render.rs"]
mod render;
use render::Renderer;
#[cfg(test)]
use render::{new_suffix, outage_notice};

/// One row of `GET /api/sessions` — only the fields the client renders (the daemon sends more).
/// Shared (via `pub(crate)`) with `cli::commands::send` and `mcp_serve::fleet`, the other two
/// consumers of this same daemon discovery/auth transport.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub(crate) struct SessionInfo {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) cwd: String,
    #[serde(default)]
    pub(crate) busy: bool,
    #[serde(default)]
    pub(crate) waiting: bool,
    #[serde(default)]
    pub(crate) cost_usd: f64,
    #[serde(default)]
    pub(crate) model: String,
}

/// A pending question's option (tappable button on the web page; numbered line here).
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct SnapOption {
    #[serde(default)]
    label: String,
}

#[derive(Debug, Clone, PartialEq, Default, serde::Deserialize)]
struct ClientSetup {
    #[serde(default)]
    state: String,
    #[serde(default)]
    message: String,
}

impl ClientSetup {
    /// The line this client prints when the state changes; nothing for a plain success.
    fn notice(&self) -> String {
        let tail: Vec<&str> = self.message.lines().rev().take(3).collect();
        let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
        match self.state.as_str() {
            "running" => {
                "⧖ worktree setup is running; files and dependencies may not be ready yet".into()
            }
            "failed" => format!("⚠ worktree setup failed: {tail}"),
            "interrupted" => {
                format!("⚠ worktree setup was interrupted ({tail}); it may be incomplete")
            }
            _ => format!(
                "✓ worktree setup finished{}",
                if tail.is_empty() {
                    String::new()
                } else {
                    format!(": {tail}")
                }
            ),
        }
    }
}

/// The subset of the daemon's `Snapshot` this client deserializes and renders. Kept independent
/// of `crate::remote::Snapshot` on purpose: that type is `Serialize`-only (server → wire), and a
/// separate `Deserialize` view lets the client tolerate extra/absent fields across versions.
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct ClientSnapshot {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    busy: bool,
    #[serde(default)]
    cost_usd: f64,
    #[serde(default)]
    transcript: Vec<String>,
    #[serde(default)]
    permission_prompt: Option<String>,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    question_options: Vec<SnapOption>,
    /// The whole pending form, kept raw: only each question's `secret` flag is read here.
    #[serde(default)]
    question_form: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    question_index: usize,
    #[serde(default)]
    prompt_seq: u64,
    #[serde(default)]
    notes: Vec<String>,
    /// The worktree's background copy + `setup`, when the daemon is provisioning one.
    #[serde(default)]
    worktree_setup: Option<ClientSetup>,
    /// What the worktree was branched from, e.g. `based on origin/main @1a2b3c4 (...)`.
    #[serde(default)]
    worktree_base: Option<String>,
    /// The rolling output of the foreground tool call in flight, when the daemon reports one.
    #[serde(default)]
    live_tail: Option<ClientLiveTail>,
    /// Monotonic server snapshot revision. Replayed frames can race a live broadcast during the
    /// WebSocket handshake, so the client must discard duplicate/out-of-order revisions.
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    closed: bool,
    /// Set while the turn waits out a provider outage.
    #[serde(default)]
    outage: Option<ClientOutage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
struct ClientOutage {
    #[serde(default)]
    model: String,
    #[serde(default)]
    since_unix: u64,
    #[serde(default)]
    next_try_unix: u64,
    #[serde(default)]
    until_unix: u64,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct ClientLiveTail {
    #[serde(default)]
    lines: Vec<String>,
}

/// Whether the question being asked wants a secret (an MCP server's token or password).
fn question_is_secret(snap: &ClientSnapshot) -> bool {
    snap.question_form
        .as_ref()
        .and_then(|form| form.get(snap.question_index))
        .and_then(|q| q.get("secret"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// What the session is currently blocked on — drives how the next typed line is interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    None,
    Permission(u64),
    Question(u64),
}

pub(crate) async fn attach_cmd(
    id: Option<String>,
    url: Option<String>,
    token: Option<String>,
    list: bool,
) -> Result<()> {
    let base = resolve_base_url(url);
    let token = resolve_token(token)?;
    let http = local_http_client(&base);

    // One fetch does triple duty: connectivity check, token check, and session resolution.
    let sessions = fetch_sessions(&http, &base, &token).await?;

    let Some(id) = id else {
        print_session_list(&sessions);
        if !list && sessions.is_empty() {
            return Ok(());
        }
        if !list {
            println!("\nattach with:  forge attach <id>   (a unique prefix works)");
            println!("or run `forge board` for the live overview");
        }
        return Ok(());
    };

    if list {
        print_session_list(&sessions);
        return Ok(());
    }

    let full_id = resolve_session_id(&sessions, &id)?;
    let result = run_attach(&base, &token, &full_id).await;
    if result.is_ok() {
        // The pending stdin read lives on a blocking thread that runtime shutdown would wait on
        // until Enter is pressed; every detach path has already printed its goodbye.
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        std::process::exit(0);
    }
    result
}

/// Default base URL: the live daemon recorded in `serve-state.json` (its own port and scheme),
/// else the configured `[remote] port` (7420) on loopback HTTP. A LAN daemon is reached by
/// `localhost`, a name its self-signed certificate covers, and `local_http_client` /
/// `ws_connect` trust exactly that certificate.
pub(crate) fn resolve_base_url(url: Option<String>) -> String {
    let raw = url.unwrap_or_else(|| {
        let state = crate::serve::read_state()
            .ok()
            .flatten()
            .filter(|state| state.process_is_alive());
        default_base_url(state.as_ref(), || {
            forge_config::load().unwrap_or_default().remote.serve_port()
        })
    });
    raw.trim_end_matches('/').to_string()
}

fn local_daemon_cert(base: &str) -> Option<Vec<u8>> {
    if !(base.starts_with("https://localhost:") || base.starts_with("wss://localhost:")) {
        return None;
    }
    std::fs::read(forge_config::config_dir()?.join("serve-tls-cert.pem")).ok()
}

/// HTTP client for the local daemon: a LAN daemon's own certificate is the one added trusted root,
/// so its self-signed HTTPS verifies; any other base keeps normal verification.
pub(crate) fn local_http_builder(base: &str) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder();
    if let Some(cert) =
        local_daemon_cert(base).and_then(|pem| reqwest::Certificate::from_pem(&pem).ok())
    {
        builder = builder.add_root_certificate(cert);
    }
    builder
}

pub(crate) fn local_http_client(base: &str) -> reqwest::Client {
    local_http_builder(base).build().unwrap_or_default()
}

pub(crate) type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(crate) async fn ws_connect(
    url: &str,
) -> Result<
    (
        WsStream,
        tokio_tungstenite::tungstenite::handshake::client::Response,
    ),
    tokio_tungstenite::tungstenite::Error,
> {
    let connector = local_daemon_cert(url).and_then(|pem| {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(crate::serve_pairing::der_of_pem(&pem)?.into())
            .ok()?;
        let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Some(tokio_tungstenite::Connector::Rustls(std::sync::Arc::new(
            config,
        )))
    });
    tokio_tungstenite::connect_async_tls_with_config(url, None, false, connector).await
}

fn default_base_url(
    state: Option<&crate::serve::ServeState>,
    config_port: impl FnOnce() -> u16,
) -> String {
    match state {
        Some(state) => {
            let scheme = if state.exposure == "lan" {
                "https"
            } else {
                "http"
            };
            let host = if state.exposure == "lan" {
                "localhost"
            } else {
                "127.0.0.1"
            };
            format!("{scheme}://{host}:{}", state.port)
        }
        None => format!("http://127.0.0.1:{}", config_port()),
    }
}

/// Default token: the persisted `serve-token` the daemon reads. Never minted or repaired from the
/// client — a missing file means no daemon has run yet.
pub(crate) fn resolve_token(token: Option<String>) -> Result<String> {
    match token {
        Some(t) => Ok(t),
        None => crate::serve::read_daemon_token().context(
            "no --token given and no usable persisted daemon token found — start `forge serve` once, \
             or pass --token",
        ),
    }
}

/// Convert an `http(s)://` base to its `ws(s)://` scheme for the WebSocket route.
fn ws_scheme(base: &str) -> Result<String> {
    if let Some(rest) = base.strip_prefix("https://") {
        Ok(format!("wss://{rest}"))
    } else if let Some(rest) = base.strip_prefix("http://") {
        Ok(format!("ws://{rest}"))
    } else {
        bail!("--url must start with http:// or https:// (got {base})")
    }
}

pub(crate) async fn fetch_sessions(
    http: &reqwest::Client,
    base: &str,
    token: &str,
) -> Result<Vec<SessionInfo>> {
    let url = format!("{base}/{token}/api/sessions");
    let resp = http.get(&url).send().await.map_err(|e| {
        let detail = e.without_url().to_string();
        anyhow::anyhow!(
            "could not reach the forge serve daemon at {base} — is it running, and is --url \
             http(s) matching how it was started (`--lan` serves self-signed HTTPS)? \
             (start it with `forge serve --local`)  [{detail}]"
        )
    })?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        bail!("daemon rejected the token (404) — wrong --token, or the daemon rotated it");
    }
    if !resp.status().is_success() {
        bail!(
            "daemon returned {} for {base}/<token>/api/sessions",
            resp.status()
        );
    }
    resp.json::<Vec<SessionInfo>>()
        .await
        .context("daemon /api/sessions response was not the expected JSON")
}

/// Resolve a full session id from an exact id or a unique prefix; ambiguity/absence is an error.
pub(crate) fn resolve_session_id(sessions: &[SessionInfo], needle: &str) -> Result<String> {
    if let Some(exact) = sessions.iter().find(|s| s.id == needle) {
        return Ok(exact.id.clone());
    }
    let matches: Vec<&SessionInfo> = sessions
        .iter()
        .filter(|s| s.id.starts_with(needle))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => {
            if sessions.is_empty() {
                bail!("no sessions are running on this daemon");
            }
            let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
            bail!("no session matches {needle:?}. running: {}", ids.join(", "))
        }
        many => {
            let ids: Vec<&str> = many.iter().map(|s| s.id.as_str()).collect();
            bail!("{needle:?} is ambiguous — matches: {}", ids.join(", "))
        }
    }
}

fn print_session_list(sessions: &[SessionInfo]) {
    if sessions.is_empty() {
        println!("no sessions are running on this daemon.");
        return;
    }
    println!("running sessions:");
    for s in sessions {
        let state = if s.waiting {
            "WAITING"
        } else if s.busy {
            "busy"
        } else {
            "idle"
        };
        let title = if s.title.is_empty() {
            "(untitled)"
        } else {
            s.title.as_str()
        };
        println!(
            "  {}  [{state}]  {title}  ({}, ${:.4})  {}",
            s.id, s.model, s.cost_usd, s.cwd
        );
    }
}

const RECONNECT_ATTEMPTS: u32 = 8;

/// A refused connection says nothing about why; when the daemon has been recording failed starts,
/// say that instead of leaving the user to guess.
fn with_daemon_failure(e: anyhow::Error) -> anyhow::Error {
    match crate::daemon_failing::current_line() {
        Some(line) => e.context(line),
        None => e,
    }
}

/// Attach, and re-attach with backoff when the connection drops (network blip, daemon restart).
/// A deliberate detach, a session closed by the daemon and stdin EOF all end the command; only a
/// lost connection is retried, and giving up is an error rather than a silent exit 0.
async fn run_attach(base: &str, token: &str, id: &str) -> Result<()> {
    let mut first = true;
    let mut failures = 0u32;
    loop {
        match attach_once(base, token, id, first).await {
            Ok(false) => return Ok(()),
            Ok(true) => failures = 0,
            Err(e) if first => return Err(with_daemon_failure(e)),
            Err(_) => {}
        }
        first = false;
        failures += 1;
        if failures > RECONNECT_ATTEMPTS {
            return Err(with_daemon_failure(anyhow::anyhow!(
                "lost the connection to session {id} and could not reconnect"
            )));
        }
        let wait = std::time::Duration::from_secs((1u64 << failures.min(4)).min(15));
        eprintln!(
            "⚒ reconnecting in {}s (attempt {failures}/{RECONNECT_ATTEMPTS})…",
            wait.as_secs()
        );
        tokio::time::sleep(wait).await;
    }
}

/// One connection. Returns `Ok(true)` when the connection was lost (worth retrying), `Ok(false)`
/// for any deliberate end.
async fn attach_once(base: &str, token: &str, id: &str, first: bool) -> Result<bool> {
    let ws_base = ws_scheme(base)?;
    let ws_url = format!("{ws_base}/{token}/ws?session={id}&rev=0");
    let (ws, _resp) = ws_connect(&ws_url).await.map_err(|e| map_ws_error(e, id))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let mut lost = false;

    if first {
        println!("⚒ attached to session {id} — type a prompt and press Enter.");
        println!("   commands: /q quit · /i interrupt (stop the current turn)");
        println!("   when a permission prompt appears, answer with  y  or  n\n");
    } else {
        println!("⚒ reconnected to session {id}.");
    }

    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    let mut renderer = Renderer::default();
    let mut pending = Pending::None;

    loop {
        line.clear();
        tokio::select! {
            biased;
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Text(t))) => {
                        match decode_snapshot_frame(&t) {
                            Ok(Some(snap)) => {
                                if snap.closed {
                                    renderer.render(&snap, &mut pending);
                                    println!("\n⚒ session closed by the daemon — detaching.");
                                    break;
                                }
                                renderer.render(&snap, &mut pending);
                            }
                            Ok(None) => {} // application keepalive / future control frame
                            Err(e) => eprintln!("⚠ skipped an unparseable frame: {e}"),
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        println!("\n⚒ connection closed.");
                        lost = true;
                        break;
                    }
                    Some(Ok(_)) => {} // ping/pong/binary — ignored
                    Some(Err(e)) => {
                        eprintln!("\n⚠ websocket error: {e}");
                        lost = true;
                        break;
                    }
                }
            }
            read = read_line(&mut stdin, &mut line) => {
                match read {
                    Ok(0) => {
                        // stdin EOF (Ctrl-D / piped input drained): detach, leave the session running.
                        println!("\n⚒ input closed — detaching (the session keeps running).");
                        break;
                    }
                    Ok(_) => {
                        if let Some(msg) = interpret_input(line.trim(), &pending) {
                            match msg {
                                Action::Quit => {
                                    println!("⚒ detaching (the session keeps running).");
                                    break;
                                }
                                Action::Send(json) => {
                                    let text = json.to_string();
                                    if ws_tx.send(Message::Text(text.into())).await.is_err() {
                                        println!("\n⚒ connection dropped while sending.");
                                        lost = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("⚠ stdin error: {e}");
                        break;
                    }
                }
            }
        }
    }
    Ok(lost)
}

/// Decode a server-to-client data frame without mistaking JSON control messages for snapshots.
///
/// Snapshot fields intentionally default so this client can attach to older daemons. That also
/// means `{"keepalive":true}` would deserialize as an empty, idle snapshot, falsely announcing a
/// completed turn and resetting transcript de-duplication every 20 seconds. A real daemon
/// snapshot always carries its session identity, including protocol versions before revisions.
fn decode_snapshot_frame(text: &str) -> serde_json::Result<Option<ClientSnapshot>> {
    let snapshot = serde_json::from_str::<ClientSnapshot>(text)?;
    Ok((!snapshot.session_id.is_empty()).then_some(snapshot))
}

async fn read_line(
    stdin: &mut tokio::io::BufReader<tokio::io::Stdin>,
    buf: &mut String,
) -> std::io::Result<usize> {
    use tokio::io::AsyncBufReadExt;
    stdin.read_line(buf).await
}

/// What a typed line resolves to.
enum Action {
    Quit,
    Send(serde_json::Value),
}

/// Turn a typed line into a `RemoteInput` JSON (matching the daemon's tagged enum) given what the
/// session is currently blocked on. Returns `None` for a no-op (blank line, or a bad answer while
/// a prompt is pending — with a printed hint).
fn interpret_input(line: &str, pending: &Pending) -> Option<Action> {
    if line.is_empty() {
        return None;
    }
    match line {
        "/q" | "/quit" | "/exit" => return Some(Action::Quit),
        "/i" | "/interrupt" => {
            return Some(Action::Send(serde_json::json!({ "kind": "interrupt" })));
        }
        _ => {}
    }
    match pending {
        Pending::Permission(seq) => {
            let yes = matches!(line.to_ascii_lowercase().as_str(), "y" | "yes" | "allow");
            let no = matches!(line.to_ascii_lowercase().as_str(), "n" | "no" | "deny");
            if !yes && !no {
                println!("  (a permission prompt is pending — answer  y  or  n)");
                return None;
            }
            Some(Action::Send(serde_json::json!({
                "kind": "allow",
                "yes": yes,
                "seq": seq,
            })))
        }
        Pending::Question(seq) => Some(Action::Send(serde_json::json!({
            "kind": "answer",
            "text": line,
            "seq": seq,
        }))),
        Pending::None => Some(Action::Send(serde_json::json!({
            "kind": "prompt",
            "text": line,
        }))),
    }
}

/// Turn a WS handshake failure into an operator-facing message (unknown session / bad token vs.
/// daemon down), so the client exits cleanly instead of dumping a tungstenite error.
fn map_ws_error(e: tokio_tungstenite::tungstenite::Error, id: &str) -> anyhow::Error {
    use tokio_tungstenite::tungstenite::Error as WsErr;
    match e {
        WsErr::Http(resp) if resp.status() == 404 => anyhow::anyhow!(
            "the daemon has no session {id:?} (or the token is wrong) — run `forge attach` to list"
        ),
        WsErr::Http(resp) => {
            anyhow::anyhow!("daemon refused the websocket: HTTP {}", resp.status())
        }
        other => anyhow::anyhow!("could not open the websocket: {other}"),
    }
}

#[cfg(test)]
mod tests {
    fn state(port: u16, exposure: &str) -> crate::serve::ServeState {
        crate::serve::ServeState {
            pid: 1,
            port,
            exposure: exposure.into(),
            base_url: String::new(),
            token: String::new(),
            started_at: 0,
            store_path: None,
        }
    }

    #[test]
    fn default_base_url_prefers_live_state_port_and_scheme() {
        let local = state(9000, "local");
        assert_eq!(
            default_base_url(Some(&local), || unreachable!()),
            "http://127.0.0.1:9000"
        );
        let lan = state(9001, "lan");
        assert_eq!(
            default_base_url(Some(&lan), || unreachable!()),
            "https://localhost:9001"
        );
        assert_eq!(default_base_url(None, || 7420), "http://127.0.0.1:7420");
    }

    use super::*;

    /// The prompts the client sends must deserialize into the daemon's OWN `RemoteInput` — this is
    /// the load-bearing protocol contract. Round-trip our JSON through `crate::remote::RemoteInput`.
    #[test]
    fn typed_input_matches_daemon_remote_input() {
        use crate::remote::RemoteInput;

        let prompt = interpret_json(interpret_input("fix the bug", &Pending::None));
        assert_eq!(
            serde_json::from_value::<RemoteInput>(prompt).unwrap(),
            RemoteInput::Prompt {
                text: "fix the bug".into(),
                attachments: None,
            }
        );

        let allow = interpret_json(interpret_input("y", &Pending::Permission(7)));
        assert_eq!(
            serde_json::from_value::<RemoteInput>(allow).unwrap(),
            RemoteInput::Allow {
                yes: true,
                seq: 7,
                note: None,
                scope: None
            }
        );

        let deny = interpret_json(interpret_input("no", &Pending::Permission(7)));
        assert_eq!(
            serde_json::from_value::<RemoteInput>(deny).unwrap(),
            RemoteInput::Allow {
                yes: false,
                seq: 7,
                note: None,
                scope: None
            }
        );

        let answer = interpret_json(interpret_input("2", &Pending::Question(3)));
        assert_eq!(
            serde_json::from_value::<RemoteInput>(answer).unwrap(),
            RemoteInput::Answer {
                text: "2".into(),
                seq: 3
            }
        );

        let interrupt = interpret_json(interpret_input("/i", &Pending::None));
        assert_eq!(
            serde_json::from_value::<RemoteInput>(interrupt).unwrap(),
            RemoteInput::Interrupt
        );
    }

    fn interpret_json(a: Option<Action>) -> serde_json::Value {
        match a {
            Some(Action::Send(v)) => v,
            _ => panic!("expected a Send action"),
        }
    }

    #[test]
    fn quit_and_blank_and_bad_answer_are_handled() {
        assert!(matches!(
            interpret_input("/q", &Pending::None),
            Some(Action::Quit)
        ));
        assert!(interpret_input("", &Pending::None).is_none());
        // A non-y/n line while a permission prompt is pending is a no-op (not sent as a prompt).
        assert!(interpret_input("maybe", &Pending::Permission(1)).is_none());
    }

    /// A real daemon `Snapshot` JSON must parse into the client's view with the fields it renders.
    #[test]
    fn client_snapshot_parses_daemon_frame() {
        let frame = serde_json::json!({
            "protocol": 7,
            "session_id": "abc123",
            "title": "fix parser",
            "cwd": "/repo",
            "model": "sonnet",
            "busy": true,
            "cost_usd": 0.0123,
            "streaming": "work…",
            "transcript": ["user: hi", "assistant: hello"],
            "permission_prompt": "run write_file on src/x.rs?",
            "prompt_seq": 4,
            "notes": ["stale answer ignored"],
            "revision": 12,
            "closed": false,
            "extra_future_field": 99
        })
        .to_string();
        let snap: ClientSnapshot = serde_json::from_str(&frame).unwrap();
        assert_eq!(snap.session_id, "abc123");
        assert_eq!(snap.transcript.len(), 2);
        assert_eq!(
            snap.permission_prompt.as_deref(),
            Some("run write_file on src/x.rs?")
        );
        assert_eq!(snap.prompt_seq, 4);
        assert_eq!(snap.revision, Some(12));
        assert!(!snap.closed);
    }

    #[test]
    fn attach_prints_the_outage_line_on_change_and_the_recovery_line_at_the_end() {
        let down = |next| {
            Some(ClientOutage {
                model: "inferhub::flash".into(),
                since_unix: 1_000,
                next_try_unix: next,
                until_unix: 40_000,
                reason: "503 no_capacity".into(),
            })
        };
        let line = outage_notice(&None, &down(1_300), 1_010, false, false).expect("a wait began");
        assert!(line.contains("inferhub down since"), "{line}");
        assert!(line.contains("503 no_capacity"), "{line}");
        assert_eq!(
            outage_notice(&down(1_300), &down(1_300), 1_020, false, false),
            None
        );
        assert!(outage_notice(&down(1_300), &down(1_600), 1_310, false, false).is_some());
        let back =
            outage_notice(&down(1_600), &None, 1_000 + 4 * 3600 + 9 * 60, false, false).unwrap();
        assert_eq!(back, "  · inferhub::flash back after 4h09m, turn resumed");
        assert_eq!(outage_notice(&None, &None, 1_000, false, false), None);
    }

    #[test]
    fn attach_does_not_say_twice_what_a_stored_note_already_said() {
        let down = |next| {
            Some(ClientOutage {
                model: "inferhub::flash".into(),
                since_unix: 1_000,
                next_try_unix: next,
                until_unix: 40_000,
                reason: "503 no_capacity".into(),
            })
        };
        assert_eq!(outage_notice(&None, &down(1_300), 1_010, true, false), None);
        assert!(outage_notice(&down(1_300), &down(1_600), 1_310, true, false).is_some());
        assert_eq!(outage_notice(&down(1_600), &None, 5_000, false, true), None);
    }

    #[test]
    fn the_renderer_remembers_the_notes_across_frames() {
        let mut r = Renderer::default();
        let mut pending = Pending::None;
        let mut snap = ClientSnapshot {
            notes: vec![
                "⏸ drill::flash: provider down since 10:18 (503), retrying every <=5 min until 18:18. Esc to stop."
                    .into(),
            ],
            outage: Some(ClientOutage {
                model: "drill::flash".into(),
                since_unix: 1_000,
                next_try_unix: 1_300,
                until_unix: 40_000,
                reason: "503".into(),
            }),
            ..Default::default()
        };
        r.render(&snap, &mut pending);
        assert!(
            r.enter_note_printed,
            "the down note is remembered while the outage stands"
        );
        snap.notes
            .push("▶ drill::flash back after 3m, turn resumed".into());
        r.render(&snap, &mut pending);
        assert!(r.back_note_printed);
        snap.outage = None;
        r.render(&snap, &mut pending);
        assert!(
            !r.enter_note_printed && !r.back_note_printed,
            "reset once the outage is over"
        );
    }

    #[test]
    fn client_snapshot_reads_the_outage_field() {
        let snap: ClientSnapshot = serde_json::from_str(
            r#"{"session_id":"s","outage":{"model":"m::x","provider":"m","since_unix":5,"next_try_unix":9,"until_unix":99,"attempts":2,"reason":"503"}}"#,
        )
        .unwrap();
        assert_eq!(snap.outage.unwrap().next_try_unix, 9);
        assert!(
            serde_json::from_str::<ClientSnapshot>(r#"{"session_id":"s"}"#)
                .unwrap()
                .outage
                .is_none()
        );
    }

    #[test]
    fn new_suffix_handles_growth_and_sliding_window() {
        // Growth: only the appended tail is new.
        let prev = vec!["a".to_string(), "b".to_string()];
        let next = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(new_suffix(&prev, &next), vec!["c".to_string()]);
        // Sliding window: "b" is the anchor; everything after it is new.
        let next2 = vec!["b".to_string(), "c".to_string(), "d".to_string()];
        assert_eq!(
            new_suffix(&prev, &next2),
            vec!["c".to_string(), "d".to_string()]
        );
        // Window slid off entirely: print all.
        let next3 = vec!["x".to_string(), "y".to_string()];
        assert_eq!(new_suffix(&prev, &next3), next3);
        // Nothing printed yet: everything is new.
        assert_eq!(new_suffix(&[], &next), next);
    }

    #[test]
    fn live_tail_lines_print_once_and_restart_after_the_call_ends() {
        let mut renderer = Renderer::default();
        let mut pending = Pending::None;
        let frame = |revision, lines: &[&str]| ClientSnapshot {
            revision: Some(revision),
            live_tail: Some(ClientLiveTail {
                lines: lines.iter().map(|l| (*l).to_string()).collect(),
            }),
            ..ClientSnapshot::default()
        };
        renderer.render(&frame(1, &["a", "b"]), &mut pending);
        renderer.render(&frame(2, &["a", "b", "c"]), &mut pending);
        assert_eq!(renderer.printed_live, vec!["a", "b"]);
        assert_eq!(renderer.held_live.as_deref(), Some("c"));
        renderer.render(
            &ClientSnapshot {
                revision: Some(3),
                ..ClientSnapshot::default()
            },
            &mut pending,
        );
        assert!(renderer.printed_live.is_empty());
        assert!(renderer.held_live.is_none());
    }

    #[test]
    fn a_growing_last_line_never_replays_the_lines_before_it() {
        let mut renderer = Renderer::default();
        let mut pending = Pending::None;
        let frame = |revision, lines: &[&str]| ClientSnapshot {
            revision: Some(revision),
            live_tail: Some(ClientLiveTail {
                lines: lines.iter().map(|l| (*l).to_string()).collect(),
            }),
            ..ClientSnapshot::default()
        };
        renderer.render(&frame(1, &["a", "b", "t.py .."]), &mut pending);
        assert_eq!(renderer.printed_live, vec!["a", "b"]);
        renderer.render(&frame(2, &["a", "b", "t.py ...."]), &mut pending);
        renderer.render(&frame(3, &["a", "b", "t.py ......"]), &mut pending);
        assert_eq!(renderer.printed_live, vec!["a", "b"]);
        assert_eq!(renderer.held_live.as_deref(), Some("t.py ......"));
        renderer.render(&frame(4, &["a", "b", "t.py ......", "done"]), &mut pending);
        assert_eq!(renderer.printed_live, vec!["a", "b", "t.py ......"]);
    }

    #[test]
    fn new_suffix_uses_full_overlap_when_lines_repeat() {
        let prev = vec![
            "assistant: done".to_string(),
            "— turn complete —".to_string(),
            "assistant: done".to_string(),
        ];
        let next = vec![
            "— turn complete —".to_string(),
            "assistant: done".to_string(),
            "user: next task".to_string(),
        ];
        assert_eq!(new_suffix(&prev, &next), vec!["user: next task"]);
    }

    #[test]
    fn renderer_rejects_duplicate_and_out_of_order_revisions() {
        let mut renderer = Renderer::default();
        let mut pending = Pending::None;
        let frame = |revision, transcript: &[&str]| ClientSnapshot {
            revision: Some(revision),
            transcript: transcript.iter().map(|line| (*line).to_string()).collect(),
            ..ClientSnapshot::default()
        };

        renderer.render(&frame(8, &["new"]), &mut pending);
        renderer.render(&frame(7, &["old", "new"]), &mut pending);
        assert_eq!(renderer.last_revision, Some(8));
        assert_eq!(renderer.printed_transcript, vec!["new"]);

        renderer.render(&frame(8, &["duplicate"]), &mut pending);
        assert_eq!(renderer.printed_transcript, vec!["new"]);

        renderer.render(&frame(9, &["new", "tail"]), &mut pending);
        assert_eq!(renderer.last_revision, Some(9));
        assert_eq!(renderer.printed_transcript, vec!["new", "tail"]);
    }

    #[test]
    fn renderer_remains_compatible_with_daemons_without_revisions() {
        let mut renderer = Renderer::default();
        let mut pending = Pending::None;
        renderer.render(
            &ClientSnapshot {
                transcript: vec!["first".into()],
                ..ClientSnapshot::default()
            },
            &mut pending,
        );
        renderer.render(
            &ClientSnapshot {
                transcript: vec!["first".into(), "second".into()],
                ..ClientSnapshot::default()
            },
            &mut pending,
        );
        assert_eq!(renderer.last_revision, None);
        assert_eq!(renderer.printed_transcript, vec!["first", "second"]);
    }

    #[test]
    fn keepalive_is_not_decoded_as_an_idle_snapshot() {
        assert!(decode_snapshot_frame(r#"{"keepalive":true}"#)
            .unwrap()
            .is_none());

        let legacy = decode_snapshot_frame(
            r#"{"session_id":"session-1","busy":true,"transcript":["working"]}"#,
        )
        .unwrap()
        .expect("a pre-revision daemon snapshot remains supported");
        assert_eq!(legacy.session_id, "session-1");
        assert!(legacy.busy);
        assert_eq!(legacy.revision, None);
    }

    #[test]
    fn ws_scheme_maps_http_and_https() {
        assert_eq!(
            ws_scheme("http://127.0.0.1:7420").unwrap(),
            "ws://127.0.0.1:7420"
        );
        assert_eq!(ws_scheme("https://host:9").unwrap(), "wss://host:9");
        assert!(ws_scheme("ftp://nope").is_err());
    }

    #[test]
    fn resolve_session_id_exact_prefix_and_errors() {
        let sessions = vec![
            SessionInfo {
                id: "aaa111".into(),
                title: String::new(),
                cwd: String::new(),
                busy: false,
                waiting: false,
                cost_usd: 0.0,
                model: String::new(),
            },
            SessionInfo {
                id: "aab222".into(),
                title: String::new(),
                cwd: String::new(),
                busy: false,
                waiting: false,
                cost_usd: 0.0,
                model: String::new(),
            },
        ];
        assert_eq!(resolve_session_id(&sessions, "aaa111").unwrap(), "aaa111");
        assert_eq!(resolve_session_id(&sessions, "aab").unwrap(), "aab222");
        assert!(resolve_session_id(&sessions, "aa").is_err()); // ambiguous
        assert!(resolve_session_id(&sessions, "zzz").is_err()); // none
    }
}
