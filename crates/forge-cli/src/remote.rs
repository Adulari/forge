//! Remote control — drive a running `forge chat` session from a phone or desktop browser.
//!
//! `/remote` (alias `/rc`) starts a tiny HTTP + WebSocket server bound to `0.0.0.0:<ephemeral>`
//! (LAN-reachable). A single HTML control page is served at a token-gated URL (printed into the
//! TUI scrollback + rendered as a QR code so a phone can scan-to-connect). One bidirectional
//! WebSocket carries the live [`Snapshot`] (model · busy · cost · context · statusline · the
//! recent transcript edge) to the browser and [`RemoteInput`] (prompt / answer / interrupt) back.
//!
//! `--local` binds loopback only (control from this machine); `--anywhere` binds loopback and
//! pipes it through a public tunnel (cloudflared / ngrok, whichever is installed) so the
//! page is reachable from any network with NO manual router port-forwarding — the connect URL is
//! then a public `https://…/<token>`. By default that URL is a random quick-tunnel domain, new
//! every launch; setting `[remote] tunnel_name` (cloudflared named tunnel) or `tunnel_hostname`
//! alone (ngrok reserved domain) pins it to a stable hostname instead — see
//! [`resolve_tunnel_kind`]. See [`Exposure`] + [`start_anywhere`]. `bore` is deliberately NOT
//! probed: its tunnel is plain TCP end-to-end, so the token, transcript, and permission
//! approvals would travel the public internet in cleartext.
//!
//! The design goals are: *easy* (one slash command, no install, works from any browser), and
//! *accessible on mobile + desktop* (a responsive, low-friction control page that needs no app).
//! The server is in-process so it reuses the running Session + presenter channel — no second
//! process, no IPC, no keys to configure. Security is a random token in the URL path: a LAN peer
//! (or, under `--anywhere`, anyone on the internet) without the token can't drive the session —
//! so the token is genuinely load-bearing once a public tunnel is open.
//!
//! ## TLS (LAN bind only)
//!
//! When binding to `0.0.0.0` (LAN), the server generates a self-signed certificate at startup and
//! serves HTTPS so the access token doesn't travel in cleartext. The cert's SHA-256 fingerprint is
//! printed alongside the connect URL so the user can verify it in the browser's cert dialog.
//! Loopback (`--local`) stays plain HTTP — the connection never leaves the machine. Tunnel modes
//! are unchanged — the provider (cloudflared / ngrok) already terminates TLS. If TLS setup fails
//! the LAN server is declared unavailable rather than silently downgrading to cleartext HTTP:
//! the `https://` connect URL was already handed out, so a plain-HTTP fallback both lies about
//! the transport AND can't be reached at that URL anyway. Use `--local` or `--anywhere` instead.
//!
//! The connect URL / QR / cert SANs use the real outbound-interface IP (discovered via a
//! connected UDP socket — no packets are sent), overridable with `[remote] host` for
//! multi-homed/VPN machines, never the meaningless `0.0.0.0` bind address.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// TLS helpers (LAN bind)
// ---------------------------------------------------------------------------

/// A self-signed certificate + private key generated at startup for the LAN HTTPS server.
pub(crate) struct SelfSignedCert {
    /// PEM-encoded certificate (fed to RustlsConfig).
    pub(crate) cert_pem: Vec<u8>,
    /// PEM-encoded private key (fed to RustlsConfig).
    pub(crate) key_pem: Vec<u8>,
    /// SHA-256 fingerprint of the DER-encoded certificate, colon-separated uppercase hex.
    /// e.g. `"AB:CD:EF:…"` — shown to the user so they can verify the cert in their browser.
    pub(crate) fingerprint: String,
}

/// Generate a self-signed TLS certificate valid for the given SANs (Subject Alternative Names).
/// Returns `Err` only if rcgen itself fails, which shouldn't happen with valid input.
pub(crate) fn generate_self_signed(sans: Vec<String>) -> Result<SelfSignedCert, rcgen::Error> {
    let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(sans)?;

    // DER bytes → SHA-256 fingerprint
    let der: &[u8] = cert.der();
    let fingerprint = sha256_fingerprint(der);

    Ok(SelfSignedCert {
        cert_pem: cert.pem().into_bytes(),
        key_pem: signing_key.serialize_pem().into_bytes(),
        fingerprint,
    })
}

/// Compute a SHA-256 digest over `bytes` and return it as uppercase colon-separated hex,
/// e.g. `"AB:CD:EF:…"`. Pure-Rust, no external crypto dep — we just need a fingerprint for
/// display, not a security-critical MAC, so a straightforward byte-by-byte implementation is fine.
pub(crate) fn sha256_fingerprint(bytes: &[u8]) -> String {
    // SHA-256 is available via rustls/ring which are already in the dep tree, but rather than
    // adding another direct dep (ring or sha2) we implement the digest inline using the
    // `rustls` re-export of the ring digest via `rustls::crypto::ring`. However, the cleanest
    // zero-new-dep approach is to use `std` — which has no SHA-256. Instead we rely on `rcgen`
    // pulling in `ring` (which is already compiled) and call it through the public `rcgen` API.
    //
    // Simplest alternative that truly adds no dep: use rustls-provided digest. rustls 0.23
    // exposes `rustls::crypto::CryptoProvider` but not a raw hash. The actual zero-dep path is
    // to implement SHA-256 ourselves — but that's many lines and error-prone. We instead just
    // depend on the `ring` crate (already an indirect dep of rustls + rcgen) via the `rcgen`
    // feature or we access it through `axum-server`'s already-compiled `rustls` stack.
    //
    // Practical decision: use `ring::digest` which is guaranteed to be compiled (it's a dep of
    // rustls 0.23 via the default ring provider). We access it via the re-exported path from
    // `rcgen`'s transitive dep — but that requires adding `ring` to Cargo.toml.
    //
    // To keep this truly dep-free we implement a minimal SHA-256 inline. The implementation
    // follows FIPS 180-4 and is only ~80 lines — acceptable for a display fingerprint.
    let digest = sha256_raw(bytes);
    digest
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Minimal SHA-256 implementation (FIPS 180-4). Used only for cert fingerprint display.
/// Not constant-time; not intended for HMAC or key derivation.
fn sha256_raw(data: &[u8]) -> [u8; 32] {
    // Round constants (first 32 bits of the fractional parts of the cube roots of the first 64 primes)
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    // Initial hash values (first 32 bits of the fractional parts of the square roots of the first 8 primes)
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    // Pre-processing: pad the message
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0x00);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    // Process each 512-bit (64-byte) chunk
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().enumerate().take(16) {
            *word = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// How the local server is exposed to a browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Exposure {
    /// Bind `0.0.0.0` — reachable from the LAN (the original `/remote` default).
    #[default]
    Lan,
    /// Bind `127.0.0.1` only — control from this machine.
    Local,
    /// Bind loopback and pipe it through a public tunnel so any browser, anywhere, can reach it.
    /// No manual router port-forwarding: the tunnel (cloudflared/ngrok) punches through NAT.
    Anywhere,
}

impl From<forge_config::RemoteAuto> for Exposure {
    /// Map the `[remote] auto` config value to a server exposure. `Off` has no exposure (the
    /// caller only converts after [`forge_config::RemoteConfig::startup_exposure`] returns
    /// `Some`), so it falls back to the safest bind (loopback).
    fn from(a: forge_config::RemoteAuto) -> Self {
        match a {
            forge_config::RemoteAuto::Lan => Exposure::Lan,
            forge_config::RemoteAuto::Anywhere => Exposure::Anywhere,
            forge_config::RemoteAuto::Local | forge_config::RemoteAuto::Off => Exposure::Local,
        }
    }
}

/// The public-tunnel machinery lives in `forge_tools::tunnel` so `shell_job expose` (preview URLs)
/// shares it; these wrappers feed it the `[remote]` fixed-tunnel settings.
pub(crate) use forge_tools::tunnel::TunnelKind;

pub(crate) fn tunnel_config(cfg: &forge_config::RemoteConfig) -> forge_tools::tunnel::TunnelConfig {
    forge_tools::tunnel::TunnelConfig {
        tunnel_name: cfg.tunnel_name.clone(),
        tunnel_hostname: cfg.tunnel_hostname.clone(),
    }
}

pub(crate) fn preferred_tunnel_kind(cfg: &forge_config::RemoteConfig) -> Option<TunnelKind> {
    forge_tools::tunnel::preferred_tunnel_kind(&tunnel_config(cfg))
}

pub(crate) fn resolve_tunnel_kind(cfg: &forge_config::RemoteConfig) -> std::io::Result<TunnelKind> {
    forge_tools::tunnel::resolve_tunnel_kind(&tunnel_config(cfg))
}

pub(crate) async fn spawn_tunnel(
    kind: TunnelKind,
    local_port: u16,
    remote_cfg: &forge_config::RemoteConfig,
) -> std::io::Result<(String, tokio::process::Child)> {
    forge_tools::tunnel::spawn_tunnel(kind, local_port, &tunnel_config(remote_cfg)).await
}

/// A token-gated URL is printed into the TUI so the user can scan/click to connect.
#[derive(Debug, Clone)]
#[allow(dead_code)] // `token` is read by tests + serves as a stable handle field
pub struct RemoteUrl {
    /// `http(s)://host:port/TOKEN` — the full connect URL (host resolved best-effort).
    pub url: String,
    /// The LAN-visible host:port, for the scrollback note ("listening on …").
    pub addr: SocketAddr,
    /// The random path token (also the WS auth key).
    pub token: String,
    /// SHA-256 fingerprint of the TLS certificate (LAN HTTPS only), colon-separated uppercase
    /// hex. `None` for loopback (HTTP) and tunnel modes (provider terminates TLS).
    pub tls_fingerprint: Option<String>,
}

/// Wire-protocol version for the remote control page ⇄ server contract. Bumped whenever the
/// [`Snapshot`] / [`RemoteInput`] shape changes in a way the page must know about; the page
/// shows a "refresh to update" hint when its bundled version and the server's disagree.
///
/// v3: `Snapshot` gained `prompt_seq`/`notes`/`revision`; `Allow`/`Answer` REQUIRE a `seq`
/// echoing the snapshot's `prompt_seq` (a v2 page's seq-less answers are rejected by design —
/// they can't prove which prompt they target).
///
/// v4: `Snapshot` gained `overlay` (the generic modal projection — palette / every picker /
/// `@path` / config / usage / mesh / workflow) and `copy_text` (the `/copy` payload so the
/// REMOTE device can copy it); `RemoteInput` gained the keystroke channel (`Key`) and the
/// overlay verbs (`OverlaySelect`/`OverlayNav`/`OverlayFilter`/`OverlayCancel`).
///
/// v5: reconnect/replay + full scrollback — the WS handshake accepts `?rev=<last seen revision>`
/// and replays the missed frames from a bounded per-server [`EventLog`] (an unfillable gap
/// falls back to ONE full snapshot flagged `resync: true`, which `Snapshot` gained); a
/// token-scoped `GET /<token>/api/history?before=<seq>&limit=<n>` pages the session's persisted
/// transcript ([`HistoryRow`], newest first) so the page has unlimited scrollback while the
/// snapshot transcript stays a short live tail.
///
/// v6: the multi-session daemon (`forge serve`) — `Snapshot` gained `title` (the session's
/// display name) and `worktree` (the isolated worktree path, when the session runs in one).
/// The daemon serves the same page/assets at a STABLE origin (`/<daemon-token>/`), addresses
/// sessions with `?session=<id>` on the WS + `/api/history`, and adds `GET|POST /api/sessions`
/// plus `POST /api/sessions/:id/archive` for session control. The in-chat single-session
/// `/remote` server carries the same fields (empty title / no worktree) and no `/api/sessions`
/// route — the page detects daemon mode by probing that route.
///
/// v7: review cards + upload. `Snapshot` gained `diff` (the structured per-file diff card — a
/// pending write permission's "what will this touch", or the changes that landed this turn;
/// see [`SnapDiff`]) and `plan` (the `present_plan` proposal projected as a card; see
/// [`SnapPlan`]). `RemoteInput` gained `Attach` (a host-stored upload riding the next prompt —
/// the drain side of the new token-scoped `POST /<t>/api/upload` multipart route, images
/// becoming vision input and text files `@path` mentions). `GET /api/sessions` rows gained the
/// fleet fields (`waiting`/`context_tokens`/`context_limit`) and sort waiting-on-decision
/// first. Voice input is page-side only (Web Speech API) — nothing of it on the wire.
///
/// v8: next-prompt suggestion. `Snapshot` gained `suggested_prompt` (the AI-predicted likely
/// next prompt, if any — mirrors the TUI's ghost text). The page shows it as the composer's
/// placeholder text; there is no Tab-accept affordance on the wire, just a hint.
///
/// v8.1 (additive, no version bump — old clients ignore unknown fields): `Snapshot` gained
/// `workflow` (the live workflow-run projection — see [`SnapWorkflow`]) and `SnapSubagent`
/// gained `id`/`phase`/`ok`, so a client can render the dedicated workflow view (phase
/// timeline + grouped agent rows + failed-agent state) instead of a flat activity list.
///
/// v9: per-line provenance + step/row detail the redesigned screens need. `Snapshot` gained
/// `transcript_rows` — the SAME tail as `transcript`, but each line tagged with where it came
/// from (user echo / assistant prose / tool call+result / system note), so a client can render a
/// tool block instead of guessing from prose. `transcript` is unchanged and still authoritative
/// for clients that only want lines. `SnapPlanStep` gained `status` (correlated with the live
/// task list an approved plan seeds — see [`SnapPlanStep::status`]), `SnapTask` gained
/// `assignee` (the optional owner the model now passes to `update_tasks` when it delegates;
/// `null` when it kept the work) and `SnapSubagent` gained `permission_prompt` (still reserved:
/// the child machinery tracks no per-child prompt today, so it always emits `null` — see its
/// field doc). `GET /<token>/api/history` rows gained `kind` (same vocabulary as
/// `transcript_rows`) and `elapsed_ms` (offset from the session's first visible row, giving a
/// replay scrubber a real zero point), plus an opt-in `?include_tools=1` that widens the page to
/// persisted tool rows (`kind == "tool"`); omitting it serves exactly the pre-v9 row set.
/// Every added field carries `#[serde(default)]` and every client treats it as
/// optional, so a v8 host ↔ v9 client (missing fields) and a v9 host ↔ v8 client (unknown
/// fields ignored) both degrade to exactly the v8 experience instead of breaking.
///
/// v10: `Snapshot` gained `permission_mode`, the stable canonical key for the active permission
/// posture. `temper` remains the human-facing label for older clients.
pub const PROTOCOL_VERSION: u32 = 10;

pub(crate) mod ci;
mod event_log;
pub(crate) mod goal;
mod thread_error;
pub use ci::SnapCi;
use event_log::lock_event_log;
pub use event_log::{EventLog, SnapshotFrame, EVENT_LOG_CAP};
pub use goal::SnapGoal;
pub use thread_error::{HistoryGap, LastTurnEnd, ThreadError};

/// Hard cap on a single inbound WebSocket frame (a [`RemoteInput`]). Inputs are short prompts or
/// answers; anything larger is dropped to bound memory + parse cost from a hostile/buggy client.
pub(crate) const MAX_INPUT_BYTES: usize = 256 * 1024;

/// One tracked task in the live task list, projected for the wire (status as a stable word).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapTask {
    pub title: String,
    /// "pending" | "in_progress" | "done".
    pub status: String,
    /// The subagent/worker this task is assigned to (v9), straight from the optional `assignee`
    /// the model passed to `update_tasks` — never inferred. `None` whenever the model kept the
    /// work itself (the common case) or omitted the field, so a client renders the task as
    /// unassigned rather than inventing an owner.
    #[serde(default)]
    pub assignee: Option<String>,
}

/// One live subagent row, projected for the wire.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapSubagent {
    /// Stable per-child id (v8.1) — lets a client keep a drill-in open across frames even as
    /// rows reorder or new agents start. Empty from pre-8.1 hosts.
    #[serde(default)]
    pub id: String,
    pub agent: String,
    pub task: String,
    pub model: Option<String>,
    /// The workflow `phase()` label this row belongs to (v8.1) — `None` for a plain
    /// `spawn_agents` batch. Clients group rows sharing a phase under one header.
    #[serde(default)]
    pub phase: Option<String>,
    /// Trailing edge of the child's streamed activity.
    pub last: String,
    pub done: bool,
    /// Only meaningful once `done` (v8.1): whether the child's call succeeded. `true` while
    /// running — no news isn't bad news.
    pub ok: bool,
    pub cost: f64,
    /// A permission prompt this CHILD is blocked on (v9). Reserved and always `None` today:
    /// subagents run headless through `run_subagent_tool`, where the gate resolves `Ask` as
    /// Deny rather than asking anyone — a child can never be parked on a prompt. Every
    /// interactive prompt is session-level and rides in [`Snapshot::permission_prompt`].
    #[serde(default)]
    pub permission_prompt: Option<String>,
    /// The child's own session id, present only when this row is a persisted child session the
    /// daemon can serve as a nested read-only session (`/ws?session=<id>`, `/api/history`).
    /// Absent for bridged-CLI subagents, which have no session of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// The parent a subagent child session hangs off; set on a child's snapshot only.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapParent {
    pub id: String,
    pub title: String,
}

/// The live workflow-run projection (v8.1) — phases + narration + finish state. Agent rows ride
/// in [`Snapshot::subagents`] with their `phase` attached, so this stays cheap per frame.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapWorkflow {
    /// A script is executing (between WorkflowStarted and WorkflowFinished).
    pub active: bool,
    /// Saved-script name (`/workflow run <name>`); `None` for a model-authored script.
    pub name: Option<String>,
    /// `phase()` titles in call order — the client's phase timeline skeleton.
    pub phases: Vec<String>,
    /// Tail of the script's `log()` narration feed (bounded).
    pub logs: Vec<String>,
    /// `Some` once the run finished: whether every agent succeeded.
    pub finished_ok: Option<bool>,
    /// One-line finish summary (or interrupt reason), once finished.
    pub summary: Option<String>,
}

/// One finalized scrollback line with the provenance the render loop knew when it emitted it
/// (v9) — the structured twin of a [`Snapshot::transcript`] entry, at the same index.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapTranscriptRow {
    /// "user" | "assistant" | "tool" | "system". `system` covers everything that is neither a
    /// user echo, model prose, nor tool activity: warnings, errors, command feedback, banners.
    pub kind: String,
    /// The line's plain text — identical to the `transcript` entry at this index.
    pub text: String,
    /// The tool name, on `kind == "tool"` rows only.
    #[serde(default)]
    pub tool: Option<String>,
    /// Kind-specific detail: `"ok"` / `"failed"` on a tool RESULT row (the call row leaves it
    /// `None`, so a client can pair a call with its outcome). Unused by other kinds.
    #[serde(default)]
    pub meta: Option<String>,
}

/// One selectable option of a pending AskUserQuestion, so the page can render tappable buttons
/// instead of forcing the user to type a number on a phone keyboard.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapOption {
    pub label: String,
    pub description: String,
}

/// The repository an idle Home-scope session keeps working in ([`Snapshot::project_suggestion`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SnapProjectSuggestion {
    /// Absolute path of the repository root: what [`RemoteInput::ProjectMove`] echoes back.
    pub path: String,
    /// The directory name, for the card's title.
    pub name: String,
    /// How many shell calls entered it.
    pub calls: u32,
}

/// One row of the projected modal overlay ([`SnapOverlay::rows`]): an opaque `id` the page echoes
/// back in [`RemoteInput::OverlaySelect`], display strings, the cursor flag, and an optional
/// group header (e.g. a workflow phase).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapRow {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub selected: bool,
    pub group: Option<String>,
}

/// One `@@` hunk of a [`SnapDiffFile`]: the unified-diff header (`@@ -a,b +c,d @@`, old/new
/// line spans) plus body lines, each prefixed `+`/`-`/` ` (the gutter is the first character —
/// the page styles on it and renders the rest verbatim).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapDiffHunk {
    pub header: String,
    pub lines: Vec<String>,
}

/// One file of the remote diff card. `adds`/`dels` count the WHOLE change; `hunks` carry at
/// most ~40 lines per file (`skipped_lines` says how many more exist — the full content stays
/// host-side, in the TUI scrollback and the tool result).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapDiffFile {
    pub path: String,
    /// "created" | "modified" | "deleted".
    pub kind: String,
    /// Non-UTF-8 target — no textual hunks, the page shows a one-line summary.
    pub binary: bool,
    pub adds: usize,
    pub dels: usize,
    pub hunks: Vec<SnapDiffHunk>,
    pub skipped_lines: usize,
}

/// The structured diff card (v7): while a write permission is pending, the ONE proposed change
/// that Allow would apply (`pending: true` — "what will this touch"); otherwise every change
/// that landed this turn (capped to 10 files, `skipped_files` counting evictions).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapDiff {
    pub pending: bool,
    pub files: Vec<SnapDiffFile>,
    pub skipped_files: usize,
}

/// One step of a projected plan card.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapPlanStep {
    pub title: String,
    pub detail: String,
    /// "queued" | "in_progress" | "done" (v9). A `PlanStep` itself has no execution state —
    /// approving a plan is what gives it one: `activate_plan_tasks` seeds the live task list
    /// with one task per step (same trimmed title), and the model then drives those through
    /// `update_tasks`. So this is the matching task's status, not an invented one, and stays
    /// "queued" for every step with no task behind it yet (an unapproved proposal, or a task
    /// list the model has since rewritten past recognition).
    #[serde(default)]
    pub status: String,
}

/// The `present_plan` proposal projected as a card (v7). While the turn-end approval question
/// is pending (its options include "Build it"), the page renders Approve/Revise/Cancel buttons
/// that answer THAT question — the identical path a local choice takes.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapPlan {
    pub title: String,
    pub steps: Vec<SnapPlanStep>,
    pub notes: Option<String>,
}

/// The generic modal-overlay projection: whatever surface currently owns the TUI keyboard — the
/// command palette, any picker kind, the `@path` picker, the `/config` wizard, or an
/// informational overlay (`/usage`, `/mesh`, the workflow view) — rendered by the page as
/// tappable rows / a filter box / a free-text box / a text body. This is the ONE mechanism that
/// makes every slash command remote-drivable: any future picker only needs a projection arm, no
/// new wire types. Mapped from `forge_tui::OverlaySnapshot` by the render loop.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapOverlay {
    /// Stable discriminator: `"palette"`, `"picker:<kind>"`, `"config"`, `"overlay:usage"`,
    /// `"overlay:mesh"`, `"overlay:workflow"`.
    pub kind: String,
    pub title: String,
    pub rows: Vec<SnapRow>,
    /// Cursor index into `rows` (server-authoritative — the page highlights, never moves it).
    pub selected: usize,
    /// `Some` when the overlay has a type-to-filter query ([`RemoteInput::OverlayFilter`]).
    pub filter: Option<String>,
    /// True while the overlay is collecting a free-form value (e.g. a `/config` field edit).
    pub free_text: bool,
    /// Pre-rendered text for informational overlays (usage / mesh / workflow narration).
    pub body: Option<String>,
}

/// One frame of visible state broadcast to every connected browser, so the control page mirrors
/// the TUI statusline + the tail of the conversation. Cheap to build (plain strings) and JSON, so
/// a phone renders it without any client-side framework.
///
/// `PartialEq` is load-bearing: the render loop compares each candidate against the last
/// broadcast snapshot and only `watch::send`s on a real change — without that, the ~60 Hz busy
/// loop pushed an identical JSON frame every 16 ms to every client (battery/bandwidth burn, and
/// the page's action buttons were destroyed/recreated under the user's finger).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Snapshot {
    /// Wire-protocol version (see [`PROTOCOL_VERSION`]); the page warns on a mismatch.
    pub protocol: u32,
    /// The active session id — shown in the header so the operator knows which session they drive.
    pub session_id: String,
    /// The session's display title (v6). Empty when unnamed (the page falls back to the id).
    pub title: String,
    /// The working directory the session runs in (header context).
    pub cwd: String,
    /// The isolated worktree the session runs in (v6), when created with `worktree: true` —
    /// `None` for sessions running directly in their cwd.
    pub worktree: Option<String>,
    /// Whether the session's working directory has been intentionally initialized for Forge.
    pub project_initialized: bool,
    /// Why the initialization banner is shown, when `project_initialized` is false.
    pub project_init_hint: Option<String>,
    /// How the server is exposed: "loopback" | "LAN" | "public (provider)".
    pub exposure: String,
    pub busy: bool,
    pub done: bool,
    /// Coarse outcome of the most recent finished turn: `"success"` or `"failed"`. `None` until
    /// a turn has finished. Additive — a client that doesn't know the key behaves as before, but
    /// without it `busy: false` is the ONLY thing an orchestrator or the phone sees, and a session
    /// that did the work is indistinguishable from one that burned a turn doing nothing.
    #[serde(default)]
    pub last_turn_outcome: Option<String>,
    /// The precise stop reason behind `last_turn_outcome` (`final_answer`, `max_steps`,
    /// `budget_exhausted`, `interrupted`, `no_output`, `stalled`), for callers that want the detail.
    #[serde(default)]
    pub last_stop_reason: Option<String>,
    /// Turns this driver has finished (additive). Restarts at 0 when the driver restarts, so a
    /// watcher detects a finished turn by the count growing, not by polling `busy` edges.
    #[serde(default)]
    pub turns_finished: u64,
    /// The active operating temper label (e.g. "Ask").
    pub temper: String,
    /// The canonical permission-mode key (`default`, `accept-edits`, `bypass`, or `plan`) (v10).
    #[serde(default)]
    pub permission_mode: String,
    /// The session's current reasoning effort (`low` through `whitehot`).
    #[serde(default)]
    pub effort: String,
    /// Mesh routing: tier + model, or "—" when unset.
    pub tier: Option<String>,
    pub model: String,
    /// Whether `model` is a pin the user chose rather than the mesh's latest pick (additive).
    /// Without it a phone showed an Automatic session's last routed model as if it were pinned.
    #[serde(default)]
    pub model_pinned: bool,
    /// Session spend in USD.
    pub cost_usd: f64,
    /// Context-window fill: tokens used + limit (if known).
    pub context_tokens: u64,
    pub context_limit: Option<u32>,
    /// The trailing edge of the in-flight streaming reply (plain text; re-sent each frame).
    pub streaming: String,
    /// UTF-16 code units of the reply that precede `streaming` (additive). `streaming` is only
    /// the reply's last 2 KiB, so a client keeps what it already has up to this offset and
    /// appends the tail; 0 while the whole reply fits, and from an older host.
    #[serde(default)]
    pub streaming_offset: u64,
    /// What the running turn is doing, in words ("model reasoning", "running tool"); "" when
    /// idle (additive). Changes only at phase boundaries, so it costs no extra frames.
    #[serde(default)]
    pub activity: String,
    /// When the running turn started, Unix milliseconds; 0 when idle (additive).
    #[serde(default)]
    pub turn_started_at: u64,
    /// The expert-on-call line, `expert: <model> · 1 consult · 2.1% of weekly window` (additive).
    /// Absent until the session has consulted its expert (`[harness.expert]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert: Option<String>,
    /// Recent finalized scrollback lines (plain text, newest last; bounded).
    pub transcript: Vec<String>,
    /// The same lines, each tagged with its provenance (v9) — see [`SnapTranscriptRow`]. Rides
    /// alongside `transcript` rather than replacing it: clients that only render text keep
    /// working, clients that want a tool-output block read this instead. Same length and order
    /// as `transcript`; empty from a pre-v9 host.
    #[serde(default)]
    pub transcript_rows: Vec<SnapTranscriptRow>,
    /// How many rows have ever entered the live tail (additive within v10). The tail is a ring of the last few
    /// lines, so `transcript_total - transcript.len()` is the absolute index of its first line: a
    /// client that pages persisted history in uses it to drop the lines that history already
    /// shows instead of rendering the newest turn twice. 0 from an older host.
    #[serde(default)]
    pub transcript_total: u64,
    /// The live task list (`update_tasks`) — drives the remote task panel.
    pub tasks: Vec<SnapTask>,
    /// Live subagents in the current `spawn_agents` batch.
    pub subagents: Vec<SnapSubagent>,
    /// Prompts the operator queued while a turn was running (shown so nothing looks dropped).
    pub queued: Vec<String>,
    /// A pending permission prompt, if the turn is blocked on a y/n.
    pub permission_prompt: Option<String>,
    /// The standing rule the pending permission prompt offers (additive): this command shape was
    /// allowed several times in the project and never refused. A client shows it as a secondary
    /// button and answers `allow` with `scope: "rule"` to accept; absent from older hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_suggestion: Option<forge_types::RuleSuggestion>,
    /// The repository an idle Home-scope session keeps `cd`-ing into (additive): a client shows
    /// "Move it there?" and answers with [`RemoteInput::ProjectMove`] or
    /// [`RemoteInput::ProjectDismiss`]. Absent from older hosts and when nothing is offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_suggestion: Option<SnapProjectSuggestion>,
    /// A pending AskUserQuestion, if the turn is blocked on a choice.
    pub question: Option<String>,
    /// The options for a pending AskUserQuestion (tappable buttons on the page).
    pub question_options: Vec<SnapOption>,
    /// Whether the pending question accepts a free-text answer in addition to its options.
    pub question_allow_other: bool,
    /// The whole pending `ask_user` form (v11 additive): every question, its options, whether
    /// several may be chosen and whether a note is accepted. `question`/`question_options`
    /// mirror the current one so older clients keep working. A client answers the whole form
    /// with one `answer` whose text is `{"answers":[{"selected":[…],"other":…,"note":…},…]}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_form: Option<Vec<forge_types::Question>>,
    /// Index of the question the legacy fields mirror.
    #[serde(default)]
    pub question_index: usize,
    /// The open modal overlay (palette / picker / config / usage / mesh / workflow), if any —
    /// see [`SnapOverlay`]. `None` when nothing modal is open.
    pub overlay: Option<SnapOverlay>,
    /// The structured diff card (v7) — see [`SnapDiff`]. `None` when nothing changed.
    pub diff: Option<SnapDiff>,
    /// The most recent plan proposal (v7) — see [`SnapPlan`].
    pub plan: Option<SnapPlan>,
    /// The live (or just-finished) workflow run this turn (v8.1) — see [`SnapWorkflow`].
    /// `None` when no `run_workflow` script has run this turn.
    #[serde(default)]
    pub workflow: Option<SnapWorkflow>,
    /// The `/goal` run, live or ended (additive) — see [`SnapGoal`]. Absent until one starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<SnapGoal>,
    /// The AI-predicted next prompt (v8), if any — the page shows it as the composer's
    /// placeholder text (prefixed "suggested: "). `None` when there is none, or once dismissed
    /// by a fresh turn/session on the host.
    #[serde(default)]
    pub suggested_prompt: Option<String>,
    /// The most recent `/copy` payload, so the REMOTE device can put it on its own clipboard
    /// (the host's clipboard is useless from a phone). Cleared on the next prompt.
    pub copy_text: Option<String>,
    /// Identity of the currently pending permission prompt / question. Incremented every time a
    /// new prompt is installed; [`RemoteInput::Allow`]/[`RemoteInput::Answer`] must echo it back,
    /// and a mismatch is ignored — so a stale tap can never approve a NEWER (possibly more
    /// dangerous) prompt that replaced the one the page rendered.
    pub prompt_seq: u64,
    /// Recent remote-facing notices (bounded, newest last) — e.g. "that command ran in the TUI",
    /// "stale answer ignored". State (not events) so `watch` coalescing can't drop them.
    pub notes: Vec<String>,
    /// Monotonic snapshot revision, bumped once per *actually broadcast* (i.e. changed) frame.
    pub revision: u64,
    /// `true` when this frame is a full-state resynchronization rather than part of the
    /// contiguous revision stream — the first frame of a connection whose `?rev=` was absent,
    /// stale (evicted from the event log), or unknown. Tells the page to accept the frame even
    /// though its revision doesn't follow the last one it saw.
    pub resync: bool,
    /// `true` once remote control has been turned off (tells the page to stop reconnecting).
    pub closed: bool,
    /// Set when this snapshot describes a subagent child session served read-only through its
    /// parent; absent for every ordinary session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SnapParent>,
    /// Why the last turn failed, set from the turn's end until the next turn starts (additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_error: Option<ThreadError>,
    /// How the last turn ended when it did not finish cleanly (additive): the reason it stopped
    /// and a plain label, kept until the next turn ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_end: Option<LastTurnEnd>,
    /// Set on the one resync frame a reconnecting client gets when the host could not replay what
    /// it missed (additive). Per connection, never part of the shared broadcast frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_gap: Option<HistoryGap>,
    /// Progress of the worktree's background copy + `setup` (additive). Absent for sessions
    /// whose worktree needed no provisioning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_setup: Option<SnapWorktreeSetup>,
    /// One line saying what a worktree session was branched from and why, e.g. `based on
    /// origin/main @1a2b3c4 (local main was 3 behind)` (additive). Absent for sessions that did
    /// not create their worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_base: Option<String>,
    /// The rolling output of the foreground tool call in flight (additive): the last few lines,
    /// ANSI stripped, plus how long it has run. Absent when no call is reporting; a client that
    /// does not know the key ignores it. Never part of the transcript or the model's context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_tail: Option<SnapLiveTail>,
    /// Set while the turn waits out a provider outage (additive, `mesh.outage_wait_secs`): which
    /// provider is down, since when, and when the next probe and the end of the wait are. A
    /// client shows it as a banner on the session. Absent otherwise and from older hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outage: Option<SnapOutage>,
    /// The local CI plan for the session's repository (additive): plan size, the run in flight,
    /// the last run per step and the step holding a goal or push back. Absent until the
    /// repository has had a run. The plan itself is `GET /api/sessions/{id}/ci`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<SnapCi>,
}

/// A turn waiting out a provider outage. Times are unix seconds.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapOutage {
    pub model: String,
    pub provider: String,
    pub since_unix: u64,
    pub next_try_unix: u64,
    pub until_unix: u64,
    pub attempts: u32,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapLiveTail {
    pub tool: String,
    pub lines: Vec<String>,
    pub elapsed_ms: u64,
}

/// `state` is `running`, `done` or `failed`; `message` is the summary or the failure with the
/// tail of the command's output.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SnapWorktreeSetup {
    pub state: String,
    pub message: String,
}

/// Minimum gap between two frames that differ only in the streamed reply. A model emits tokens
/// far faster than anyone reads; at the loop's tick rate every token was a full snapshot frame
/// to every client (~33/s from the daemon, ~60/s from a remote-controlled TUI), which costs
/// phones battery, data and JS time. Any other change still goes out on the next tick.
pub(crate) const STREAM_FRAME_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Paces frames that only move the streamed reply forward; see [`STREAM_FRAME_INTERVAL`].
#[derive(Default)]
pub(crate) struct StreamPacer {
    last_sent: Option<std::time::Instant>,
}

impl StreamPacer {
    /// Whether `next` should wait: it differs from the last sent frame only in the streamed
    /// reply, and that frame went out less than [`STREAM_FRAME_INTERVAL`] ago. The caller keeps
    /// rebuilding while busy, so the held text goes out on a later tick (or with the next real
    /// change, whichever comes first).
    pub(crate) fn hold(&self, prev: Option<&Snapshot>, next: &Snapshot) -> bool {
        let recent = self
            .last_sent
            .is_some_and(|at| at.elapsed() < STREAM_FRAME_INTERVAL);
        recent && prev.is_some_and(|prev| next.only_stream_differs(prev))
    }

    pub(crate) fn sent(&mut self) {
        self.last_sent = Some(std::time::Instant::now());
    }
}

impl Snapshot {
    /// Whether `self` and `prev` differ only in the streamed reply text and its offset (the
    /// revision is ignored too: candidates carry the last one until they are sent).
    fn only_stream_differs(&self, prev: &Snapshot) -> bool {
        let aligned = Snapshot {
            streaming: prev.streaming.clone(),
            streaming_offset: prev.streaming_offset,
            revision: prev.revision,
            ..self.clone()
        };
        aligned == *prev
    }
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            session_id: String::new(),
            title: String::new(),
            cwd: String::new(),
            worktree: None,
            project_initialized: true,
            project_init_hint: None,
            exposure: String::new(),
            busy: false,
            done: false,
            last_turn_outcome: None,
            last_stop_reason: None,
            turns_finished: 0,
            temper: String::new(),
            permission_mode: String::new(),
            effort: String::new(),
            tier: None,
            model: "—".to_string(),
            model_pinned: false,
            cost_usd: 0.0,
            context_tokens: 0,
            context_limit: None,
            streaming: String::new(),
            streaming_offset: 0,
            activity: String::new(),
            turn_started_at: 0,
            expert: None,
            transcript: Vec::new(),
            transcript_rows: Vec::new(),
            transcript_total: 0,
            tasks: Vec::new(),
            subagents: Vec::new(),
            queued: Vec::new(),
            permission_prompt: None,
            permission_suggestion: None,
            project_suggestion: None,
            question: None,
            question_options: Vec::new(),
            question_allow_other: false,
            question_form: None,
            question_index: 0,
            overlay: None,
            diff: None,
            plan: None,
            workflow: None,
            goal: None,
            suggested_prompt: None,
            copy_text: None,
            prompt_seq: 0,
            notes: Vec::new(),
            revision: 0,
            resync: false,
            closed: false,
            parent: None,
            thread_error: None,
            last_turn_end: None,
            history_gap: None,
            worktree_setup: None,
            worktree_base: None,
            live_tail: None,
            outage: None,
            ci: None,
        }
    }
}

/// One persisted transcript row served by `GET /<token>/api/history` — the full-scrollback
/// pagination seam (the live [`Snapshot::transcript`] is only a short tail). `role` is the
/// stored role string (`"user"` / `"assistant"` / `"system"`); `visibility` is `"llm"` for
/// normal turns and `"ui"` for user-facing notes (which ARE part of the visible conversation).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HistoryRow {
    pub seq: i64,
    pub role: String,
    pub content: String,
    pub model: Option<String>,
    pub created_at: i64,
    pub visibility: String,
    /// The row's provenance in the same vocabulary as [`SnapTranscriptRow::kind`] (v9), so a
    /// replay renders a paged-in row exactly like a live one. Derived from `role` + `visibility`.
    /// `"tool"` appears ONLY on a page requested with `?include_tools=1`; without it the store
    /// selects just user/assistant turns and `visibility='ui'` notes, exactly as before.
    #[serde(default)]
    pub kind: String,
    /// Milliseconds from the session's FIRST visible row to this one (v9) — the zero point a
    /// replay scrubber needs, which raw `created_at` epochs don't give. `None` when the epoch
    /// couldn't be read. Measured over the SAME row set the request returns, so the zero point
    /// is stable across pages (but does differ between an `include_tools` page and a plain one,
    /// which is the honest answer: they are different transcripts).
    #[serde(default)]
    pub elapsed_ms: Option<i64>,
    /// The tool name on `kind == "tool"` rows — same field as [`SnapTranscriptRow::tool`], so a
    /// paged-in tool row renders like a live one. `None` on every other kind, and on a tool row
    /// whose call carrier is no longer recoverable from the store.
    #[serde(default)]
    pub tool: Option<String>,
    /// Which half of the tool interaction a `kind == "tool"` row is: `"call"` (the arguments the
    /// model sent, in `content`) or `"result"` (what came back). Only an `?include_tools=1` page
    /// has either.
    ///
    /// Not folded into [`SnapTranscriptRow::meta`]'s vocabulary (`"ok"`/`"failed"` on a result,
    /// `None` on a call) because a PERSISTED result row carries no outcome — the `tool_call` audit
    /// table can't be paired back to a specific result row when a turn made parallel calls — so a
    /// `meta`-less history row would be an unreadable "call or status-less result".
    ///
    /// `skip_serializing_if` keeps the default page (no `include_tools`) byte-identical to what it
    /// served before this field existed; every row there would otherwise gain a `"tool_phase":null`
    /// the bundled PWA and older clients never saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_phase: Option<String>,
    /// Lines an edit call changed and what a model reply cost; each key is present only when the
    /// store can state it.
    #[serde(flatten)]
    pub stats: forge_store::RowStats,
}

/// The seam through which the server reads persisted transcript pages WITHOUT depending on
/// `forge-store`: `(session_id, before_seq, limit, include_tools)` → rows newest first. Built by
/// the caller (run.rs) over the session's open store handle. `include_tools` is the opt-in behind
/// `?include_tools=1`; `false` is the historical page.
pub type HistoryProvider =
    Arc<dyn Fn(&str, Option<i64>, usize, bool) -> Vec<HistoryRow> + Send + Sync>;

/// An input from a remote browser, drained by the render loop and injected like a local
/// keystroke / command. `Interrupt` maps to Esc-while-busy; `Answer` resolves a permission
/// prompt or an AskUserQuestion (the loop routes it to whichever is pending).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteInput {
    /// Submit a prompt (or a `/command`) — exactly as if typed + Enter in the TUI.
    ///
    /// `attachments` (added v7.1) is the message-correlated, client-computed list of uploads
    /// that ride THIS specific prompt — e.g. the mobile composer's tray at send time. When
    /// present (`Some`, even an empty list) it is authoritative for this turn: exactly those
    /// uploads ride it and any ambient `Attach` state (an upload the user later removed from the
    /// tray, or one for an adjacent message) is discarded. `#[serde(default)]` keeps a bare
    /// `{"kind":"prompt","text":"..."}` (older clients, or the local TUI's own ambient
    /// `/image <path>` flow) parsing as `None`, which keeps the old ambient
    /// `Attach`-then-`Prompt` behavior.
    Prompt {
        text: String,
        #[serde(default)]
        attachments: Option<Vec<PromptAttachment>>,
    },
    /// Answer a pending permission prompt: `true` = allow (y), `false` = deny (n). `seq` echoes
    /// the [`Snapshot::prompt_seq`] the page rendered its buttons from; the drain ignores a
    /// mismatch (the prompt changed under the tap). REQUIRED — a seq-less legacy (v2) answer
    /// fails to parse and is dropped, by design: it can't prove which prompt it approves.
    ///
    /// `note` is the optional one-line reason (on a deny) or instruction (on an allow) the user
    /// typed; it reaches the model with the tool result. Absent from older clients.
    ///
    /// `scope` widens an allow: `"session"` is the TUI's "allow for this session" (a grant scoped
    /// to what the prompt showed, not saved); `"rule"` accepts the rule the snapshot's
    /// `permission_suggestion` offered (a project-scoped always-allow). Absent or unknown means
    /// allow once, so an older client or daemon degrades to the plain allow.
    Allow {
        yes: bool,
        seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
    },
    /// Accept the snapshot's `project_suggestion`: re-root the session into that repository, as
    /// `/project` does. `path` echoes the suggestion the client rendered; one that no longer
    /// matches (the offer changed or was already answered) is dropped with a note.
    ProjectMove { path: String },
    /// Decline the snapshot's `project_suggestion`: it is not offered again for that repository in
    /// this session. `path` echoes the suggestion as on [`RemoteInput::ProjectMove`].
    ProjectDismiss { path: String },
    /// Answer a pending AskUserQuestion with a free-text line (a number picks an option). `seq`
    /// as on [`RemoteInput::Allow`].
    Answer { text: String, seq: u64 },
    /// Esc-while-busy: stop the current turn (ignored when idle).
    Interrupt,
    /// Remove ONE not-yet-started queued prompt (added v7.2 — the mobile queued-chip tap).
    /// `index` is the position in [`Snapshot::queued`] the client rendered; `text` echoes the
    /// prompt at that position so a queue that shifted under the tap (a turn completed and
    /// consumed the head) is detected and the stale dequeue is dropped — same philosophy as
    /// the seq-checked [`RemoteInput::Allow`]/[`RemoteInput::Answer`].
    Dequeue { index: u64, text: String },
    /// A named keystroke (see [`named_key`]) injected through the SAME key path a local
    /// keystroke takes — the parity primitive for driving pickers/overlays. Dropped (with a
    /// note) while a permission prompt / question is pending: those must be answered via the
    /// seq-checked [`RemoteInput::Allow`]/[`RemoteInput::Answer`] only.
    Key { key: String },
    /// Move the open overlay's cursor onto the row with this `id`, then commit it exactly as a
    /// local Enter would.
    OverlaySelect { id: String },
    /// Move the open overlay's cursor by `delta` rows (negative = up), as repeated ↑/↓ keys.
    OverlayNav { delta: i32 },
    /// Replace the open overlay's filter/query text (or the value being edited, when
    /// [`SnapOverlay::free_text`] is set).
    OverlayFilter { text: String },
    /// Close the open overlay (Esc) — a no-op when nothing modal is open, so it can never
    /// interrupt a turn or quit the host by accident.
    OverlayCancel,
    /// A file stored by `POST /<t>/api/upload` should ride the NEXT prompt: an image becomes
    /// vision input (`Session::attach_images`), a text file an `@path` mention prepended to the
    /// next prompt. The drain confines `path` to the session's `.forge/uploads/` scratch area —
    /// this input exists only as the upload route's delivery leg, so an arbitrary host path
    /// (e.g. a WS client probing for secret files) is refused with a note.
    Attach { path: String, image: bool },
    /// A fleet-messaging "steer" delivery (`message_session`/`forge send --steer`): outrank the
    /// FIFO follow-up backlog for the target's very next turn boundary. Never injected into a
    /// turn already streaming — while busy it jumps to the FRONT of the queue instead of the
    /// back; while idle it starts a turn immediately, exactly like [`RemoteInput::Prompt`] (there
    /// is no backlog to outrank).
    Steer { text: String },
    /// A fleet-messaging "follow_up" delivery: queued FIFO behind the current turn and run when
    /// it ends. Unlike a [`RemoteInput::Prompt`] typed mid-turn it is never offered to the
    /// running turn at its next step, so a peer's follow-up cannot act as a steer. While idle it
    /// starts a turn immediately, exactly like [`RemoteInput::Prompt`].
    FollowUp { text: String },
    /// The app's "queue, don't steer" send: like a [`RemoteInput::Prompt`] typed mid-turn, but the
    /// text only waits behind the running turn and is never offered to it. While idle it starts a
    /// turn immediately, exactly like a prompt.
    Queue {
        text: String,
        #[serde(default)]
        attachments: Option<Vec<PromptAttachment>>,
    },
    /// Move ONE queued prompt to position `to` in [`Snapshot::queued`]. `index` + `text` echo the
    /// row the client rendered, so a queue that shifted under the tap is detected and dropped.
    QueueMove { index: u64, text: String, to: u64 },
    /// Run ONE queued prompt next: put it at the head of the queue and stop the running turn, as
    /// Esc does in the terminal (`index` + `text` as on [`RemoteInput::QueueMove`]).
    QueueSendNow { index: u64, text: String },
}

/// One message-correlated attachment riding a [`RemoteInput::Prompt`] (v7.1) — the client's own
/// upload path for a file it already POSTed to `/api/upload`. Confined to the session's
/// `.forge/uploads/` scratch area at resolution time, exactly like [`RemoteInput::Attach`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct PromptAttachment {
    pub path: String,
    pub image: bool,
}

/// Map a wire key name to the TUI key it injects. The names are part of the v4 protocol:
/// `Up | Down | Enter | Esc | Tab | BTab | PageUp | PageDown | Home | End | Backspace |
/// Char:<c>`. `BTab` is SHIFT+TAB (the temper cycler). `None` for anything else — the drain
/// notes and drops it rather than guessing.
pub fn named_key(name: &str) -> Option<forge_tui::KeyKind> {
    use forge_tui::KeyKind as K;
    Some(match name {
        "Up" => K::Up,
        "Down" => K::Down,
        "Enter" => K::Enter,
        "Esc" => K::Esc,
        "Tab" => K::Tab,
        "BTab" => K::CycleTemper,
        "PageUp" => K::PageUp,
        "PageDown" => K::PageDown,
        "Home" => K::Home,
        "End" => K::End,
        "Backspace" => K::Backspace,
        _ => {
            let c = name.strip_prefix("Char:")?;
            let mut chars = c.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None; // exactly one char
            }
            K::Char(ch)
        }
    })
}

/// Longest remote note kept: one line of reasoning, not a pasted essay.
const MAX_REMOTE_NOTE_CHARS: usize = 500;

/// The confirm reply a remote [`RemoteInput::Allow`] resolves to: the allow/deny outcome plus the
/// optional one-line note, bounded, which the model reads next to the tool result.
pub fn allow_reply(
    yes: bool,
    note: Option<&str>,
    scope: Option<&str>,
) -> forge_types::ConfirmReply {
    if yes && scope == Some("rule") {
        let mut reply = forge_types::ConfirmReply::accepting_rule();
        reply.note = bounded_note(note);
        return reply;
    }
    let outcome = if yes && scope == Some("session") {
        forge_types::ConfirmOutcome::AllowSession
    } else if yes {
        forge_types::ConfirmOutcome::Allow
    } else {
        forge_types::ConfirmOutcome::Deny
    };
    forge_types::ConfirmReply::with_note(outcome, &bounded_note(note).unwrap_or_default())
}

fn bounded_note(note: Option<&str>) -> Option<String> {
    let note: String = note
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(MAX_REMOTE_NOTE_CHARS)
        .collect();
    let note = note.trim();
    (!note.is_empty()).then(|| note.to_string())
}

/// True when a remote Allow/Answer's echoed `seq` targets the prompt that is pending NOW (see
/// [`Snapshot::prompt_seq`]). A mismatch means the prompt changed after the page rendered its
/// buttons — the answer is stale and must be ignored rather than resolving the wrong prompt.
pub fn prompt_seq_current(current: u64, sent: u64) -> bool {
    current == sent
}

/// The human exposure label shown in the page header ("loopback" | "LAN" | "public (provider)").
/// `tls_failed` (LAN only) turns the label into an explicit *unavailable* — the server is NOT
/// listening after a TLS setup failure, and pretending otherwise ("LAN") lies to the operator.
pub fn exposure_label(tunnel: Option<&str>, lan_tls: bool, tls_failed: bool) -> String {
    if let Some(t) = tunnel {
        format!("public ({t})")
    } else if lan_tls {
        if tls_failed {
            "LAN (unavailable — TLS failed)".to_string()
        } else {
            "LAN".to_string()
        }
    } else {
        "loopback".to_string()
    }
}

/// The handle the render loop holds: publish a new [`Snapshot`] every dirty frame, and drain
/// queued [`RemoteInput`]s to inject them. Dropping it stops the server.
pub struct RemoteControl {
    /// Publish the latest visible state; the WS task forwards it to every browser.
    /// Use [`Self::broadcast`] (never `send` directly) so the frame also lands in the replay log.
    pub snapshot_tx: watch::Sender<Arc<SnapshotFrame>>,
    /// Every broadcast frame, retained (bounded) for reconnect replay — shared with the WS
    /// handler, which answers `?rev=<n>` handshakes from it.
    events: Arc<std::sync::Mutex<EventLog>>,
    /// Inputs queued by remote browsers; the render loop drains these each iteration.
    pub input_rx: mpsc::Receiver<RemoteInput>,
    /// The connect URL + token (printed once into scrollback).
    pub url: RemoteUrl,
    /// Abort the server task on drop so the port frees immediately.
    _server: JoinHandle<()>,
    /// The public-tunnel child process (`--anywhere` only). `kill_on_drop`, so dropping the
    /// handle tears the tunnel down with the server. `None` for LAN/loopback exposure.
    _tunnel: Option<tokio::process::Child>,
    /// The tunnel provider's human label (`--anywhere` only), for the scrollback note.
    pub tunnel: Option<&'static str>,
    /// Set from the spawned server task if a `Lan` bind's TLS setup fails *after* [`start`]
    /// already returned an `https://` URL (see [`Self::tls_failed`]) — the connect URL and cert
    /// fingerprint were fixed at return time and can't be corrected in place, so this is checked
    /// separately wherever the exposure is reported (e.g. the remote-page header).
    tls_failed: Arc<AtomicBool>,
    /// Set when the loopback/HTTP server exits with a runtime error after its URL was published.
    server_error: Arc<Mutex<Option<String>>>,
}

impl RemoteControl {
    /// True once a `Lan`-exposure bind's TLS setup has failed asynchronously — the server is NOT
    /// listening (there is no cleartext fallback: it would lie about the transport and be
    /// unreachable at the already-printed `https://` URL anyway), so remote control is
    /// unavailable. Always `false` for `Local`/`Anywhere` (no TLS is attempted).
    pub fn tls_failed(&self) -> bool {
        self.tls_failed.load(Ordering::Relaxed)
    }

    /// Runtime error from the server task, if it exited after startup. A URL is not useful once
    /// its listener has failed, so the render loop surfaces this to the user instead of leaving a
    /// dead remote-control link in the transcript.
    pub fn server_error(&self) -> Option<String> {
        self.server_error
            .lock()
            .ok()
            .and_then(|error| error.clone())
    }

    /// Publish a frame to every connected browser AND record it in the replay log. The render
    /// loop must use this (never `snapshot_tx.send` directly): a frame that skipped the log
    /// would be unreplayable, so a reconnecting client would resync (full rebuild) instead of
    /// receiving exactly what it missed. `snap.revision` must already be bumped by the caller.
    pub fn broadcast(&self, snap: Snapshot) {
        let frame = Arc::new(SnapshotFrame::new(snap));
        lock_event_log(&self.events).push(frame.snapshot.revision, frame.clone());
        let _ = self.snapshot_tx.send(frame);
    }
}

impl Drop for RemoteControl {
    fn drop(&mut self) {
        // Mark closed so connected browsers stop reconnecting, then tear the server down. The
        // revision bump matters: the page drops frames at or below the revision it already saw
        // (reconnect-replay dedup), and `closed` rides on otherwise-unchanged state.
        let last = self.snapshot_tx.borrow().snapshot.clone();
        let _ = self.snapshot_tx.send(Arc::new(SnapshotFrame::new(Snapshot {
            closed: true,
            revision: last.revision + 1,
            ..last
        })));
        self._server.abort();
    }
}

/// A random URL-safe token for path-gating the control page + WS. Lowercase hex is unambiguous
/// on a phone keyboard and survives being embedded in a QR code.
pub(crate) fn random_token() -> String {
    // 16 hex chars (64 bits) sourced from the OS CSPRNG via `rand::random` (already a workspace
    // dependency — see `forge-config::oauth`). This is genuinely load-bearing under `--anywhere`,
    // where the token is the sole authentication for a public, internet-reachable control
    // channel, so it must not be derived from guessable/low-entropy inputs like the process
    // start time or pid.
    format!("{:016x}", rand::random::<u64>())
}

/// Best-effort LAN hostname for the connect URL. We keep it dependency-free and just return the
/// numeric IP — it always resolves from the phone, and avoids a DNS-lookup edge case where the
/// machine's hostname isn't resolvable on the LAN (which would yield a dead QR code).
fn lan_host(addr: SocketAddr) -> String {
    addr.ip().to_string()
}

/// Discover the IP of the interface that carries this machine's outbound traffic — the address a
/// phone on the same network can actually reach. Binding `0.0.0.0` and printing the *bind*
/// address gave phones a dead `https://0.0.0.0:PORT/…` URL/QR; the OS knows the real interface,
/// and `connect` on a UDP socket resolves the route + local address WITHOUT sending any packet
/// (8.8.8.8 is never contacted). `None` when routing fails (offline, no default route) or the
/// resolved address is unusable (unspecified/loopback) — callers fall back to the bind address.
fn discover_lan_ip() -> Option<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect(("8.8.8.8", 80)).ok()?;
    let ip = sock.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// The host to advertise for a `Lan` bind (URL, QR, cert SANs): the `[remote] host` config
/// override wins (multi-homed/VPN machines where discovery picks the wrong interface), then the
/// discovered outbound-interface IP, then the raw bind address as a last resort.
pub(crate) fn lan_display_host(host_override: Option<&str>, addr: SocketAddr) -> String {
    host_override
        .map(str::to_string)
        .or_else(|| discover_lan_ip().map(|ip| ip.to_string()))
        .unwrap_or_else(|| lan_host(addr))
}

/// Start the remote-control server. The returned [`RemoteControl`] is moved into the render loop;
/// dropping it stops the server and frees the port. [`Exposure`] selects the bind address:
/// `Lan` → `0.0.0.0` (LAN-reachable, HTTPS with self-signed cert), `Local`/`Anywhere` →
/// `127.0.0.1` (loopback, plain HTTP). `Anywhere` binds loopback because the public tunnel
/// ([`start_anywhere`]) provides the public exposure; this fn does NOT spawn the tunnel (it's
/// sync) — use [`start_anywhere`] for that.
///
/// `host_override` (`[remote] host`) replaces the auto-discovered LAN IP in the connect URL,
/// QR code, and certificate SANs; ignored for `Local`/`Anywhere`.
///
/// **TLS**: For the `Lan` exposure the server generates a self-signed certificate and serves
/// HTTPS so the access token never travels in cleartext over the LAN. The cert fingerprint is
/// included in the returned [`RemoteUrl`] so it can be shown to the user. If cert generation
/// fails this returns `Err`; if the async TLS setup fails later the server is declared
/// unavailable (see [`RemoteControl::tls_failed`]) — there is deliberately NO cleartext
/// fallback on the LAN.
///
/// `history` is the persisted-transcript seam behind `GET /<token>/api/history` (full
/// scrollback pagination); `None` serves empty pages (tests / callers without a store).
pub fn start(
    exposure: Exposure,
    host_override: Option<&str>,
    history: Option<HistoryProvider>,
    workspace: Option<&std::sync::Arc<std::sync::RwLock<std::path::PathBuf>>>,
) -> std::io::Result<RemoteControl> {
    let token = random_token();
    let bind_ip: std::net::IpAddr = match exposure {
        Exposure::Lan => std::net::Ipv4Addr::UNSPECIFIED.into(),
        Exposure::Local | Exposure::Anywhere => std::net::Ipv4Addr::LOCALHOST.into(),
    };
    // Port 0 → the OS picks a free ephemeral port (no clashes, no config).
    let listener = std::net::TcpListener::bind((bind_ip, 0))?;
    let addr = listener.local_addr()?;
    // The advertised host: for LAN binds the bind address (0.0.0.0) is meaningless to a phone,
    // so advertise the config override or the discovered outbound-interface IP instead.
    let host = match exposure {
        Exposure::Lan => lan_display_host(host_override, addr),
        Exposure::Local | Exposure::Anywhere => lan_host(addr),
    };

    let (snapshot_tx, snapshot_rx) =
        watch::channel(Arc::new(SnapshotFrame::new(Snapshot::default())));
    let (input_tx, input_rx) = mpsc::channel::<RemoteInput>(64);
    // The replay log (v5 reconnect): every broadcast frame lands here (see
    // `RemoteControl::broadcast`), and the WS handler answers `?rev=` handshakes from it.
    let events = Arc::new(std::sync::Mutex::new(EventLog::new(EVENT_LOG_CAP)));

    let base = format!("/{token}");
    let state = Arc::new(ServerState {
        snapshot_rx: snapshot_rx.clone(),
        input_tx,
        events: events.clone(),
        history,
        base: base.clone(),
        upload_root: workspace.cloned(),
        voice: crate::voice::VoiceState::new(),
    });

    let app = Router::new()
        // The control page (HTML) at /<token> and /<token>/ — the slashed form is the PWA
        // `start_url` so the installed app launches inside the service-worker scope.
        .route(&base, get(control_page))
        .route(&format!("{base}/"), get(control_page))
        // The WebSocket at /<token>/ws — same token gates it. `?rev=<n>` replays missed frames.
        .route(&format!("{base}/ws"), get(ws_handler))
        // Paginated persisted-transcript scrollback (newest first, `?before=<seq>&limit=<n>`).
        // Token-scoped like everything else; this server drives ONE session, so no session
        // parameter exists yet (the multi-session daemon is Phase 4).
        .route(&format!("{base}/api/history"), get(history_page))
        .route(&format!("{base}/api/usage"), get(usage_page))
        // File/image upload (v7): multipart, stored under `<cwd>/.forge/uploads/<session>/`,
        // delivered to the render loop as a `RemoteInput::Attach` riding the next prompt. The
        // per-route body limit replaces axum's 2 MB default (with headroom for boundaries).
        .route(
            &format!("{base}/api/upload"),
            axum::routing::post(upload_handler)
                .layer(axum::extract::DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        // Local whisper.cpp speech-to-text (voice.md, V1): multipart audio in, `{"text": ...}`
        // out. Mirrors the daemon's twin in `serve.rs`.
        .route(
            &format!("{base}/api/voice/transcribe"),
            axum::routing::post(voice_transcribe_handler).layer(
                axum::extract::DefaultBodyLimit::max(crate::voice::VOICE_UPLOAD_BODY_LIMIT),
            ),
        )
        // The page's script + stylesheet as separate token-scoped files, so the CSP needs no
        // 'unsafe-inline' anywhere.
        .route(&format!("{base}/app.js"), get(app_js))
        .route(&format!("{base}/styles.css"), get(styles_css))
        // PWA assets (token-scoped) so the page installs to a phone home screen + runs standalone.
        .route(&format!("{base}/manifest.webmanifest"), get(manifest))
        .route(&format!("{base}/sw.js"), get(service_worker))
        .route(&format!("{base}/icon.svg"), get(icon))
        // A 404 for the root and wrong-token paths (don't leak that remote control is on).
        .fallback(fallback)
        .with_state(state);

    // For the LAN exposure, serve TLS with a self-signed certificate so the access token doesn't
    // travel in cleartext. Any TLS failure means LAN remote control is UNAVAILABLE — never a
    // silent downgrade to plain HTTP: the `https://` URL was already committed (browsers can't
    // reach an `http://` server through it), and a cleartext LAN server would put the token on
    // the wire while the status still said "LAN".
    if exposure == Exposure::Lan {
        // SANs: the advertised LAN IP + localhost (so a browser connecting by hostname also works).
        let sans = vec![host.clone(), "localhost".to_string()];
        let tls = generate_self_signed(sans).map_err(|e| {
            std::io::Error::other(format!(
                "self-signed cert generation failed ({e}) — LAN remote control needs TLS; \
                 try `/remote --local` or `/remote --anywhere`"
            ))
        })?;
        let fingerprint = tls.fingerprint.clone();
        let cert_pem = tls.cert_pem;
        let key_pem = tls.key_pem;
        let url = format!("https://{host}:{}/{}", addr.port(), token);
        // axum-server calls tokio::net::TcpListener::from_std internally, which
        // requires the listener to already be in nonblocking mode.
        listener.set_nonblocking(true)?;

        // axum-server::from_tcp_rustls takes a std::net::TcpListener (non-async).
        // We build the RustlsConfig inside the spawned async task because
        // RustlsConfig::from_pem is async (it spawns blocking work internally).
        // `start()` already committed to an `https://` URL above (before this task even
        // runs), so a failure here can't be corrected in place — `tls_failed` is how the
        // render loop finds out the server never came up.
        let tls_failed = Arc::new(AtomicBool::new(false));
        let tls_failed_task = tls_failed.clone();
        let server = tokio::spawn(async move {
            match axum_server::tls_rustls::RustlsConfig::from_pem(cert_pem, key_pem).await {
                Ok(tls_config) => match axum_server::from_tcp_rustls(listener, tls_config) {
                    Ok(server) => {
                        server.serve(app.into_make_service()).await.ok();
                    }
                    Err(e) => {
                        tracing::warn!(
                            "remote: TLS server setup failed ({e}) — \
                             LAN remote control is unavailable (no cleartext fallback)"
                        );
                        tls_failed_task.store(true, Ordering::Relaxed);
                    }
                },
                Err(e) => {
                    tracing::warn!(
                        "remote: TLS config build failed ({e}) — \
                         LAN remote control is unavailable (no cleartext fallback)"
                    );
                    tls_failed_task.store(true, Ordering::Relaxed);
                }
            }
        });

        return Ok(RemoteControl {
            snapshot_tx,
            events,
            input_rx,
            url: RemoteUrl {
                url,
                addr,
                token,
                tls_fingerprint: Some(fingerprint),
            },
            _server: server,
            _tunnel: None,
            tls_failed,
            server_error: Arc::new(Mutex::new(None)),
            tunnel: None,
        });
    }

    // Plain HTTP path: loopback only (--local / --anywhere) — the connection never leaves the
    // machine (tunnels terminate TLS at the provider).
    // axum wants a tokio TcpListener; convert the blocking std listener we used to read the
    // bound port (so the connect URL is correct before the async task even starts).
    listener.set_nonblocking(true)?;
    let tokio_listener = tokio::net::TcpListener::from_std(listener)?;
    let url = format!("http://{host}:{}/{}", addr.port(), token);

    let server_error = Arc::new(Mutex::new(None));
    let server_error_task = server_error.clone();
    let server = tokio::spawn(async move {
        if let Err(error) = axum::serve(tokio_listener, app).await {
            if let Ok(mut slot) = server_error_task.lock() {
                *slot = Some(error.to_string());
            }
        }
    });

    Ok(RemoteControl {
        snapshot_tx,
        events,
        input_rx,
        url: RemoteUrl {
            url,
            addr,
            token,
            tls_fingerprint: None,
        },
        _server: server,
        _tunnel: None,
        tunnel: None,
        tls_failed: Arc::new(AtomicBool::new(false)),
        server_error,
    })
}

/// Start the server on loopback and pipe it through a public tunnel so any browser, anywhere, can
/// reach it — no manual router port-forwarding. Picks the provider via [`resolve_tunnel_kind`]:
/// the `[remote]` fixed-tunnel config (`tunnel_name`/`tunnel_hostname`) if set, else whichever of
/// cloudflared/ngrok is installed (bore is excluded — cleartext end-to-end). The returned
/// [`RemoteControl`]'s `url` is the PUBLIC `https://…/<token>` — a random `trycloudflare.com`/
/// `ngrok-free.app` URL by default, or the configured stable hostname when a fixed tunnel is
/// set — and it owns the tunnel child (killed on drop). Errors if no tunnel tool is installed,
/// the configured provider doesn't match what's installed, or the tunnel never signals
/// readiness — the caller surfaces the message as an install/setup hint.
pub async fn start_anywhere(
    history: Option<HistoryProvider>,
    remote_cfg: &forge_config::RemoteConfig,
    workspace: Option<&std::sync::Arc<std::sync::RwLock<std::path::PathBuf>>>,
) -> std::io::Result<RemoteControl> {
    let kind = resolve_tunnel_kind(remote_cfg)?;
    let mut rc = start(Exposure::Anywhere, None, history, workspace)?;
    let port = rc.url.addr.port();
    let (public, child) = spawn_tunnel(kind, port, remote_cfg).await?;
    // The control page lives at `/<token>`; the tunnel forwards the whole path, so the public
    // connect URL is the tunnel base + the same token gate.
    rc.url.url = format!("{}/{}", public.trim_end_matches('/'), rc.url.token);
    rc._tunnel = Some(child);
    rc.tunnel = Some(kind.label());
    Ok(rc)
}

#[derive(Clone)]
struct ServerState {
    snapshot_rx: watch::Receiver<Arc<SnapshotFrame>>,
    input_tx: mpsc::Sender<RemoteInput>,
    /// The bounded replay log shared with [`RemoteControl::broadcast`] — answers `?rev=` WS
    /// handshakes with exactly the frames a reconnecting client missed.
    events: Arc<std::sync::Mutex<EventLog>>,
    /// The persisted-transcript seam for `GET /api/history`; `None` serves empty pages.
    history: Option<HistoryProvider>,
    /// The token-gated base path (`/<token>`) — injected into the page + manifest so every URL
    /// (WS, PWA assets, start_url) is correct under a tunnel/LAN host without the page guessing.
    base: String,
    /// Where `POST /api/upload` stores files: `<cwd>/.forge/uploads` (a per-session subdirectory
    /// is created under it). The binding follows live `/new` and `/resume` transitions.
    upload_root: Option<Arc<std::sync::RwLock<std::path::PathBuf>>>,
    /// Local whisper.cpp speech-to-text (`POST /api/voice/transcribe`) — caches the loaded model
    /// across requests.
    voice: crate::voice::VoiceState,
}

/// The `Content-Security-Policy` for the control page. Everything is same-origin — the script,
/// stylesheet, and service worker are separate token-scoped files (`remote_assets/`), so there is
/// no `'unsafe-inline'` anywhere: an injected inline `<script>`/`onclick` can never execute.
/// `connect-src` must name the ws:/wss: schemes explicitly — some browsers don't fold WebSockets
/// into `'self'`.
pub(crate) const PAGE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
     img-src 'self' data:; connect-src 'self' ws: wss:; \
     frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// The single control page: a responsive, dependency-free HTML/CSS/JS shell that mirrors the
/// statusline, shows the streaming reply + recent transcript, and sends inputs over the WS. It's
/// intentionally one self-contained string so there's no static-asset serving to wire up. Takes
/// the shared state so the token base path can be injected. Hardening headers ride along: the
/// page drives a live coding session, so it must never render inside a hostile frame
/// (X-Frame-Options/frame-ancestors) and its token-bearing URL must never leak via the Referer
/// header (Referrer-Policy).
async fn control_page(State(state): State<Arc<ServerState>>) -> Response {
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::X_FRAME_OPTIONS, "DENY"),
            (axum::http::header::CONTENT_SECURITY_POLICY, PAGE_CSP),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
        ],
        CONTROL_PAGE.replace("__BASE__", &state.base),
    )
        .into_response()
}

/// The page's JavaScript (token-scoped, `__BASE__` injected like the page itself).
async fn app_js(State(state): State<Arc<ServerState>>) -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "text/javascript")],
        APP_JS.replace("__BASE__", &state.base),
    )
        .into_response()
}

/// The page's stylesheet (static — no token content).
async fn styles_css() -> Response {
    ([(axum::http::header::CONTENT_TYPE, "text/css")], STYLES_CSS).into_response()
}

/// The token-scoped PWA manifest (`start_url`/`scope` baked to this session's path).
async fn manifest(State(state): State<Arc<ServerState>>) -> Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/manifest+json",
        )],
        manifest_json(&state.base),
    )
        .into_response()
}

/// The service worker that makes the page installable (its scope is this session's token path).
async fn service_worker() -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "text/javascript")],
        SERVICE_WORKER,
    )
        .into_response()
}

/// The app icon (inline SVG; no binary asset to serve).
async fn icon() -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "image/svg+xml")],
        ICON_SVG,
    )
        .into_response()
}

/// A minimal 404 that doesn't reveal remote control is running.
async fn fallback() -> Response {
    (axum::http::StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// Default / maximum page size for `GET /api/history` — what a phone can render and SQLite can
/// serve without a hiccup.
pub(crate) const HISTORY_PAGE_DEFAULT: usize = 60;
pub(crate) const HISTORY_PAGE_MAX: usize = 200;

/// Clamp a requested history page size to `1..=`[`HISTORY_PAGE_MAX`].
pub(crate) fn history_page_limit(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(HISTORY_PAGE_DEFAULT)
        .clamp(1, HISTORY_PAGE_MAX)
}

/// Query parameters for `GET /<token>/api/history`.
#[derive(serde::Deserialize)]
struct HistoryParams {
    /// Return only rows with `seq <` this (omit for the newest page).
    before: Option<i64>,
    /// Page size (clamped — see [`history_page_limit`]).
    limit: Option<usize>,
    /// Opt in to tool rows (`?include_tools=1`). Omitted → the historical page. Kept as a raw
    /// string rather than `Option<bool>` because axum's query decoder rejects `=1` for a bool and
    /// a 400 here would break the very clients this stays compatible with — see
    /// [`history_include_tools`].
    include_tools: Option<String>,
}

/// Whether a `?include_tools=` value asks for tool rows. Accepts the usual truthy spellings
/// (`1`/`true`/`yes`/`on`, any case) and treats everything else — including an absent parameter —
/// as the default page, so a malformed value degrades to today's behaviour instead of erroring.
pub(crate) fn history_include_tools(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

async fn usage_page() -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        serde_json::json!({"week":{"sinceEpoch": jiff::Timestamp::now().as_second() - 604800,"combined":{"inputTokens":0,"outputTokens":0,"costUsd":0.0},"providers":[]},"session":null,"quota":[]}).to_string(),
    ).into_response()
}

/// transcript, newest first (see [`HistoryRow`]). The session id comes from the latest broadcast
/// snapshot (this server drives ONE session; the multi-session daemon is Phase 4). Serves `[]`
/// before the first broadcast or when no store seam was provided. The store read runs on the
/// blocking pool — rusqlite is synchronous and this is the async accept path.
///
/// `?include_tools=1` widens the page to persisted tool rows; without it the response is exactly
/// what pre-v9 clients (the bundled PWA included) have always received.
async fn history_page(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(params): axum::extract::Query<HistoryParams>,
) -> Response {
    let (before, limit) = (params.before, history_page_limit(params.limit));
    let include_tools = history_include_tools(params.include_tools.as_deref());
    let sid = state.snapshot_rx.borrow().snapshot.session_id.clone();
    let rows: Vec<HistoryRow> = match (state.history.clone(), sid.is_empty()) {
        (Some(provider), false) => {
            tokio::task::spawn_blocking(move || provider(&sid, before, limit, include_tools))
                .await
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            // Live data: a cached page would hide new turns (and the SW skips /api/ too).
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into()),
    )
        .into_response()
}

mod remote_upload;
pub(crate) use remote_upload::*;

/// Query parameters for the WS handshake: `rev` is the last snapshot revision the page saw
/// (v5 reconnect/replay). Absent / 0 / malformed → fresh connection (full snapshot flagged
/// `resync`).
#[derive(serde::Deserialize)]
struct WsParams {
    #[serde(default)]
    rev: u64,
}

async fn ws_handler(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(params): axum::extract::Query<WsParams>,
    ws: WebSocketUpgrade,
) -> Response {
    // The route is static (the token is baked into the registered path at `start` time and is also
    // held in `state`), so there's no path parameter to extract — taking `Path<String>` here would
    // find zero captures and 500. A wrong-token request never matches the registered route and
    // falls through to the 404 fallback instead.
    ws.on_upgrade(move |socket| ws_session(socket, state, params.rev))
}

/// One connected browser: forward snapshots out, parse inputs in. Runs until the browser
/// disconnects or the server stops (the watch channel closes → the forward loop exits).
///
/// `since` is the client's last-seen revision (v5): when the replay log can fill the gap, the
/// client receives exactly the frames it missed (none when already current) and then follows
/// live — no gap, no flicker. When it can't (fresh connect, evicted, foreign counter), it gets
/// ONE full snapshot flagged `resync: true` instead.
async fn ws_session(socket: WebSocket, state: Arc<ServerState>, since: u64) {
    pump_ws(
        socket,
        state.snapshot_rx.clone(),
        state.events.clone(),
        state.input_tx.clone(),
        since,
    )
    .await
}

const MAX_REPLAY_FRAMES: usize = 8;

enum Forwarded {
    Sent,
    Duplicate,
    Closed,
    Rejected(serde_json::Error),
}

#[derive(serde::Deserialize)]
struct ClientMsgIdProbe {
    client_msg_id: Option<String>,
}

/// Parse one inbound frame and hand it to the render loop. A `prompt`/`queue` carrying a `client_msg_id`
/// already seen on this session is a client retry after a lost acknowledgement: it is dropped so
/// the prompt is queued exactly once. The field is optional; frames without it behave as before.
async fn forward_remote_input(
    events: &Mutex<EventLog>,
    input_tx: &mpsc::Sender<RemoteInput>,
    text: &str,
) -> Forwarded {
    let input = match serde_json::from_str::<RemoteInput>(text) {
        Ok(input) => input,
        Err(error) => return Forwarded::Rejected(error),
    };
    if matches!(
        input,
        RemoteInput::Prompt { .. } | RemoteInput::Queue { .. }
    ) {
        let id = serde_json::from_str::<ClientMsgIdProbe>(text)
            .ok()
            .and_then(|probe| probe.client_msg_id)
            .filter(|id| !id.is_empty() && id.len() <= 128);
        if let Some(id) = id {
            if !lock_event_log(events).first_sighting(&id) {
                return Forwarded::Duplicate;
            }
        }
    }
    match input_tx.send(input).await {
        Ok(()) => Forwarded::Sent,
        Err(_) => Forwarded::Closed,
    }
}

/// The transport-independent body of one connected WebSocket client: replay-from-rev (or a
/// full `resync` snapshot), then live-follow the watch channel out and parse [`RemoteInput`]s
/// in. Shared verbatim between the in-chat single-session server ([`ws_session`]) and the
/// `forge serve` daemon's per-session WS route — the two differ only in WHERE the channels
/// come from (a single server state vs. a session registry lookup).
pub(crate) async fn pump_ws(
    socket: WebSocket,
    snapshot_rx: watch::Receiver<Arc<SnapshotFrame>>,
    events: Arc<std::sync::Mutex<EventLog>>,
    input_tx: mpsc::Sender<RemoteInput>,
    since: u64,
) {
    pump_ws_draining(
        socket,
        snapshot_rx,
        events,
        input_tx,
        since,
        None,
        None,
        WsLiveness::DEFAULT,
    )
    .await;
}

/// The close frame a daemon sends when it is about to restart: code 1001 ("going away") with a
/// reason clients show as "host restarting" rather than treating the drop as an outage.
pub(crate) fn host_restarting_close() -> Message {
    Message::Close(Some(axum::extract::ws::CloseFrame {
        code: 1001,
        reason: "host restarting".into(),
    }))
}

/// Resolves when the daemon announces it is going away (or its sender is gone).
pub(crate) async fn wait_going_away(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|gone| *gone).await;
}

/// Resolves when `going_away` flips to `true`; never resolves without one.
async fn host_going_away(going_away: &mut Option<watch::Receiver<bool>>) {
    match going_away {
        Some(rx) => {
            if rx.wait_for(|gone| *gone).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// How a socket tells a vanished client from a quiet one. Phones leave networks without a FIN,
/// so the kernel keeps the connection (and the "a client is attached" state that suppresses
/// pushes) for ~15 minutes; the server pings, and any frame from the client counts as alive.
#[derive(Clone, Copy)]
pub(crate) struct WsLiveness {
    pub(crate) ping_every: std::time::Duration,
    pub(crate) idle: std::time::Duration,
}

impl WsLiveness {
    pub(crate) const DEFAULT: Self = Self {
        ping_every: std::time::Duration::from_secs(20),
        idle: std::time::Duration::from_secs(60),
    };
}

/// [`pump_ws`] that also announces a daemon shutdown to the client with a 1001 close frame.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn pump_ws_draining(
    socket: WebSocket,
    snapshot_rx: watch::Receiver<Arc<SnapshotFrame>>,
    events: Arc<std::sync::Mutex<EventLog>>,
    input_tx: mpsc::Sender<RemoteInput>,
    since: u64,
    mut going_away: Option<watch::Receiver<bool>>,
    gate: Option<crate::serve_access::InputGate>,
    liveness: WsLiveness,
) {
    use futures::stream::StreamExt;
    use futures::SinkExt;

    let (mut tx, mut rx) = socket.split();
    // Clone the receiver BEFORE reading the replay log: a frame broadcast between the two is
    // then guaranteed to be seen (in the log, in the watch, or both — the page dedupes on
    // revision), so a reconnect can never observe a gap.
    let mut snap = snapshot_rx;

    let replay = if since == 0 {
        None
    } else {
        // Every frame is a complete snapshot, so a long replay only re-sends superseded state:
        // a phone back from a busy stretch got ~500 frames (3.2 MB) through the relay before it
        // reached the present. Past a short gap, the current snapshot as a resync says the same.
        lock_event_log(&events)
            .replay_after(since)
            .filter(|missed| missed.len() <= MAX_REPLAY_FRAMES)
    };
    let last_sent = match replay {
        Some(missed) => {
            let mut last_sent = since;
            for frame in &missed {
                if tx
                    .send(Message::Text(frame.text(false).to_string().into()))
                    .await
                    .is_err()
                {
                    return;
                }
                last_sent = frame.snapshot.revision;
            }
            // A cloned receiver has NOT seen the value currently in the watch, so the forward
            // loop below would immediately re-deliver it — a duplicate of the replay's last
            // frame. Mark it seen here, and send it ourselves only when the replay didn't
            // already cover it (it was broadcast between the ring read and now).
            let current = snap.borrow_and_update().clone();
            if current.snapshot.revision > last_sent {
                let resync = current.snapshot.revision > last_sent.saturating_add(1);
                if tx
                    .send(Message::Text(current.text(resync).to_string().into()))
                    .await
                    .is_err()
                {
                    return;
                }
                last_sent = current.snapshot.revision;
            }
            last_sent
        }
        None => {
            // Send the current snapshot immediately so the page isn't blank until the next
            // change, flagged as a resync (its revision doesn't extend the client's stream).
            // `borrow_and_update` (not `borrow`): mark it seen so the forward loop doesn't
            // deliver the same frame again right away.
            let current = snap.borrow_and_update().clone();
            // A client that arrived with a revision, and could not be caught up from the log, is
            // told how much it missed; a fresh connection (`since == 0`) missed nothing.
            let text = match current.snapshot.revision.checked_sub(since) {
                Some(missed) if since > 0 && missed > 0 => current.text_with_gap(missed),
                _ => current.text(true),
            };
            if tx
                .send(Message::Text(text.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
            current.snapshot.revision
        }
    };

    let (note_tx, mut note_rx) = mpsc::unbounded_channel::<String>();
    let mut forward = tokio::spawn(async move {
        let mut keepalive = tokio::time::interval(liveness.ping_every);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_sent = last_sent;
        loop {
            tokio::select! {
                changed = snap.changed() => {
                    if changed.is_err() {
                        // The driver ended. If the daemon announced it is going away first, say so.
                        if going_away.as_ref().is_some_and(|rx| *rx.borrow()) {
                            let _ = tx.send(host_restarting_close()).await;
                        }
                        break;
                    }
                    // `watch` coalesces: if multiple broadcasts landed between ticks, this
                    // receiver only exposes the newest revision. Flag a non-contiguous jump
                    // as a full resync so the client doesn't treat it as a gap in the stream.
                    let frame = snap.borrow().clone();
                    let resync = frame.snapshot.revision > last_sent.saturating_add(1);
                    last_sent = frame.snapshot.revision;
                    if tx.send(Message::Text(frame.text(resync).to_string().into())).await.is_err() {
                        break;
                    }
                }
                _ = keepalive.tick() => {
                    if tx.send(Message::Text(r#"{"keepalive":true}"#.into())).await.is_err() {
                        break;
                    }
                    if tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                _ = host_going_away(&mut going_away) => {
                    let _ = tx.send(host_restarting_close()).await;
                    break;
                }
                Some(reason) = note_rx.recv() => {
                    // Carries `keepalive` so every existing client skips it as a control frame;
                    // newer clients can surface `input_error`.
                    let frame = serde_json::json!({ "keepalive": true, "input_error": reason });
                    if tx.send(Message::Text(frame.to_string().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Receive inputs from the browser; forward each to the render loop's channel.
    let dedupe_events = events.clone();
    let mut receive = tokio::spawn(async move {
        while let Ok(Some(Ok(msg))) = tokio::time::timeout(liveness.idle, rx.next()).await {
            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => match String::from_utf8(b.to_vec()) {
                    Ok(s) => s,
                    Err(_) => continue,
                },
                Message::Close(_) => break,
                // Ping/Pong are handled by axum automatically; ignore Binary-as-ping noise.
                _ => continue,
            };
            // Drop oversized frames: a remote input is a short prompt/answer, never a megabyte.
            // Caps memory + parse work from a hostile or buggy client on a public tunnel.
            if text.len() > MAX_INPUT_BYTES {
                continue;
            }
            if let Some(reason) = gate.as_ref().and_then(|g| g.check(&text)) {
                let _ = note_tx.send(reason);
                continue;
            }
            match forward_remote_input(&dedupe_events, &input_tx, &text).await {
                Forwarded::Sent | Forwarded::Duplicate => {}
                Forwarded::Closed => break, // render loop dropped the receiver (remote turned off)
                Forwarded::Rejected(error) => {
                    let _ = note_tx.send(format!("input ignored: {error}"));
                }
            }
        }
    });

    let _abort =
        crate::serve_access::AbortOnDrop(vec![forward.abort_handle(), receive.abort_handle()]);
    // When either half ends, drop the other.
    tokio::select! {
        _ = &mut forward => { receive.abort(); }
        _ = &mut receive => { forward.abort(); }
    }
}

/// Render the connect URL as a scannable QR code into plain-text TUI scrollback lines. Returns
/// `None` when the encoder fails (we then just print the URL). Uses half-block glyphs so it reads
/// at a normal terminal cell aspect ratio.
pub fn qr_lines(url: &str) -> Option<Vec<String>> {
    qr_lines_captioned(url, "  scan to connect:")
}

/// `qr_lines` with the caller's own caption, for codes that are not a connect URL.
pub fn qr_lines_captioned(payload: &str, caption: &str) -> Option<Vec<String>> {
    let code = qrcode::QrCode::new(payload.as_bytes()).ok()?;
    let width = code.width();
    let mut out: Vec<String> = Vec::with_capacity(width.div_ceil(2) + 2);
    out.push(caption.to_string());
    for y in (0..width).step_by(2) {
        let mut row = String::from("  ");
        for x in 0..width {
            let top = code[(x, y)] == qrcode::Color::Light;
            let bottom = if y + 1 < width {
                code[(x, y + 1)] == qrcode::Color::Light
            } else {
                true
            };
            // Light = background. Combine two vertical modules into one cell:
            // both dark → '█', top dark only → '▀', bottom dark only → '▄', both light → ' '.
            row.push(if top {
                if bottom {
                    ' '
                } else {
                    '▄'
                }
            } else if bottom {
                '▀'
            } else {
                '█'
            });
        }
        out.push(row);
    }
    Some(out)
}

/// The control page shell (HTML). Split into `remote_assets/` files (page/script/styles/SW)
/// served as separate token-scoped routes so the CSP carries no 'unsafe-inline'. `__BASE__` is
/// injected at serve time. The page renders the generic `overlay` projection (tappable rows,
/// filter box, free-text box, text body) and sends `RemoteInput` JSON back over the WS.
pub(crate) const CONTROL_PAGE: &str = include_str!("remote_assets/page.html");

/// The page's JavaScript (see [`CONTROL_PAGE`]) — `__BASE__` injected at serve time.
pub(crate) const APP_JS: &str = include_str!("remote_assets/app.js");

/// The page's stylesheet (static).
pub(crate) const STYLES_CSS: &str = include_str!("remote_assets/styles.css");

/// The token-scoped PWA service worker. Its presence + a `fetch` handler is what makes the control
/// page installable to a phone home screen; it caches non-navigation assets (network-first) so a
/// reconnect is instant. Live state flows over the WebSocket, never `fetch`.
///
/// Navigations are special-cased: when the server is gone (each session gets a fresh port +
/// token, so an installed home-screen app outlives its session), serving the *cached* shell
/// showed a live-looking page stuck on "reconnecting…" forever. Instead the SW answers a failed
/// navigation with an explicit "session ended — reopen /remote from the TUI" page. A stable
/// origin that makes the install permanent is the Phase-4 daemon's job.
pub(crate) const SERVICE_WORKER: &str = include_str!("remote_assets/sw.js");

/// The app icon (inline SVG — no binary asset to serve). A hammer mark on the brand background;
/// `sizes:"any"` in the manifest lets the single SVG satisfy every install target.
pub(crate) const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" rx="5" fill="#16161c"/><g fill="none" stroke="#ff913c" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="m15 12-8.5 8.5c-.83.83-2.17.83-3 0a2.12 2.12 0 0 1 0-3L12 9"/><path d="M17.64 15 22 10.64"/><path d="m20.91 11.7-1.25-1.25c-.6-.6-.93-1.4-.93-2.25v-.86L16.01 4.6a5.56 5.56 0 0 0-3.94-1.64H9l.92.82A6.18 6.18 0 0 1 12 8.4v1.56l2 2h2.47l2.26 1.91"/></g></svg>"##;

/// Build the PWA manifest JSON for a token base path (e.g. `/<token>`). `start_url`/`scope` use
/// the slashed form so the installed app launches inside the service-worker scope and runs
/// standalone (no browser chrome) straight into this session's control page.
pub(crate) fn manifest_json(base: &str) -> String {
    format!(
        r##"{{"name":"Forge remote control","short_name":"Forge","description":"Drive a Forge coding session from anywhere.","start_url":"{base}/","scope":"{base}/","display":"standalone","background_color":"#16161c","theme_color":"#16161c","orientation":"any","icons":[{{"src":"{base}/icon.svg","sizes":"any","type":"image/svg+xml","purpose":"any"}},{{"src":"{base}/icon.svg","sizes":"any","type":"image/svg+xml","purpose":"maskable"}}]}}"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_base_is_an_optional_additive_wire_field() {
        let plain = serde_json::to_value(Snapshot::default()).unwrap();
        assert!(plain.get("worktree_base").is_none());
        let based = Snapshot {
            worktree_base: Some("based on origin/main @1a2b3c4 (local main was 3 behind)".into()),
            ..Snapshot::default()
        };
        let wire = serde_json::to_value(based).unwrap();
        assert_eq!(
            wire["worktree_base"],
            "based on origin/main @1a2b3c4 (local main was 3 behind)"
        );
    }

    #[test]
    fn live_tail_is_an_optional_additive_wire_field() {
        let idle = serde_json::to_value(Snapshot::default()).unwrap();
        assert!(
            idle.get("live_tail").is_none(),
            "absent when nothing reports"
        );
        let running = Snapshot {
            live_tail: Some(SnapLiveTail {
                tool: "shell".into(),
                lines: vec!["line 1".into()],
                elapsed_ms: 1200,
            }),
            ..Snapshot::default()
        };
        let wire = serde_json::to_value(&running).unwrap();
        assert_eq!(wire["live_tail"]["lines"][0], "line 1");
        assert_eq!(wire["live_tail"]["elapsed_ms"], 1200);
    }

    #[test]
    fn stream_pacer_holds_only_token_frames_inside_the_interval() {
        let sent = Snapshot {
            busy: true,
            streaming: "Hel".into(),
            revision: 4,
            ..Snapshot::default()
        };
        let mut pacer = StreamPacer::default();
        let token = Snapshot {
            streaming: "Hello".into(),
            ..sent.clone()
        };
        assert!(!pacer.hold(Some(&sent), &token), "nothing sent yet: send");
        pacer.sent();
        assert!(
            pacer.hold(Some(&sent), &token),
            "a token right after a frame waits"
        );
        let prompt = Snapshot {
            permission_prompt: Some("run make?".into()),
            ..token.clone()
        };
        assert!(
            !pacer.hold(Some(&sent), &prompt),
            "a real change never waits"
        );
        let finished = Snapshot {
            busy: false,
            ..token.clone()
        };
        assert!(
            !pacer.hold(Some(&sent), &finished),
            "the turn ending never waits"
        );
        pacer.last_sent = Some(std::time::Instant::now() - STREAM_FRAME_INTERVAL);
        assert!(
            !pacer.hold(Some(&sent), &token),
            "after the interval the text goes out"
        );
    }

    #[test]
    fn snapshot_serializes_to_json_with_all_fields() {
        let s = Snapshot {
            session_id: "abc12345".into(),
            title: "fix the parser".into(),
            cwd: "/home/u/proj".into(),
            worktree: Some("/home/u/proj/.forge/worktrees/abc12345".into()),
            exposure: "LAN".into(),
            busy: true,
            temper: "Ask".into(),
            effort: "whitehot".into(),
            tier: Some("complex".into()),
            model: "groq::llama-3.3-70b".into(),
            cost_usd: 0.0123,
            context_tokens: 18_200,
            context_limit: Some(200_000),
            streaming: "thinking…".into(),
            transcript: vec!["you: hi".into(), "forge: hello".into()],
            transcript_rows: vec![
                SnapTranscriptRow {
                    kind: "user".into(),
                    text: "you: hi".into(),
                    tool: None,
                    meta: None,
                },
                SnapTranscriptRow {
                    kind: "assistant".into(),
                    text: "forge: hello".into(),
                    tool: None,
                    meta: None,
                },
            ],
            tasks: vec![SnapTask {
                title: "build it".into(),
                status: "in_progress".into(),
                assignee: None,
            }],
            subagents: vec![SnapSubagent {
                id: "a-1".into(),
                agent: "general".into(),
                task: "scan".into(),
                model: Some("haiku".into()),
                phase: Some("Audit".into()),
                last: "reading…".into(),
                done: false,
                ok: true,
                cost: 0.001,
                permission_prompt: None,
                session_id: None,
            }],
            queued: vec!["next thing".into()],
            permission_prompt: Some("allow write_file".into()),
            question: None,
            question_options: vec![SnapOption {
                label: "Yes".into(),
                description: "do it".into(),
            }],
            question_allow_other: true,
            question_form: None,
            question_index: 0,
            overlay: Some(SnapOverlay {
                kind: "picker:model_pin".into(),
                title: "⊕ pin model".into(),
                rows: vec![SnapRow {
                    id: "groq::llama-3.3-70b".into(),
                    label: "llama-3.3-70b".into(),
                    detail: "free · 128k ctx".into(),
                    selected: true,
                    group: None,
                }],
                selected: 0,
                filter: Some("lla".into()),
                free_text: false,
                body: None,
            }),
            diff: Some(SnapDiff {
                pending: true,
                files: vec![SnapDiffFile {
                    path: "src/a.rs".into(),
                    kind: "modified".into(),
                    binary: false,
                    adds: 3,
                    dels: 1,
                    hunks: vec![SnapDiffHunk {
                        header: "@@ -1,2 +1,4 @@".into(),
                        lines: vec![" ctx".into(), "-old".into(), "+new".into()],
                    }],
                    skipped_lines: 12,
                }],
                skipped_files: 2,
            }),
            plan: Some(SnapPlan {
                title: "Ship it".into(),
                steps: vec![SnapPlanStep {
                    title: "step 1".into(),
                    detail: "do the thing".into(),
                    status: "in_progress".into(),
                }],
                notes: Some("risky".into()),
            }),
            copy_text: Some("fn main() {}".into()),
            suggested_prompt: Some("add a test for this".into()),
            prompt_seq: 7,
            notes: vec!["⚠ /remote can only be toggled from the TUI".into()],
            revision: 42,
            ..Default::default()
        };
        // Snapshot is server→client (serialize only); confirm the wire shape carries every field
        // the control page's JS reads, so a schema drift is caught here rather than at runtime.
        let json = serde_json::to_string(&s).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["protocol"], PROTOCOL_VERSION);
        assert_eq!(v["session_id"], "abc12345");
        // v6: title + worktree ride in every frame (the daemon page header + session list).
        assert_eq!(v["title"], "fix the parser");
        assert_eq!(v["cwd"], "/home/u/proj");
        assert_eq!(v["worktree"], "/home/u/proj/.forge/worktrees/abc12345");
        assert_eq!(v["exposure"], "LAN");
        assert_eq!(v["busy"], true);
        assert_eq!(v["effort"], "whitehot");
        assert_eq!(v["tier"], "complex");
        assert_eq!(v["model"], "groq::llama-3.3-70b");
        assert_eq!(v["cost_usd"], 0.0123);
        assert_eq!(v["context_tokens"], 18200);
        assert_eq!(v["context_limit"], 200000);
        assert_eq!(v["transcript"][0], "you: hi");
        assert_eq!(v["tasks"][0]["title"], "build it");
        assert_eq!(v["tasks"][0]["status"], "in_progress");
        assert_eq!(v["subagents"][0]["agent"], "general");
        assert_eq!(v["subagents"][0]["done"], false);
        assert_eq!(v["queued"][0], "next thing");
        assert_eq!(v["permission_prompt"], "allow write_file");
        assert_eq!(v["question"], serde_json::Value::Null);
        assert_eq!(v["question_options"][0]["label"], "Yes");
        assert_eq!(v["question_allow_other"], true);
        // v4: the generic overlay projection + the /copy payload ride in the snapshot.
        assert_eq!(v["overlay"]["kind"], "picker:model_pin");
        assert_eq!(v["overlay"]["title"], "⊕ pin model");
        assert_eq!(v["overlay"]["rows"][0]["id"], "groq::llama-3.3-70b");
        assert_eq!(v["overlay"]["rows"][0]["label"], "llama-3.3-70b");
        assert_eq!(v["overlay"]["rows"][0]["detail"], "free · 128k ctx");
        assert_eq!(v["overlay"]["rows"][0]["selected"], true);
        assert_eq!(v["overlay"]["rows"][0]["group"], serde_json::Value::Null);
        assert_eq!(v["overlay"]["selected"], 0);
        assert_eq!(v["overlay"]["filter"], "lla");
        assert_eq!(v["overlay"]["free_text"], false);
        assert_eq!(v["overlay"]["body"], serde_json::Value::Null);
        // v7: the structured diff card + the plan card ride in the snapshot.
        assert_eq!(v["diff"]["pending"], true);
        assert_eq!(v["diff"]["files"][0]["path"], "src/a.rs");
        assert_eq!(v["diff"]["files"][0]["kind"], "modified");
        assert_eq!(v["diff"]["files"][0]["binary"], false);
        assert_eq!(v["diff"]["files"][0]["adds"], 3);
        assert_eq!(v["diff"]["files"][0]["dels"], 1);
        assert_eq!(
            v["diff"]["files"][0]["hunks"][0]["header"],
            "@@ -1,2 +1,4 @@"
        );
        assert_eq!(v["diff"]["files"][0]["hunks"][0]["lines"][2], "+new");
        assert_eq!(v["diff"]["files"][0]["skipped_lines"], 12);
        assert_eq!(v["diff"]["skipped_files"], 2);
        assert_eq!(v["plan"]["title"], "Ship it");
        assert_eq!(v["plan"]["steps"][0]["title"], "step 1");
        assert_eq!(v["plan"]["steps"][0]["detail"], "do the thing");
        assert_eq!(v["plan"]["notes"], "risky");
        assert_eq!(v["copy_text"], "fn main() {}");
        // v8: the next-prompt suggestion rides in the snapshot for the page's composer placeholder.
        assert_eq!(v["suggested_prompt"], "add a test for this");
        // v9: the tagged transcript rides ALONGSIDE the flat one (same lines, same order), and
        // the reserved per-row fields serialize as explicit nulls rather than vanishing — a
        // client can tell "no owner" from "field not in this build".
        assert_eq!(v["transcript_rows"][0]["kind"], "user");
        assert_eq!(v["transcript_rows"][0]["text"], v["transcript"][0]);
        assert_eq!(v["transcript_rows"][1]["kind"], "assistant");
        assert_eq!(v["transcript_rows"][0]["tool"], serde_json::Value::Null);
        assert_eq!(v["tasks"][0]["assignee"], serde_json::Value::Null);
        assert_eq!(
            v["subagents"][0]["permission_prompt"],
            serde_json::Value::Null
        );
        assert_eq!(v["plan"]["steps"][0]["status"], "in_progress");
        assert_eq!(v["prompt_seq"], 7);
        assert_eq!(v["notes"][0], "⚠ /remote can only be toggled from the TUI");
        assert_eq!(v["revision"], 42);
        // v5: the resync flag rides in every frame (false on the live stream, true on the one
        // full snapshot a gapped reconnect gets).
        assert_eq!(v["resync"], false);
        assert_eq!(v["closed"], false);

        let resynced = Snapshot {
            resync: true,
            ..Default::default()
        };
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&resynced).unwrap()).unwrap();
        assert_eq!(v["resync"], true);
    }

    /// The forward loop must set `resync: true` when the watch coalesces a non-contiguous
    /// revision jump. Without this, tokio watch coalescing (rev N → N+k) sends a single frame
    /// with revision N+k and resync=false; a client tracking contiguous revisions treats this
    /// as a gap and closes the WebSocket, forcing a full reconnect.
    #[tokio::test]
    async fn forward_loop_flags_coalesced_revision_jump_as_resync() {
        use tokio::sync::watch;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Message>(8);

        let (snap_tx, mut snap_rx) = watch::channel(Snapshot {
            session_id: "test".into(),
            revision: 1,
            ..Default::default()
        });

        // Spawn the forward loop (copy of the real logic).
        let forward = tokio::spawn(async move {
            let mut last_sent: u64 = 0;
            loop {
                tokio::select! {
                    changed = snap_rx.changed() => {
                        if changed.is_err() { break; }
                        let mut frame = snap_rx.borrow().clone();
                        frame.resync = frame.revision > last_sent.saturating_add(1);
                        let json = serde_json::to_string(&frame).unwrap_or_else(|_| "{}".into());
                        last_sent = frame.revision;
                        if tx.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        // Advance the watch through a coalesced jump (simulates rapid state changes).
        snap_tx.send_modify(|s| {
            s.revision = 2;
        });
        snap_tx.send_modify(|s| {
            s.revision = 3;
        });
        snap_tx.send_modify(|s| {
            s.revision = 4;
        });

        // Collect all frames available without waiting for the forward loop's sender to drop.
        let mut frames: Vec<serde_json::Value> = Vec::new();
        while let Ok(Some(msg)) =
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
        {
            if let Message::Text(t) = msg {
                if let Ok(v) = serde_json::from_str(&t) {
                    frames.push(v);
                }
            }
        }
        forward.abort();

        // The loop must have sent at least one frame.
        assert!(!frames.is_empty(), "forward loop sent no frames");
        // The last frame must have revision 4.
        let last = frames.last().unwrap();
        assert_eq!(last["revision"], 4, "last frame has correct revision");
        // The coalesced jump from 1→4 must be flagged as resync (not a false gap).
        assert_eq!(
            last["resync"], true,
            "coalesced jump (1→4) must be flagged resync, not a gap"
        );
        // Contiguous frames (if any) must NOT be flagged resync.
        for f in &frames[..frames.len().saturating_sub(1)] {
            if f["revision"].as_u64() == Some(2) || f["revision"].as_u64() == Some(3) {
                assert_eq!(f["resync"], false, "contiguous frame must not be resync");
            }
        }
    }

    #[test]
    fn history_row_flattens_its_stats_and_omits_the_unknown_ones() {
        let row = HistoryRow {
            seq: 3,
            role: "tool".into(),
            content: "{}".into(),
            model: None,
            created_at: 1,
            visibility: "llm".into(),
            kind: "tool".into(),
            elapsed_ms: None,
            tool: Some("edit_file".into()),
            tool_phase: Some("call".into()),
            stats: forge_store::RowStats {
                adds: Some(4),
                dels: Some(1),
                ..Default::default()
            },
        };
        let v: serde_json::Value = serde_json::to_value(&row).unwrap();
        assert_eq!((v["adds"].as_u64(), v["dels"].as_u64()), (Some(4), Some(1)));
        assert!(
            v.get("cost_usd").is_none() && v.get("input_tokens").is_none(),
            "{v}"
        );
    }

    #[test]
    fn history_row_serializes_the_wire_shape() {
        let row = HistoryRow {
            seq: 12,
            role: "assistant".into(),
            content: "```rust\nfn main() {}\n```".into(),
            model: Some("groq::llama-3.3-70b".into()),
            created_at: 1_770_000_000,
            visibility: "llm".into(),
            kind: "assistant".into(),
            elapsed_ms: Some(4_500),
            tool: None,
            tool_phase: None,
            stats: forge_store::RowStats::default(),
        };
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
        assert_eq!(v["seq"], 12);
        assert_eq!(v["role"], "assistant");
        assert_eq!(v["content"], "```rust\nfn main() {}\n```");
        assert_eq!(v["model"], "groq::llama-3.3-70b");
        assert_eq!(v["created_at"], 1_770_000_000_i64);
        assert_eq!(v["visibility"], "llm");
        // v9: the replay fields — a kind in the transcript vocabulary and a scrubber offset.
        assert_eq!(v["kind"], "assistant");
        assert_eq!(v["elapsed_ms"], 4_500_i64);
        assert_eq!(v["tool"], serde_json::Value::Null, "no tool on prose rows");
        // A default-page row must serialize EXACTLY the keys it always did: the bundled PWA and
        // every shipped client read this shape, and `tool_phase` is meaningless without tools.
        assert_eq!(
            v.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec![
                "content",
                "created_at",
                "elapsed_ms",
                "kind",
                "model",
                "role",
                "seq",
                "tool",
                "visibility"
            ],
            "no `tool_phase` on a page that has no tool rows to phase"
        );

        // A tool row (only ever served with `?include_tools=1`) carries its name in the same
        // field the live `transcript_rows` use, so one renderer handles both.
        let tool_row = HistoryRow {
            seq: 13,
            role: "tool".into(),
            content: "ok".into(),
            model: None,
            created_at: 1_770_000_001,
            visibility: "llm".into(),
            kind: "tool".into(),
            elapsed_ms: Some(5_500),
            tool: Some("read_file".into()),
            tool_phase: Some("result".into()),
            stats: forge_store::RowStats::default(),
        };
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&tool_row).unwrap()).unwrap();
        assert_eq!(v["kind"], "tool");
        assert_eq!(v["tool"], "read_file");
        assert_eq!(v["tool_phase"], "result");
    }

    #[test]
    fn history_tool_rows_are_opt_in_and_never_the_default() {
        // The whole point of the flag: absent (or junk) means exactly the pre-v9 page, so the
        // bundled PWA and every existing client keep seeing user/assistant rows only.
        assert!(!history_include_tools(None));
        assert!(!history_include_tools(Some("")));
        assert!(!history_include_tools(Some("0")));
        assert!(!history_include_tools(Some("false")));
        assert!(!history_include_tools(Some("banana")));
        // The truthy spellings a client might reasonably send.
        assert!(history_include_tools(Some("1")));
        assert!(history_include_tools(Some("true")));
        assert!(history_include_tools(Some("TRUE")));
        assert!(history_include_tools(Some(" yes ")));
        assert!(history_include_tools(Some("on")));
    }

    /// A snapshot whose only distinguishing field is its revision, for event-log tests.
    fn rev_snap(rev: u64) -> Snapshot {
        Snapshot {
            revision: rev,
            ..Default::default()
        }
    }

    #[test]
    fn event_log_replays_exactly_the_frames_after_rev() {
        let mut log = EventLog::new(EVENT_LOG_CAP);
        for rev in 1..=10 {
            log.push(rev, Arc::new(SnapshotFrame::new(rev_snap(rev))));
        }
        // Everything after rev 6 — exactly 7, 8, 9, 10, oldest first.
        let missed = log.replay_after(6).expect("gap is fillable");
        assert_eq!(
            missed
                .iter()
                .map(|s| s.snapshot.revision)
                .collect::<Vec<_>>(),
            vec![7, 8, 9, 10]
        );
        // Already current → an empty replay (NOT a resync): the client missed nothing.
        assert_eq!(log.replay_after(10).expect("current is fillable").len(), 0);
        // The boundary: rev = front-1 still replays the entire retained log.
        assert_eq!(log.replay_after(0).expect("full log").len(), 10);
    }

    #[test]
    fn poisoned_event_log_mutex_still_replays_history() {
        let events = Arc::new(Mutex::new(EventLog::new(EVENT_LOG_CAP)));
        lock_event_log(&events).push(1, Arc::new(SnapshotFrame::new(rev_snap(1))));
        let poisoned = Arc::clone(&events);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().unwrap();
            panic!("poison the replay lock");
        })
        .join();

        let replay = lock_event_log(&events)
            .replay_after(0)
            .expect("poison recovery must preserve the event log");
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].snapshot.revision, 1);
    }

    #[test]
    fn event_log_eviction_and_unknown_revs_force_resync() {
        let mut log = EventLog::new(4);
        for rev in 1..=10 {
            log.push(rev, Arc::new(SnapshotFrame::new(rev_snap(rev))));
        }
        // Ring holds 7..=10 now; a client at rev 2 needs 3..=10 — 3..=6 are gone: resync.
        assert!(log.replay_after(2).is_none(), "evicted gap must resync");
        assert!(
            log.replay_after(5).is_none(),
            "first needed frame (6) evicted"
        );
        // rev 6 needs 7..=10 — all retained.
        assert_eq!(log.replay_after(6).unwrap().len(), 4);
        // A future/foreign rev (e.g. from a previous server on the same page) must resync,
        // never silently pretend the client is current.
        assert!(log.replay_after(11).is_none(), "future rev must resync");
        assert!(
            log.replay_after(u64::MAX).is_none(),
            "a maximal foreign rev must resync without overflowing"
        );
        // An empty log can't fill anything.
        assert!(EventLog::new(4).replay_after(1).is_none());
    }

    #[test]
    fn event_log_is_bounded_by_its_cap() {
        let mut log = EventLog::new(8);
        for rev in 1..=10_000 {
            log.push(rev, Arc::new(SnapshotFrame::new(rev_snap(rev))));
            assert!(log.len() <= 8, "ring must never exceed its cap");
        }
        assert_eq!(log.len(), 8);
        assert_eq!(
            log.replay_after(9_992).unwrap().len(),
            8,
            "the newest cap-many frames are retained"
        );
    }

    #[test]
    fn history_page_limit_is_clamped() {
        assert_eq!(history_page_limit(None), HISTORY_PAGE_DEFAULT);
        assert_eq!(history_page_limit(Some(10)), 10);
        assert_eq!(history_page_limit(Some(0)), 1, "zero would loop forever");
        assert_eq!(
            history_page_limit(Some(1_000_000)),
            HISTORY_PAGE_MAX,
            "a hostile limit can't dump the whole table"
        );
    }

    #[test]
    fn remote_inputs_deserialize_tagged_variants() {
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"prompt","text":"fix it"}"#).unwrap(),
            RemoteInput::Prompt {
                text: "fix it".into(),
                attachments: None,
            }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"allow","yes":true,"seq":3}"#).unwrap(),
            RemoteInput::Allow {
                yes: true,
                seq: 3,
                note: None,
                scope: None
            }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"answer","text":"2","seq":9}"#).unwrap(),
            RemoteInput::Answer {
                text: "2".into(),
                seq: 9
            }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"interrupt"}"#).unwrap(),
            RemoteInput::Interrupt
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"dequeue","index":1,"text":"hi"}"#)
                .unwrap(),
            RemoteInput::Dequeue {
                index: 1,
                text: "hi".into()
            }
        );
    }

    #[test]
    fn v4_key_and_overlay_inputs_deserialize() {
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"key","key":"Up"}"#).unwrap(),
            RemoteInput::Key { key: "Up".into() }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"overlay_select","id":"mesh"}"#)
                .unwrap(),
            RemoteInput::OverlaySelect { id: "mesh".into() }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"overlay_nav","delta":-3}"#).unwrap(),
            RemoteInput::OverlayNav { delta: -3 }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"overlay_filter","text":"llam"}"#)
                .unwrap(),
            RemoteInput::OverlayFilter {
                text: "llam".into()
            }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"overlay_cancel"}"#).unwrap(),
            RemoteInput::OverlayCancel
        );
    }

    #[test]
    fn named_keys_map_to_tui_keys() {
        use forge_tui::KeyKind as K;
        // The full v4 named-key table — each name is part of the wire protocol.
        for (name, want) in [
            ("Up", K::Up),
            ("Down", K::Down),
            ("Enter", K::Enter),
            ("Esc", K::Esc),
            ("Tab", K::Tab),
            ("BTab", K::CycleTemper), // SHIFT+TAB = the temper cycler
            ("PageUp", K::PageUp),
            ("PageDown", K::PageDown),
            ("Home", K::Home),
            ("End", K::End),
            ("Backspace", K::Backspace),
            ("Char:x", K::Char('x')),
            ("Char:/", K::Char('/')),
            ("Char:é", K::Char('é')),
        ] {
            assert_eq!(named_key(name), Some(want), "named key {name}");
        }
        // Unknown names / malformed chars are dropped, never guessed.
        assert_eq!(named_key("Delete"), None);
        assert_eq!(named_key("Char:"), None);
        assert_eq!(named_key("Char:ab"), None, "exactly one char");
        assert_eq!(named_key(""), None);
    }

    #[tokio::test]
    async fn retried_prompt_with_same_client_msg_id_is_queued_once() {
        let events = Mutex::new(EventLog::new(8));
        let (tx, mut rx) = mpsc::channel::<RemoteInput>(8);
        let frame = r#"{"kind":"prompt","text":"ship it","client_msg_id":"m-1"}"#;
        assert!(matches!(
            forward_remote_input(&events, &tx, frame).await,
            Forwarded::Sent
        ));
        assert!(matches!(
            forward_remote_input(&events, &tx, frame).await,
            Forwarded::Duplicate
        ));
        let other = r#"{"kind":"prompt","text":"ship it","client_msg_id":"m-2"}"#;
        assert!(matches!(
            forward_remote_input(&events, &tx, other).await,
            Forwarded::Sent
        ));
        let bare = r#"{"kind":"prompt","text":"ship it"}"#;
        for _ in 0..2 {
            assert!(matches!(
                forward_remote_input(&events, &tx, bare).await,
                Forwarded::Sent
            ));
        }
        drop(tx);
        let mut queued = 0;
        while rx.recv().await.is_some() {
            queued += 1;
        }
        assert_eq!(queued, 4, "m-1 once, m-2 once, two id-less prompts");
    }

    #[test]
    fn prompt_input_with_attachments_deserializes() {
        assert_eq!(
            serde_json::from_str::<RemoteInput>(
                r#"{"kind":"prompt","text":"look at this","attachments":[{"path":"/tmp/x/.forge/uploads/s1/1-shot.png","image":true},{"path":"/tmp/x/.forge/uploads/s1/2-notes.txt","image":false}]}"#
            )
            .unwrap(),
            RemoteInput::Prompt {
                text: "look at this".into(),
                attachments: Some(vec![
                    PromptAttachment {
                        path: "/tmp/x/.forge/uploads/s1/1-shot.png".into(),
                        image: true,
                    },
                    PromptAttachment {
                        path: "/tmp/x/.forge/uploads/s1/2-notes.txt".into(),
                        image: false,
                    },
                ]),
            }
        );
    }

    #[test]
    fn prompt_attachments_distinguish_absent_from_empty() {
        let parse = |json: &str| serde_json::from_str::<RemoteInput>(json).unwrap();
        assert_eq!(
            parse(r#"{"kind":"prompt","text":"hi"}"#),
            RemoteInput::Prompt {
                text: "hi".into(),
                attachments: None
            },
            "older clients keep the ambient behavior"
        );
        assert_eq!(
            parse(r#"{"kind":"prompt","text":"hi","attachments":[]}"#),
            RemoteInput::Prompt {
                text: "hi".into(),
                attachments: Some(Vec::new())
            },
            "an empty list is authoritative: nothing rides this prompt"
        );
        assert_eq!(
            parse(r#"{"kind":"queue","text":"hi","attachments":[],"client_msg_id":"m"}"#),
            RemoteInput::Queue {
                text: "hi".into(),
                attachments: Some(Vec::new())
            },
        );
        assert_eq!(
            parse(r#"{"kind":"queue","text":"hi"}"#),
            RemoteInput::Queue {
                text: "hi".into(),
                attachments: None
            },
        );
    }

    #[test]
    fn v7_attach_input_deserializes() {
        assert_eq!(
            serde_json::from_str::<RemoteInput>(
                r#"{"kind":"attach","path":"/tmp/x/.forge/uploads/s1/1-shot.png","image":true}"#
            )
            .unwrap(),
            RemoteInput::Attach {
                path: "/tmp/x/.forge/uploads/s1/1-shot.png".into(),
                image: true
            }
        );
    }

    #[test]
    fn upload_root_follows_workspace_rebind() {
        let base = std::env::temp_dir().join(format!("forge-upload-root-{}", std::process::id()));
        let a = base.join("a");
        let b = base.join("b");
        let workspace = Arc::new(std::sync::RwLock::new(a.clone()));
        assert_eq!(
            upload_root(Some(&workspace)),
            Some(a.join(".forge/uploads"))
        );
        *workspace.write().unwrap() = b.clone();
        assert_eq!(
            upload_root(Some(&workspace)),
            Some(b.join(".forge/uploads"))
        );
    }

    #[test]
    fn upload_names_are_flattened_to_one_safe_component() {
        // Traversal: only the final component survives, and `..` can't survive as dots.
        assert_eq!(sanitize_upload_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_upload_name(r"..\..\evil.txt"), "evil.txt");
        assert_eq!(sanitize_upload_name("a/b/../c.txt"), "c.txt");
        // Hidden files / bare dots never survive.
        assert_eq!(sanitize_upload_name(".."), "upload");
        assert_eq!(sanitize_upload_name(".env"), "env");
        // Shell-hostile characters are flattened; sane names pass through.
        assert_eq!(sanitize_upload_name("my file (1).png"), "my_file__1_.png");
        assert_eq!(sanitize_upload_name("report-v2.md"), "report-v2.md");
        // Degenerate inputs still yield a usable name, bounded in length.
        assert_eq!(sanitize_upload_name(""), "upload");
        assert_eq!(sanitize_upload_name("///"), "upload");
        assert!(sanitize_upload_name(&"x".repeat(500)).len() <= 80);
    }

    #[test]
    fn store_upload_enforces_caps_and_types() {
        let dir = std::env::temp_dir().join(format!("forge-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // A text file stores under a timestamp-prefixed sanitized name, inside `dir`.
        let (path, image) =
            store_upload(&dir, "../notes file.txt", Some("text/plain"), b"hello").unwrap();
        assert!(!image);
        assert!(path.starts_with(&dir), "never escapes the upload dir");
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            name.ends_with("-notes_file.txt"),
            "sanitized + prefixed: {name}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");

        // A second same-name upload cannot overwrite the first, even within the same millisecond.
        let (second, _) =
            store_upload(&dir, "notes file.txt", Some("text/plain"), b"second").unwrap();
        assert_ne!(path, second);
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Images are detected by content (magic bytes), whatever the extension or declared type.
        let png = crate::image_input::test_png();
        let (_, image) = store_upload(&dir, "shot.dat", None, &png).unwrap();
        assert!(image, "magic bytes mark an image");
        let (_, image) = store_upload(
            &dir,
            "IMG_1.jpg",
            Some("image/jpeg"),
            b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00",
        )
        .unwrap();
        assert!(image, "HEIC mislabelled as jpeg is accepted for conversion");
        assert!(
            store_upload(&dir, "fake.png", Some("image/png"), b"just text").is_err(),
            "declared image whose bytes are not an image is refused"
        );

        // Non-image binary is refused: only images and UTF-8 text have an injection path.
        assert!(store_upload(
            &dir,
            "prog.bin",
            Some("application/octet-stream"),
            &[0x00, 0xff]
        )
        .is_err());
        // Empty and oversized files are refused.
        assert!(store_upload(&dir, "empty.txt", None, b"").is_err());
        let big = vec![b'a'; UPLOAD_MAX_BYTES + 1];
        assert!(store_upload(&dir, "big.txt", None, &big).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_renders_the_v7_cards_and_input_extras() {
        // The page must render the plan + diff cards, upload, voice, and the fleet signals.
        for needle in [
            "function renderPlan",
            "function renderDiff",
            "\"Build it\"", // Approve answers core's resolve_plan_approval option by label
            r#"BASE + "/api/upload""#,
            "SpeechRecognition", // voice input, hidden where unsupported
            "clipboardData",     // paste-an-image support
            "r.waiting",         // fleet dashboard: waiting-on-decision signal
            "needs decision",
            "s.diff",
            "s.plan",
            "function tailLines", // history/tail seam: no newest turn twice
            "transcript_total",
        ] {
            assert!(APP_JS.contains(needle), "app.js must contain {needle:?}");
        }
        for id in [
            "planbox", "psteps", "pok", "previse", "pcancel", "diffbox", "dfiles", "attach", "mic",
            "file", "upchips",
        ] {
            assert!(
                CONTROL_PAGE.contains(&format!("id=\"{id}\"")),
                "page has #{id}"
            );
        }
        // The mic transcribes into the prompt box — it must never auto-send.
        assert!(!APP_JS.contains("rec.onresult = (e) => { submit"));
        // Diff/plan cards are DOM-built via textContent (transcript-grade untrusted content).
        assert!(APP_JS.contains("hd.textContent = hk.header"));
    }

    #[test]
    fn hostile_remote_frames_are_rejected_not_panicked_on() {
        let good = r#"{"kind":"dequeue","index":1,"text":"h\u00e9"}"#;
        for (at, _) in good.char_indices() {
            let _ = serde_json::from_str::<RemoteInput>(&good[..at]);
        }
        for text in [
            "",
            "null",
            "[]",
            r#"{"kind":"nope"}"#,
            r#"{"kind":"dequeue","index":-1,"text":""}"#,
            r#"{"kind":"dequeue","index":18446744073709551616,"text":""}"#,
            r#"{"kind":"overlay_nav","delta":99999999999999999999}"#,
            r#"{"kind":"overlay_nav","delta":-2147483649}"#,
            r#"{"kind":"allow","yes":true,"seq":-1}"#,
            r#"{"kind":"key","key":"\u0000"}"#,
        ] {
            let _ = serde_json::from_str::<RemoteInput>(text);
        }
        let log = EventLog::new(4);
        assert!(log.replay_after(u64::MAX).is_none());
    }

    #[test]
    fn legacy_answers_without_seq_are_rejected() {
        // A v2 page's Allow/Answer carries no `seq`, so it can't prove which prompt it targets —
        // parsing must fail (the ws layer then drops the frame) rather than defaulting to some
        // seq that could approve a newer, more dangerous prompt. The page shows the protocol-
        // mismatch banner, so the operator knows to refresh.
        assert!(serde_json::from_str::<RemoteInput>(r#"{"kind":"allow","yes":true}"#).is_err());
        assert!(serde_json::from_str::<RemoteInput>(r#"{"kind":"answer","text":"2"}"#).is_err());
        // Prompt/Interrupt are seq-free (they don't resolve a pending prompt) and still parse.
        assert!(serde_json::from_str::<RemoteInput>(r#"{"kind":"interrupt"}"#).is_ok());
        // Dequeue is seq-free too — it self-validates via the echoed index+text instead.
        assert!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"dequeue","index":0,"text":"x"}"#)
                .is_ok()
        );
    }

    #[test]
    fn queue_inputs_parse_and_are_seq_free() {
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"queue","text":"later"}"#).unwrap(),
            RemoteInput::Queue {
                text: "later".into(),
                attachments: None
            }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(
                r#"{"kind":"queue_move","index":2,"text":"c","to":0}"#
            )
            .unwrap(),
            RemoteInput::QueueMove {
                index: 2,
                text: "c".into(),
                to: 0
            }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(
                r#"{"kind":"queue_send_now","index":1,"text":"b"}"#
            )
            .unwrap(),
            RemoteInput::QueueSendNow {
                index: 1,
                text: "b".into()
            }
        );
    }

    #[test]
    fn stale_prompt_seq_is_not_current() {
        // The render loop only resolves a pending prompt when the answer echoes the CURRENT seq.
        assert!(prompt_seq_current(5, 5));
        assert!(
            !prompt_seq_current(6, 5),
            "answer for a replaced prompt is stale"
        );
        assert!(
            !prompt_seq_current(5, 6),
            "an answer can't target a future prompt"
        );
    }

    #[test]
    fn snapshot_partial_eq_backs_change_only_broadcast() {
        // The dedup in the render loop (`last != candidate → send`) hinges on PartialEq seeing
        // real state changes and nothing else.
        let a = Snapshot::default();
        let b = Snapshot::default();
        assert_eq!(
            a, b,
            "identical snapshots compare equal (no spurious sends)"
        );
        let c = Snapshot {
            busy: true,
            ..Default::default()
        };
        assert_ne!(a, c, "a real change compares unequal");
        let d = Snapshot {
            prompt_seq: 1,
            ..Default::default()
        };
        assert_ne!(a, d, "a new prompt identity is a change");
    }

    #[test]
    fn exposure_label_reports_tls_failure_as_unavailable() {
        assert_eq!(
            exposure_label(Some("ngrok"), false, false),
            "public (ngrok)"
        );
        assert_eq!(exposure_label(None, true, false), "LAN");
        assert_eq!(
            exposure_label(None, true, true),
            "LAN (unavailable — TLS failed)",
            "a TLS failure must never masquerade as a healthy LAN server"
        );
        assert_eq!(exposure_label(None, false, false), "loopback");
    }

    #[test]
    fn discovered_lan_ip_is_never_unspecified_or_loopback() {
        // Discovery is environment-dependent (offline machines have no route), but the contract
        // is: whatever it returns is an address a peer could actually dial — never 0.0.0.0/::
        // and never 127.0.0.1 (those are exactly the useless values it exists to replace).
        if let Some(ip) = discover_lan_ip() {
            assert!(
                !ip.is_unspecified(),
                "discovered IP must not be unspecified: {ip}"
            );
            assert!(
                !ip.is_loopback(),
                "discovered IP must not be loopback: {ip}"
            );
        }
    }

    #[test]
    fn lan_display_host_prefers_the_config_override() {
        let addr: SocketAddr = "0.0.0.0:4123".parse().unwrap();
        assert_eq!(
            lan_display_host(Some("192.168.1.5"), addr),
            "192.168.1.5",
            "[remote] host wins over discovery"
        );
        // Without an override the result is discovery-or-bind-address; either way it's the
        // literal bind IP only when discovery found nothing.
        let h = lan_display_host(None, addr);
        assert!(!h.is_empty());
        if discover_lan_ip().is_some() {
            assert_ne!(
                h, "0.0.0.0",
                "with a discoverable interface the URL never says 0.0.0.0"
            );
        }
    }

    #[test]
    fn manifest_is_token_scoped_valid_json() {
        let m = manifest_json("/deadbeef");
        let v: serde_json::Value = serde_json::from_str(&m).expect("manifest is valid JSON");
        assert_eq!(v["start_url"], "/deadbeef/");
        assert_eq!(v["scope"], "/deadbeef/");
        assert_eq!(v["display"], "standalone");
        assert_eq!(v["icons"][0]["src"], "/deadbeef/icon.svg");
    }

    #[test]
    fn control_page_injects_base_path() {
        let html = CONTROL_PAGE.replace("__BASE__", "/cafef00d");
        assert!(!html.contains("__BASE__"), "all base placeholders replaced");
        assert!(
            html.contains(r#"href="/cafef00d/manifest.webmanifest""#),
            "manifest link is token-scoped"
        );
        assert!(
            html.contains(r#"href="/cafef00d/icon.svg""#),
            "icon link is token-scoped"
        );
        assert!(
            html.contains(r#"href="/cafef00d/styles.css""#),
            "stylesheet link is token-scoped"
        );
        assert!(
            html.contains(r#"src="/cafef00d/app.js""#),
            "script src is token-scoped"
        );
        let js = APP_JS.replace("__BASE__", "/cafef00d");
        assert!(
            js.contains(r#"const BASE = "/cafef00d";"#),
            "JS BASE is the token path (WS + SW + manifest derive from it)"
        );
    }

    #[test]
    fn control_page_speaks_the_current_protocol() {
        // The page's bundled protocol constant must track PROTOCOL_VERSION (mismatch = banner).
        assert!(
            APP_JS.contains(&format!("const PROTO = {PROTOCOL_VERSION};")),
            "page PROTO must equal PROTOCOL_VERSION"
        );
        // Answers must echo the prompt identity (seq) the buttons were rendered from.
        assert!(APP_JS.contains("seq: curSeq"), "allow/answer carry seq");
        assert!(
            APP_JS.contains("s.prompt_seq"),
            "page tracks the snapshot's prompt_seq"
        );
        // The mismatch banner covers BOTH directions (older page vs older server).
        assert!(APP_JS.contains("s.protocol > PROTO"));
    }

    #[test]
    fn every_remote_adapter_shares_the_golden_protocol_contract() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../protocol/remote-v10.json"))
                .expect("golden remote protocol fixture is valid JSON");
        assert_eq!(fixture["protocol"], PROTOCOL_VERSION);

        let snapshot = serde_json::to_value(Snapshot::default()).expect("snapshot serializes");
        for field in fixture["required_snapshot_fields"]
            .as_array()
            .expect("required fields are an array")
        {
            let field = field.as_str().expect("required field is a string");
            assert!(
                snapshot.get(field).is_some(),
                "Snapshot lost required field {field}"
            );
        }

        for input in fixture["inputs"].as_array().expect("inputs are an array") {
            serde_json::from_value::<RemoteInput>(input.clone()).unwrap_or_else(|error| {
                panic!("golden RemoteInput {input} no longer parses: {error}")
            });
        }
    }

    #[test]
    fn page_reconnects_with_its_last_seen_revision() {
        // v5 reconnect/replay: the page must send `?rev=<last seen>` on every (re)connect,
        // persist the revision across reloads, dedupe the replay/live overlap, and honor
        // the resync flag.
        for needle in [
            // The handshake carries the last seen revision — but only once this page life has
            // painted a frame. A cold reload restores lastRev from sessionStorage into a BLANK
            // DOM; asking for "after lastRev" on an idle session then replays nothing and the
            // page stays blank. rev=0 forces one full resync on the first paint.
            r#""/ws?rev=" + (painted ? lastRev : 0)"#,
            "sessionStorage.getItem(REV_KEY", // …which survives a page reload
            "sessionStorage.setItem(REV_KEY",
            "s.revision <= lastRev", // replay/live overlap dedup
            "s.resync",              // resync frames always apply
        ] {
            assert!(APP_JS.contains(needle), "app.js must contain {needle:?}");
        }
    }

    #[test]
    fn page_paginates_history_and_renders_rich_transcript() {
        // v5 full scrollback: scroll-up fetches older pages from the token-scoped history API —
        // and under a daemon the request must address the attached session explicitly (the
        // shared route pages an empty id otherwise and scrollback never loads).
        for needle in [
            r#"BASE + "/api/history""#,
            "?before=",
            "histRow",
            r#""/api/history" + q + sess"#,
        ] {
            assert!(APP_JS.contains(needle), "app.js must contain {needle:?}");
        }
        // …and messages are rendered with the safe markdown renderer + built-in highlighter
        // (createElement/textContent only, tap-to-copy on fenced blocks — never innerHTML
        // with transcript content).
        for needle in [
            "function mdRender",
            "function inlineMd",
            "function highlight",
            "function codeBlock",
            "codecopy",
            "tok-k",
        ] {
            assert!(APP_JS.contains(needle), "app.js must contain {needle:?}");
        }
        // The transcript panel splits into accumulated history + the rebuilt live tail.
        for id in ["hist", "tail", "histload"] {
            assert!(
                CONTROL_PAGE.contains(&format!("id=\"{id}\"")),
                "page has #{id}"
            );
        }
        // The service worker must never serve /api/ responses from cache.
        assert!(
            SERVICE_WORKER.contains("/api/"),
            "SW special-cases the live-data API routes"
        );
    }

    #[test]
    fn page_renders_the_generic_overlay_and_speaks_the_overlay_verbs() {
        // The page must render `Snapshot::overlay` and send every v4 overlay verb + named keys.
        for needle in [
            "s.overlay",
            r#"kind: "overlay_select""#,
            r#"kind: "overlay_filter""#,
            r#"kind: "overlay_cancel""#,
            r#"kind: "key""#,
        ] {
            assert!(APP_JS.contains(needle), "app.js must contain {needle:?}");
        }
        // …and the /copy payload gets a copy-here button.
        assert!(APP_JS.contains("copy_text"), "page reads copy_text");
        assert!(
            APP_JS.contains("navigator.clipboard"),
            "copy uses the device clipboard"
        );
        // The overlay skeleton is in the HTML shell.
        for id in ["overlay", "otitle", "ofilter", "orows", "obody", "ofree"] {
            assert!(
                CONTROL_PAGE.contains(&format!("id=\"{id}\"")),
                "page has #{id}"
            );
        }
    }

    #[test]
    fn chips_row_has_no_dead_diff_and_gains_mode_and_help() {
        // `/diff` never existed as a command — the chip was a dead affordance. /models, /mode
        // and /help are picker/palette-backed and fully remote-drivable via the overlay.
        // (The chip is /models, NOT /model: bare `/model` silently CLEARS the model pin —
        // a destructive tap, not a picker.)
        assert!(
            !CONTROL_PAGE.contains("/diff"),
            "the dead /diff chip is gone"
        );
        assert!(
            !CONTROL_PAGE.contains("data-cmd=\"/model\""),
            "bare /model clears the pin — the chip must be /models"
        );
        for cmd in ["/plan", "/compact", "/models", "/mode", "/help"] {
            assert!(
                CONTROL_PAGE.contains(&format!("data-cmd=\"{cmd}\"")),
                "chip {cmd} present"
            );
        }
    }

    #[test]
    fn csp_has_no_unsafe_inline_and_page_has_no_inline_handlers() {
        assert!(
            !PAGE_CSP.contains("unsafe-inline"),
            "the asset split removed the last inline script/style: {PAGE_CSP}"
        );
        // Inline handlers would be dead under this CSP — make sure none sneak back in.
        assert!(
            !CONTROL_PAGE.contains("onclick="),
            "no inline onclick attributes"
        );
        assert!(!CONTROL_PAGE.contains("<script>"), "no inline script block");
        assert!(!CONTROL_PAGE.contains("<style>"), "no inline style block");
        // …and the generated action buttons use data-act delegation, not inline handlers.
        assert!(
            !APP_JS.contains("onclick=\""),
            "no generated inline handlers"
        );
    }

    #[test]
    fn service_worker_has_fetch_handler() {
        // PWA installability requires a fetch handler; guard against accidentally dropping it.
        assert!(SERVICE_WORKER.contains(r#"addEventListener("fetch""#));
    }

    #[test]
    fn service_worker_serves_session_ended_page_when_server_is_gone() {
        // A dead server (session over — port + token are per-session) must yield an explicit
        // "session ended" navigation response, not the cached live shell stuck on
        // "reconnecting…" forever.
        assert!(SERVICE_WORKER.contains("session has ended"));
        assert!(
            SERVICE_WORKER.contains(r#"req.mode === "navigate""#),
            "navigations are special-cased away from the stale-shell cache"
        );
    }

    #[test]
    fn remote_auto_maps_to_exposure() {
        use forge_config::RemoteAuto;
        assert_eq!(Exposure::from(RemoteAuto::Local), Exposure::Local);
        assert_eq!(Exposure::from(RemoteAuto::Lan), Exposure::Lan);
        assert_eq!(Exposure::from(RemoteAuto::Anywhere), Exposure::Anywhere);
        // Off never reaches `From` in practice (startup_exposure returns None), but map it safely.
        assert_eq!(Exposure::from(RemoteAuto::Off), Exposure::Local);
    }

    #[test]
    fn random_token_is_hex_and_sixteen_chars() {
        let t = random_token();
        assert_eq!(t.len(), 16);
        assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
        // Two calls (almost) never collide.
        let t2 = random_token();
        assert_ne!(t, t2);
    }

    #[test]
    fn remote_config_maps_onto_the_shared_tunnel_settings() {
        let named = forge_config::RemoteConfig {
            tunnel_name: Some("forge".into()),
            tunnel_hostname: Some("forge.example.com".into()),
            ..Default::default()
        };
        assert_eq!(preferred_tunnel_kind(&named), Some(TunnelKind::Cloudflared));
        assert_eq!(
            preferred_tunnel_kind(&forge_config::RemoteConfig::default()),
            None
        );
    }

    #[test]
    fn qr_lines_render_for_a_url() {
        let lines = qr_lines("http://192.168.1.10:4123/0123456789abcdef").unwrap();
        assert!(lines.len() > 2, "QR has a header + rows: {lines:?}");
        assert!(lines[0].contains("scan to connect"));
        // Every row uses only the half-block glyph set (plus leading pad).
        for row in &lines[1..] {
            assert!(
                row.chars()
                    .skip(2)
                    .all(|c| matches!(c, ' ' | '▀' | '▄' | '█')),
                "row uses half-block glyphs: {row:?}"
            );
        }
    }

    /// The next SNAPSHOT frame, skipping keepalives.
    ///
    /// The forwarder multiplexes snapshots and `{"keepalive":true}` on one socket via `select!`,
    /// and its `tokio::time::interval` fires its FIRST tick immediately — so a keepalive can win
    /// the select on a fresh connection, before any snapshot. A test that reads "the next frame"
    /// and asserts on `revision` therefore fails whenever that race lands: reproduced at 4 in 30
    /// runs, with `revision: Null` because the frame was `{"keepalive":true}`.
    ///
    /// Skipping them is what a real client does (they carry no state), so this asserts the
    /// protocol's actual contract rather than papering over a race.
    async fn next_snapshot<S>(ws: &mut S) -> serde_json::Value
    where
        S: futures::Stream<
                Item = Result<
                    tokio_tungstenite::tungstenite::Message,
                    tokio_tungstenite::tungstenite::Error,
                >,
            > + Unpin,
    {
        use futures::StreamExt;
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
                .await
                .expect("a frame arrives")
                .expect("stream open")
                .expect("text frame");
            if !frame.is_text() {
                continue;
            }
            let text = frame.into_text().expect("text frame");
            let v: serde_json::Value = serde_json::from_str(&text).expect("frame is JSON");
            if v.get("keepalive").is_some() {
                continue;
            }
            return v;
        }
    }

    /// A client that stops answering (a phone off its network, no FIN) must stop counting as
    /// attached, or pushes stay suppressed until the kernel gives up on the connection.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn silent_client_is_dropped_after_the_idle_deadline() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let clients = Arc::new(AtomicUsize::new(0));
        let (_snapshot_tx, snapshot_rx) =
            watch::channel(Arc::new(SnapshotFrame::new(Snapshot::default())));
        let (input_tx, _input_rx) = mpsc::channel::<RemoteInput>(4);
        let events = Arc::new(std::sync::Mutex::new(EventLog::new(EVENT_LOG_CAP)));
        let liveness = WsLiveness {
            ping_every: std::time::Duration::from_millis(50),
            idle: std::time::Duration::from_millis(300),
        };
        let counter = clients.clone();
        let app = Router::new().route(
            "/ws",
            get(move |ws: axum::extract::WebSocketUpgrade| async move {
                ws.on_upgrade(move |socket| async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    pump_ws_draining(
                        socket,
                        snapshot_rx,
                        events,
                        input_tx,
                        0,
                        None,
                        None,
                        liveness,
                    )
                    .await;
                    counter.fetch_sub(1, Ordering::SeqCst);
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let (silent, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/ws"))
            .await
            .expect("WS handshake");
        let wait_for = |want: usize| {
            let clients = clients.clone();
            async move {
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    while clients.load(Ordering::SeqCst) != want {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
                .is_ok()
            }
        };
        assert!(wait_for(1).await, "client counted as attached");
        assert!(
            wait_for(0).await,
            "a client that never answers is dropped after the idle deadline"
        );
        drop(silent);
        server.abort();
    }

    /// `start()` binds a real port + spawns the server task. This is the real round-trip smoke:
    /// it does an HTTP GET on the control page (expect 200 + HTML), a wrong-token GET (expect
    /// 404, so the existence of remote control isn't leaked), and a WebSocket handshake on the
    /// token-gated WS path (expect it upgrades + delivers a snapshot). Catches the
    /// `Path<String>`-on-a-static-route regression where the WS would 400 and never connect.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_serves_page_and_upgrades_websocket() {
        // Wrap in a timeout so a stuck server/client can never hang forever. The server's spawned
        // accept loop can delay runtime shutdown on drop (a test-harness artifact, not a product
        // bug — the real loop runs under `forge chat`'s long-lived runtime), so we force-exit 0
        // once the assertions pass. Gated behind --ignored so it never runs in CI.
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let rc = start(Exposure::Local, None, None, None).expect("start loopback server");
            let port = rc.url.addr.port();
            let token = rc.url.token.clone();

            // 1. The control page is served at the token URL.
            let http = forge_provider::bundled_http_client();
            let page = http
                .get(format!("http://127.0.0.1:{port}/{token}"))
                .send()
                .await
                .expect("GET control page");
            assert_eq!(page.status(), 200, "control page is 200 at the token URL");
            let body = page.text().await.unwrap();
            assert!(
                body.contains("Forge remote control"),
                "HTML body served: {body}"
            );

            // 2. A wrong token → 404 (don't leak that remote control is on).
            let wrong = http
                .get(format!("http://127.0.0.1:{port}/deadbeefdeadbeef"))
                .send()
                .await
                .expect("GET wrong token");
            assert_eq!(wrong.status(), 404, "wrong token is a 404");

            // 3. The WebSocket handshake on /<token>/ws upgrades + delivers the first snapshot.
            //    This is the regression guard: a static route + `Path<String>` used to 500 here.
            let ws_url = format!("ws://127.0.0.1:{port}/{token}/ws");
            let (mut ws, _resp) = tokio_tungstenite::connect_async(&ws_url)
                .await
                .expect("WS handshake upgrades");
            let v: serde_json::Value = next_snapshot(&mut ws).await;
            assert!(v.get("busy").is_some(), "snapshot has `busy`: {v}");
            assert!(v.get("model").is_some(), "snapshot has `model`: {v}");

            // 4. PWA assets are served + token-scoped (so the page installs to a home screen).
            let man = http
                .get(format!(
                    "http://127.0.0.1:{port}/{token}/manifest.webmanifest"
                ))
                .send()
                .await
                .expect("GET manifest");
            assert_eq!(man.status(), 200, "manifest is 200");
            let man_body = man.text().await.unwrap();
            assert!(
                man_body.contains(&format!("\"start_url\":\"/{token}/\"")),
                "manifest start_url is token-scoped: {man_body}"
            );
            let sw = http
                .get(format!("http://127.0.0.1:{port}/{token}/sw.js"))
                .send()
                .await
                .expect("GET service worker");
            assert_eq!(sw.status(), 200, "service worker is 200");
            let icon = http
                .get(format!("http://127.0.0.1:{port}/{token}/icon.svg"))
                .send()
                .await
                .expect("GET icon");
            assert_eq!(icon.status(), 200, "icon is 200");

            // 5. The split page assets are served, token-scoped, with the base injected — the
            //    CSP forbids inline script/style, so the page is dead without these.
            let js = http
                .get(format!("http://127.0.0.1:{port}/{token}/app.js"))
                .send()
                .await
                .expect("GET app.js");
            assert_eq!(js.status(), 200, "app.js is 200");
            let js_body = js.text().await.unwrap();
            assert!(
                js_body.contains(&format!("const BASE = \"/{token}\";")),
                "app.js BASE is token-scoped"
            );
            let css = http
                .get(format!("http://127.0.0.1:{port}/{token}/styles.css"))
                .send()
                .await
                .expect("GET styles.css");
            assert_eq!(css.status(), 200, "styles.css is 200");
        })
        .await;
        // A timeout is the only failure this can report — every assertion inside panics on its
        // own. `RemoteControl::drop` aborts the server task, so the runtime winds down without
        // the force-exit this test used to need (which is why it could never run in CI).
        outcome.expect("WS round-trip did not complete within 5s");
    }

    /// The v5 wire round-trip: connect → take snapshots → drop → reconnect with `?rev=` and
    /// receive EXACTLY the missed frames (no gap, no duplicates, then live-follow); an unknown
    /// rev gets one `resync` frame; `/api/history` pages through the provider seam honoring
    /// `before`/`limit` and stays token-gated. Like its sibling above, it binds a real port and
    /// force-exits on success, so run it INDIVIDUALLY with --ignored.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconnect_replays_missed_frames_and_history_pages() {
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(8), async {
            // A canned history provider that echoes its inputs so the handler's passthrough
            // (session id from the snapshot, before/limit/include_tools from the query) is
            // observable.
            let provider: HistoryProvider = Arc::new(|sid, before, limit, include_tools| {
                vec![HistoryRow {
                    seq: before.unwrap_or(-1),
                    role: "assistant".into(),
                    content: format!("sid={sid} limit={limit} tools={include_tools}"),
                    model: None,
                    created_at: 1,
                    visibility: "llm".into(),
                    kind: "assistant".into(),
                    elapsed_ms: Some(0),
                    tool: None,
                    tool_phase: None,
                    stats: forge_store::RowStats::default(),
                }]
            });
            let rc =
                start(Exposure::Local, None, Some(provider), None).expect("start loopback server");
            let port = rc.url.addr.port();
            let token = rc.url.token.clone();

            let broadcast = |rev: u64| {
                rc.broadcast(Snapshot {
                    session_id: "sess-e2e".into(),
                    revision: rev,
                    notes: vec![format!("frame {rev}")],
                    ..Default::default()
                });
            };
            // 1. Frames 1..=3 broadcast while nobody is connected.
            (1..=3).for_each(&broadcast);

            // 2. A fresh connect (rev=0) gets ONE full snapshot flagged resync (the current
            //    state), not a replay of history it never had.
            let ws_url = format!("ws://127.0.0.1:{port}/{token}/ws?rev=0");
            let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
                .await
                .expect("WS handshake");
            let v: serde_json::Value = next_snapshot(&mut ws).await;
            assert_eq!(v["revision"], 3, "fresh connect sees the current frame");
            assert_eq!(v["resync"], true, "fresh connect is a resync");
            assert!(
                v.get("history_gap").is_none(),
                "a fresh connect missed nothing"
            );
            drop(ws); // the phone goes through a tunnel…

            // 3. Frames 4 and 5 happen while disconnected.
            (4..=5).for_each(&broadcast);

            // 4. Reconnect with the last seen rev: EXACTLY 4 then 5 replay (resync=false),
            //    and the stream continues live (frame 6) with no duplicates in between.
            let ws_url = format!("ws://127.0.0.1:{port}/{token}/ws?rev=3");
            let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
                .await
                .expect("WS re-handshake");
            for want in [4u64, 5] {
                let v: serde_json::Value = next_snapshot(&mut ws).await;
                assert_eq!(v["revision"], want, "replay is exact and in order");
                assert_eq!(v["resync"], false, "replayed frames are stream frames");
                assert_eq!(v["notes"][0], format!("frame {want}"), "no content gap");
            }
            broadcast(6);
            let v: serde_json::Value = next_snapshot(&mut ws).await;
            assert_eq!(
                v["revision"], 6,
                "live-follow after replay, no gap, no dupes"
            );
            drop(ws);

            // 5. A gap longer than MAX_REPLAY_FRAMES is not replayed frame by frame: the
            //    current snapshot arrives once as a resync, then the stream follows live.
            (7..=(7 + MAX_REPLAY_FRAMES as u64)).for_each(&broadcast);
            let current = 7 + MAX_REPLAY_FRAMES as u64;
            let ws_url = format!("ws://127.0.0.1:{port}/{token}/ws?rev=6");
            let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
                .await
                .expect("WS handshake after a long gap");
            let v: serde_json::Value = next_snapshot(&mut ws).await;
            assert_eq!(
                v["revision"], current,
                "a long gap jumps straight to the present"
            );
            assert_eq!(v["resync"], true, "the jump is flagged as a resync");
            assert_eq!(
                v["history_gap"]["count"],
                current - 6,
                "and says how much it skipped"
            );
            assert_eq!(v["history_gap"]["reason"], "replay_window_exceeded");
            broadcast(current + 1);
            let v: serde_json::Value = next_snapshot(&mut ws).await;
            assert_eq!(v["revision"], current + 1, "live-follow after the resync");
            drop(ws);

            // 6. An unknown/future rev (a page from a previous server run) must resync.
            let ws_url = format!("ws://127.0.0.1:{port}/{token}/ws?rev=999");
            let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
                .await
                .expect("WS handshake with foreign rev");
            let v: serde_json::Value = next_snapshot(&mut ws).await;
            assert_eq!(v["resync"], true, "an unfillable gap resyncs");
            assert!(
                v.get("history_gap").is_none(),
                "a foreign revision has no count"
            );
            assert_eq!(
                v["revision"],
                current + 1,
                "resync carries the current state"
            );
            drop(ws);

            // 6. History pagination: the session id comes from the snapshot; before/limit pass
            //    through (limit clamped); the response is JSON with no-store.
            let http = forge_provider::bundled_http_client();
            let res = http
                .get(format!(
                    "http://127.0.0.1:{port}/{token}/api/history?before=42&limit=5"
                ))
                .send()
                .await
                .expect("GET history");
            assert_eq!(res.status(), 200);
            assert_eq!(
                res.headers().get("cache-control").unwrap(),
                "no-store",
                "live data is never cached"
            );
            let rows: serde_json::Value = res.json().await.expect("history is JSON");
            assert_eq!(rows[0]["seq"], 42, "`before` reached the provider");
            assert_eq!(rows[0]["content"], "sid=sess-e2e limit=5 tools=false");
            // Omitted params → newest page at the default limit, tools still off.
            let rows: serde_json::Value = http
                .get(format!("http://127.0.0.1:{port}/{token}/api/history"))
                .send()
                .await
                .expect("GET history defaults")
                .json()
                .await
                .unwrap();
            assert_eq!(rows[0]["seq"], -1, "no `before` = newest page");
            assert_eq!(
                rows[0]["content"],
                format!("sid=sess-e2e limit={HISTORY_PAGE_DEFAULT} tools=false")
            );
            // …and `?include_tools=1` is the only thing that flips it.
            let rows: serde_json::Value = http
                .get(format!(
                    "http://127.0.0.1:{port}/{token}/api/history?include_tools=1"
                ))
                .send()
                .await
                .expect("GET history with tools")
                .json()
                .await
                .unwrap();
            assert_eq!(
                rows[0]["content"],
                format!("sid=sess-e2e limit={HISTORY_PAGE_DEFAULT} tools=true")
            );

            // 7. The history route is token-gated like everything else.
            let wrong = http
                .get(format!(
                    "http://127.0.0.1:{port}/deadbeefdeadbeef/api/history"
                ))
                .send()
                .await
                .expect("GET history with wrong token");
            assert_eq!(wrong.status(), 404, "wrong token is a 404");
        })
        .await;
        outcome.expect("reconnect/replay round-trip did not complete within 8s");
    }

    // -----------------------------------------------------------------------
    // TLS: cert generation + fingerprint
    // -----------------------------------------------------------------------

    #[test]
    fn self_signed_cert_generates_and_fingerprint_is_stable() {
        // generate_self_signed should succeed for any non-empty SAN list.
        let sans = vec!["192.168.1.10".to_string(), "localhost".to_string()];
        let cert = generate_self_signed(sans).expect("cert generation must not fail");

        // PEM blobs are non-empty and begin with the expected PEM headers.
        assert!(
            cert.cert_pem.starts_with(b"-----BEGIN CERTIFICATE-----"),
            "cert_pem must be PEM-encoded: {:?}",
            String::from_utf8_lossy(&cert.cert_pem[..40.min(cert.cert_pem.len())])
        );
        assert!(
            cert.key_pem.starts_with(b"-----BEGIN PRIVATE KEY-----")
                || cert.key_pem.starts_with(b"-----BEGIN EC PRIVATE KEY-----"),
            "key_pem must be PEM-encoded: {:?}",
            String::from_utf8_lossy(&cert.key_pem[..40.min(cert.key_pem.len())])
        );

        // Fingerprint: 64 hex digits + 31 colons = 95 chars (32 bytes × "XX:" minus trailing colon).
        // i.e. "XX:XX:…:XX" = 32 groups of 2 hex digits separated by `:` → length = 32*2 + 31 = 95.
        assert_eq!(
            cert.fingerprint.len(),
            95,
            "SHA-256 fingerprint must be 95 chars: {:?}",
            cert.fingerprint
        );
        // All non-colon chars must be uppercase hex digits.
        assert!(
            cert.fingerprint
                .chars()
                .all(|c| c == ':' || c.is_ascii_hexdigit()),
            "fingerprint chars must be hex or colon: {:?}",
            cert.fingerprint
        );
        // Colons only at positions 2, 5, 8, …
        let parts: Vec<&str> = cert.fingerprint.split(':').collect();
        assert_eq!(
            parts.len(),
            32,
            "fingerprint must have 32 colon-separated groups"
        );
        for part in &parts {
            assert_eq!(
                part.len(),
                2,
                "each group must be exactly 2 hex digits: {part:?}"
            );
            assert!(
                part.chars().all(|c| c.is_ascii_hexdigit()),
                "group must be uppercase hex: {part:?}"
            );
        }

        // Generating the same cert twice produces different fingerprints (each call generates
        // a fresh key + cert, so the DER is different even for the same SANs).
        let cert2 =
            generate_self_signed(vec!["localhost".to_string()]).expect("second cert generation");
        // It's technically possible (but astronomically unlikely) for two random certs to share
        // the same fingerprint. If this ever fires, something is wrong.
        assert_ne!(
            cert.fingerprint, cert2.fingerprint,
            "two separately generated certs must have different fingerprints"
        );
    }

    #[test]
    fn sha256_fingerprint_known_vector() {
        // SHA-256("") = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
        // Verify our inline implementation against this well-known test vector.
        let empty_digest = sha256_raw(&[]);
        let expected: [u8; 32] = [
            0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
            0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
            0x78, 0x52, 0xb8, 0x55,
        ];
        assert_eq!(
            empty_digest, expected,
            "SHA-256 of empty input must match FIPS vector"
        );

        // SHA-256("abc") — verified against Python hashlib.sha256(b"abc").digest():
        // ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
        let abc_digest = sha256_raw(b"abc");
        let abc_expected: [u8; 32] = [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad,
        ];
        assert_eq!(
            abc_digest, abc_expected,
            "SHA-256 of 'abc' must match reference vector"
        );
    }

    #[test]
    fn fingerprint_format_is_colon_separated_uppercase_hex() {
        // Feed a known 32-byte value; verify the formatted fingerprint string.
        let input = [0xABu8; 32]; // all 0xAB bytes
        let fp = sha256_fingerprint(&input);
        // sha256_fingerprint of [0xAB; 32] — the actual digest. What matters here is the FORMAT:
        // we reuse sha256_fingerprint on a real digest of a simple value.
        // Instead, directly test the format rules on the sha256_raw output.
        let digest = sha256_raw(&[0x00]);
        let formatted = sha256_fingerprint(&[0x00]);
        // Must be 95 chars: 32 groups of 2 hex digits separated by ':'
        assert_eq!(formatted.len(), 95);
        let parts: Vec<&str> = formatted.split(':').collect();
        assert_eq!(parts.len(), 32);
        // All uppercase.
        assert_eq!(formatted, formatted.to_uppercase());
        // Recompute manually from the raw digest and confirm they match.
        let expected: String = digest
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(formatted, expected);
        // Suppress unused-variable warning for the `fp` variable above.
        let _ = fp;
    }

    // Ignored: start() binds a real socket + spawns a never-ending accept loop the test runtime
    // can't reliably abort on drop, so it hangs in CI. Cert/fingerprint correctness is covered by
    // the pure tests above; serving by start_serves_page_and_upgrades_websocket. Run with --ignored.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lan_start_url_is_https_with_fingerprint() {
        // `start(Exposure::Lan)` must return an https:// URL and a populated tls_fingerprint.
        // Requires a Tokio runtime because axum-server's from_tcp_rustls wires into the runtime.
        let rc = start(Exposure::Lan, None, None, None).expect("start LAN server");
        assert!(
            rc.url.url.starts_with("https://"),
            "LAN URL must be https://: {}",
            rc.url.url
        );
        assert!(
            rc.url.tls_fingerprint.is_some(),
            "LAN RemoteUrl must carry a TLS fingerprint"
        );
        let fp = rc.url.tls_fingerprint.clone().unwrap();
        assert_eq!(fp.len(), 95, "fingerprint must be 95 chars: {fp}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn local_start_url_is_http_no_fingerprint() {
        // `start(Exposure::Local)` must stay plain HTTP with no fingerprint.
        // Requires a Tokio runtime because axum::serve wires into the runtime.
        let rc = start(Exposure::Local, None, None, None).expect("start loopback server");
        assert!(
            rc.url.url.starts_with("http://"),
            "loopback URL must be http://: {}",
            rc.url.url
        );
        assert!(
            rc.url.tls_fingerprint.is_none(),
            "loopback RemoteUrl must have no TLS fingerprint"
        );
    }

    #[test]
    fn allow_reply_carries_a_bounded_one_line_note() {
        let deny = allow_reply(
            false,
            Some("  use the staging db instead\nsecond line "),
            None,
        );
        assert_eq!(deny.outcome, forge_types::ConfirmOutcome::Deny);
        assert_eq!(deny.note.as_deref(), Some("use the staging db instead"));
        assert_eq!(allow_reply(true, None, None).note, None);
        assert_eq!(allow_reply(true, Some("   "), None).note, None);
        let long = "x".repeat(2000);
        assert_eq!(
            allow_reply(false, Some(&long), None).note.unwrap().len(),
            500
        );
    }

    #[test]
    fn remote_allow_without_a_note_still_parses() {
        let input: RemoteInput =
            serde_json::from_str(r#"{"kind":"allow","yes":false,"seq":4}"#).unwrap();
        assert_eq!(
            input,
            RemoteInput::Allow {
                yes: false,
                seq: 4,
                note: None,
                scope: None
            }
        );
    }

    #[test]
    fn remote_allow_scope_session_parses_and_maps_to_a_session_grant() {
        let input: RemoteInput =
            serde_json::from_str(r#"{"kind":"allow","yes":true,"seq":5,"scope":"session"}"#)
                .unwrap();
        assert_eq!(
            input,
            RemoteInput::Allow {
                yes: true,
                seq: 5,
                note: None,
                scope: Some("session".into())
            }
        );
        let outcome = |yes, scope| allow_reply(yes, None, scope).outcome;
        assert_eq!(
            outcome(true, Some("session")),
            forge_types::ConfirmOutcome::AllowSession
        );
        assert_eq!(
            outcome(true, Some("always")),
            forge_types::ConfirmOutcome::Allow
        );
        assert_eq!(outcome(true, None), forge_types::ConfirmOutcome::Allow);
        assert_eq!(
            outcome(false, Some("session")),
            forge_types::ConfirmOutcome::Deny
        );
    }

    #[test]
    fn the_rule_scope_accepts_the_offered_rule_only_on_an_allow() {
        let accepted = allow_reply(true, Some("ship it"), Some("rule"));
        assert!(accepted.accept_rule);
        assert_eq!(accepted.outcome, forge_types::ConfirmOutcome::Allow);
        assert_eq!(accepted.note.as_deref(), Some("ship it"));
        assert!(!allow_reply(false, None, Some("rule")).accept_rule);
        assert!(!allow_reply(true, None, Some("session")).accept_rule);
        assert!(!allow_reply(true, None, None).accept_rule);
    }

    #[test]
    fn the_snapshot_carries_the_suggestion_only_when_there_is_one() {
        let mut snap = Snapshot::default();
        assert!(serde_json::to_value(&snap)
            .unwrap()
            .get("permission_suggestion")
            .is_none());
        snap.permission_suggestion = Some(forge_types::RuleSuggestion {
            rule: "cargo test *".into(),
            allows: 3,
        });
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(v["permission_suggestion"]["rule"], "cargo test *");
        assert_eq!(v["permission_suggestion"]["allows"], 3);
    }

    #[test]
    fn the_snapshot_carries_the_project_suggestion_only_when_there_is_one() {
        let mut snap = Snapshot::default();
        assert!(serde_json::to_value(&snap)
            .unwrap()
            .get("project_suggestion")
            .is_none());
        snap.project_suggestion = Some(SnapProjectSuggestion {
            path: "/home/u/code/forge".into(),
            name: "forge".into(),
            calls: 3,
        });
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(v["project_suggestion"]["path"], "/home/u/code/forge");
        assert_eq!(v["project_suggestion"]["name"], "forge");
        assert_eq!(v["project_suggestion"]["calls"], 3);
    }

    #[test]
    fn project_offer_answers_parse() {
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"project_move","path":"/p"}"#).unwrap(),
            RemoteInput::ProjectMove { path: "/p".into() }
        );
        assert_eq!(
            serde_json::from_str::<RemoteInput>(r#"{"kind":"project_dismiss","path":"/p"}"#)
                .unwrap(),
            RemoteInput::ProjectDismiss { path: "/p".into() }
        );
    }
}
