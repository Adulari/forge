// LoggingLevel/LoggingMessageNotificationParam deprecated by SEP-2577 in rmcp 2.0 but still functional.
#![allow(deprecated)]
//! `forge mcp agent` — expose a persistent Forge session as an MCP server on stdio.
//!
//! Another agent (Claude Code, another Forge instance) connects via `.mcp.json` and drives
//! the session with three tools:
//!   - `forge_chat(message)` — send a prompt, get the full response (with tool-call metadata)
//!   - `forge_status()` — inspect session ID, permission mode, active model, and tasks
//!   - `forge_set_mode(mode)` — switch the session's permission mode at runtime
//!   - `forge_interrupt()` — stop the in-flight `forge_chat` turn at its next await point
//!
//! `forge_chat` streams live progress as MCP logging notifications while it runs, so the
//! orchestrating agent can watch the turn unfold and call `forge_interrupt` (concurrently —
//! it never blocks on the session lock) to abort a turn that has gone off the rails.
//!
//! The session is persistent: history, memory, mesh routing, skills, MCP tools, and the code
//! graph are all retained across calls — the orchestrating agent treats it as a stateful
//! coding agent, not a stateless per-prompt subprocess.
//!
//! Example `.mcp.json` (for Claude Code):
//! ```json
//! {
//!   "forge": {
//!     "type": "stdio",
//!     "command": "forge",
//!     "args": ["mcp", "agent", "--cwd", "/your/project"]
//!   }
//! }
//! ```
//! Then call `mcp__forge__forge_chat("fix the bug in auth.rs")` from any MCP-aware agent.

use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use forge_types::{PermissionMode, SideEffect, TaskTier};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, JsonObject,
    ListToolsResult, LoggingLevel, LoggingMessageNotificationParam, PaginatedRequestParams,
    ServerCapabilities, ServerInfo, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::io::stdio;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::cli::commands::assay::bundle_scoped_source;
use crate::cli::commands::models::discover_catalog;
use crate::cli::commands::run::build_session_with_self_mcp;

// ---------------------------------------------------------------------------
// Event stream: shared between the Presenter (writes) and the MCP handler (reads)
// ---------------------------------------------------------------------------

type EventSender = mpsc::UnboundedSender<forge_tui::PresenterEvent>;
type SharedEventSender = Arc<Mutex<Option<EventSender>>>;

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// AgentPresenter: headless presenter that streams events to the MCP handler
// ---------------------------------------------------------------------------

struct AgentPresenter {
    event_tx: SharedEventSender,
    /// Shared with the MCP handler so `forge_set_mode` updates both sides atomically.
    mode: Arc<Mutex<PermissionMode>>,
}

impl forge_tui::Presenter for AgentPresenter {
    fn emit(&mut self, event: forge_tui::PresenterEvent) {
        if let Some(tx) = lock_or_recover(&self.event_tx).as_ref() {
            let _ = tx.send(event);
        }
    }

    fn confirm(&mut self, tool: &str, side_effect: SideEffect) -> forge_tui::ConfirmOutcome {
        // Publishing a port needs a human yes, and an orchestrating agent is not one: no mode
        // here may turn that prompt into an approval.
        if tool.starts_with(forge_core::permission::EXPOSE_PROMPT_PREFIX) {
            return forge_tui::ConfirmOutcome::Deny;
        }
        match *lock_or_recover(&self.mode) {
            // Full auto: allow everything unconditionally.
            PermissionMode::Bypass => forge_tui::ConfirmOutcome::Allow,
            // Accept edits: allow all file mutations; defer shell to SideEffect check.
            PermissionMode::AcceptEdits => {
                if side_effect != SideEffect::External {
                    forge_tui::ConfirmOutcome::Allow
                } else {
                    forge_tui::ConfirmOutcome::Deny
                }
            }
            // Default / Plan advertise "ask before any write" — and there is no TTY here to
            // ask, so the honest resolution is DENY, not a silent allow. The old arm returned
            // Allow for EVERYTHING that reached it (writes, shell, and External MCP calls),
            // making `default` strictly MORE permissive than `accept_edits` — an inverted
            // safety ordering. The denial surfaces to the orchestrating agent, which can
            // escalate deliberately via forge_set_mode("accept_edits"/"bypass").
            // Auto only reaches `confirm` for a call it judged risky — with no TTY, deny.
            PermissionMode::Default | PermissionMode::Plan | PermissionMode::Auto => {
                forge_tui::ConfirmOutcome::Deny
            }
        }
    }

    fn ask(
        &mut self,
        _question: &str,
        options: &[forge_tui::QChoice],
        _allow_other: bool,
    ) -> String {
        // Non-interactive: return the first option so the turn never blocks.
        // The orchestrating agent should use its own `ask_user` for genuine decisions.
        options.first().map(|o| o.label.clone()).unwrap_or_default()
    }

    fn read_line(&mut self) -> Option<String> {
        None
    }

    // The MCP handler forwards neither, so each would be a wasted model call per `forge_chat`.
    fn consumes_recap(&self) -> bool {
        false
    }

    fn consumes_suggestions(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// MCP server struct
// ---------------------------------------------------------------------------

struct ForgeAgentServer {
    session: Arc<tokio::sync::Mutex<forge_core::Session>>,
    event_tx: SharedEventSender,
    /// Shared with AgentPresenter — `forge_set_mode` writes here, presenter reads it.
    mode: Arc<Mutex<PermissionMode>>,
    /// Signaled by `forge_interrupt` to abort the in-flight `forge_chat` turn. Using a
    /// `Notify` (not the session lock) is deliberate: the interrupt handler must run while
    /// `forge_chat` still holds the session lock for the whole turn.
    interrupt: Arc<tokio::sync::Notify>,
    store: Arc<forge_store::Store>,
    session_id: String,
}

const TOOL_CHAT: &str = "forge_chat";
const TOOL_STATUS: &str = "forge_status";
const TOOL_SET_MODE: &str = "forge_set_mode";
const TOOL_INTERRUPT: &str = "forge_interrupt";
const TOOL_ASSAY: &str = "forge_assay";

fn schema(obj: serde_json::Value) -> Arc<JsonObject> {
    Arc::new(obj.as_object().cloned().unwrap_or_default())
}

fn event_notification(
    event: &forge_tui::PresenterEvent,
) -> Option<LoggingMessageNotificationParam> {
    let (level, data) = match event {
        forge_tui::PresenterEvent::AssistantDelta(delta) => (
            LoggingLevel::Debug,
            serde_json::json!({ "event": "text", "delta": delta }),
        ),
        forge_tui::PresenterEvent::ToolStart { name, args } => (
            LoggingLevel::Info,
            serde_json::json!({ "event": "tool_start", "name": name, "args": args }),
        ),
        forge_tui::PresenterEvent::ToolResult {
            name, ok, summary, ..
        } => (
            LoggingLevel::Info,
            serde_json::json!({
                "event": "tool_result",
                "name": name,
                "ok": ok,
                "summary": summary,
            }),
        ),
        forge_tui::PresenterEvent::Steered(text) => match forge_types::parse_harness_notice(text) {
            Some(forge_types::HarnessNotice::Job(items)) => (
                LoggingLevel::Info,
                serde_json::json!({
                    "event": "job_notice",
                    "jobs": items.iter().filter_map(|i| match i {
                        forge_types::JobNotice::Exit(e) => Some(serde_json::json!({
                            "pid": e.pid, "command": e.command, "code": e.code, "tail": e.tail,
                        })),
                        forge_types::JobNotice::Match(m) => Some(serde_json::json!({
                            "pid": m.pid, "pattern": m.pattern, "line": m.line, "tail": m.tail,
                        })),
                        forge_types::JobNotice::Dropped(_) => None,
                    }).collect::<Vec<_>>(),
                }),
            ),
            Some(notice) => (
                LoggingLevel::Info,
                serde_json::json!({
                    "event": "harness_notice",
                    "subtype": notice.subtype(),
                    "text": text,
                }),
            ),
            None => (
                LoggingLevel::Info,
                serde_json::json!({ "event": "steered", "text": text }),
            ),
        },
        forge_tui::PresenterEvent::Warning(msg) => (
            LoggingLevel::Warning,
            serde_json::json!({ "event": "warning", "msg": msg }),
        ),
        forge_tui::PresenterEvent::Error(msg) => (
            LoggingLevel::Error,
            serde_json::json!({ "event": "error", "msg": msg }),
        ),
        forge_tui::PresenterEvent::Routing { tier, .. } => (
            LoggingLevel::Debug,
            serde_json::json!({ "event": "routing", "tier": tier }),
        ),
        forge_tui::PresenterEvent::Cost {
            session_total_usd, ..
        } => (
            LoggingLevel::Debug,
            serde_json::json!({ "event": "cost", "usd": session_total_usd }),
        ),
        _ => return None,
    };
    Some(LoggingMessageNotificationParam::new(level, data).with_logger("forge"))
}

impl ServerHandler for ForgeAgentServer {
    fn get_info(&self) -> ServerInfo {
        let mut info = ServerInfo::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.instructions = Some(
            "A persistent Forge coding-agent session. Use `forge_chat` to send prompts — the \
             session retains full conversation history, mesh routing, skills, MCP tools, and \
             memory across calls. Treat it as a stateful senior engineer, not a one-shot \
             subprocess. `forge_status` inspects the session; `forge_set_mode` controls \
             permissions (default for careful work, accept_edits for file-heavy tasks, bypass \
             for fully autonomous runs)."
                .into(),
        );
        info
    }

    async fn list_tools(
        &self,
        _req: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = vec![
            Tool::new(
                TOOL_CHAT.to_string(),
                "Send a prompt to this Forge session and receive the full response. The session \
                 retains conversation history, mesh-routed model selection, skills, MCP tools, \
                 memory, and the code graph (Lattice) across calls. For multi-step coding tasks, \
                 prefer multiple `forge_chat` calls over restarting the session — context \
                 accumulates and quality improves."
                    .to_string(),
                schema(serde_json::json!({
                    "type": "object",
                    "properties": {
                        "message": {
                            "type": "string",
                            "description": "the prompt to send to the Forge session"
                        }
                    },
                    "required": ["message"]
                })),
            ),
            Tool::new(
                TOOL_STATUS.to_string(),
                "Return the current session state: session ID, permission mode, pinned model \
                 (if any), pending tasks, and whether the session is ready."
                    .to_string(),
                schema(serde_json::json!({
                    "type": "object",
                    "properties": {}
                })),
            ),
            Tool::new(
                TOOL_SET_MODE.to_string(),
                "Switch the session's permission mode. `bypass` = fully autonomous (all tools \
                 auto-allowed, no prompts); `accept_edits` = auto-allow file reads/writes, ask \
                 for external shell commands; `default` = ask before any write. Start with \
                 `accept_edits` for coding tasks, escalate to `bypass` only when you've \
                 established trust in the session's direction."
                    .to_string(),
                schema(serde_json::json!({
                    "type": "object",
                    "properties": {
                        "mode": {
                            "type": "string",
                            "enum": ["bypass", "accept_edits", "default"],
                            "description": "permission mode to activate"
                        }
                    },
                    "required": ["mode"]
                })),
            ),
            Tool::new(
                TOOL_INTERRUPT.to_string(),
                "Abort the `forge_chat` turn that is currently running. The turn stops at its \
                 next await point and returns its partial result; the session stays intact, so \
                 you can immediately `forge_chat` again to redirect it. Safe to call anytime — \
                 a no-op if no turn is in flight. Use this when the streamed progress shows the \
                 turn going the wrong way, looping, or burning budget."
                    .to_string(),
                schema(serde_json::json!({
                    "type": "object",
                    "properties": {}
                })),
            ),
            Tool::new(
                TOOL_ASSAY.to_string(),
                "Run an Assay (AI code-quality analysis) on the current session's working \
                 directory. With `cleanup=false` (default) it produces a structured findings \
                 report. With `cleanup=true` it runs the full Refine crew: for every confirmed \
                 finding it spawns an agent to apply a fix, then verifies the result. Streams \
                 live progress — watch via the TUI observer or MCP log notifications. Returns \
                 a summary when done."
                    .to_string(),
                schema(serde_json::json!({
                    "type": "object",
                    "properties": {
                        "cleanup": {
                            "type": "boolean",
                            "description": "true = full Refine (auto-fix findings); false = analysis report only"
                        },
                        "scope": {
                            "type": "string",
                            "enum": ["repo", "diff", "branch"],
                            "description": "what source to analyze: repo = full repo (default), diff = uncommitted changes, branch = changes vs main"
                        }
                    }
                })),
            ),
        ];
        // rmcp 3 added spec-2026-07-28 fields (result_type, ttl_ms, cache_scope) to every
        // paginated result; `with_all_items` fills them with the spec defaults.
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        // rmcp 3 widened this return type so a server can also answer "input required"
        // or "task". Every tool here completes within the one call, so the existing
        // result is wrapped as `CallToolResponse::Complete` and behaviour is unchanged.
        self.call_tool_complete(request, ctx).await.map(Into::into)
    }
}

impl ForgeAgentServer {
    /// The real tool dispatch. Split out from the `ServerHandler::call_tool` above so the
    /// rmcp 3 response wrapping happens in exactly one place rather than at every return.
    async fn call_tool_complete(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let name: &str = &request.name;
        let args = request.arguments.map(Value::Object).unwrap_or(Value::Null);

        match name {
            TOOL_CHAT => {
                let message = match args.get("message").and_then(|v| v.as_str()) {
                    Some(m) if !m.trim().is_empty() => m.trim().to_string(),
                    _ => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(
                            "forge_chat requires a non-empty `message`",
                        )]));
                    }
                };

                let mut session = self.session.lock().await;
                let (tx, mut rx) = mpsc::unbounded_channel();
                *lock_or_recover(&self.event_tx) = Some(tx);

                let peer = ctx.peer.clone();
                let store = Arc::clone(&self.store);
                let sid = self.session_id.clone();
                let notify_task = tokio::spawn(async move {
                    let mut tool_calls = Vec::new();
                    while let Some(event) = rx.recv().await {
                        if let forge_tui::PresenterEvent::ToolStart { name, .. } = &event {
                            tool_calls.push(name.clone());
                        }
                        if let Some(notification) = event_notification(&event) {
                            #[allow(deprecated)]
                            let _ = peer.notify_logging_message(notification).await;
                        }
                        if let Some(le) = crate::live_observer::to_live_event(&event) {
                            if let Ok(json) = serde_json::to_string(&le) {
                                // Dropping this silently makes the live feed go dark while the
                                // session is still working — forge_status and the live views then
                                // show an idle session that is not idle, with nothing anywhere
                                // saying why. Best-effort is right; silent is not.
                                if let Err(e) = store.append_live_event(&sid, &json) {
                                    tracing::warn!(session = %sid, error = %e, "live event not persisted; the live feed for this session will be incomplete");
                                }
                            }
                        }
                    }
                    tool_calls
                });

                // Race the turn against an interrupt signal. `notified()` registers its
                // waiter on first poll (inside `select!`), so a later `forge_interrupt` wakes
                // it; dropping the `run_turn_with` future on interrupt stops it at its current
                // await point and releases the `&mut session` borrow.
                let interrupt = Arc::clone(&self.interrupt);
                let outcome = tokio::select! {
                    r = session.run_turn_with(&message, &[], None) => Some(r),
                    _ = interrupt.notified() => None,
                };
                *lock_or_recover(&self.event_tx) = None;
                let tool_calls = notify_task.await.unwrap_or_default();
                match outcome {
                    Some(Ok(response)) => {
                        let mut out = response.text;
                        if !tool_calls.is_empty() {
                            out.push_str(&format!(
                                "\n\n<!-- forge: tools used: {} -->",
                                tool_calls.join(", ")
                            ));
                        }
                        Ok(CallToolResult::success(vec![ContentBlock::text(out)]))
                    }
                    Some(Err(e)) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                        "turn failed: {e}"
                    ))])),
                    None => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                        "turn interrupted via forge_interrupt after {} tool call(s){}. Session \
                         state is preserved — send a new forge_chat to continue or redirect.",
                        tool_calls.len(),
                        if tool_calls.is_empty() {
                            String::new()
                        } else {
                            format!(": {}", tool_calls.join(", "))
                        }
                    ))])),
                }
            }

            TOOL_STATUS => {
                let session = self.session.lock().await;
                let mode = match session.mode() {
                    PermissionMode::Bypass => "bypass",
                    PermissionMode::AcceptEdits => "accept_edits",
                    PermissionMode::Default => "default",
                    PermissionMode::Plan => "plan",
                    PermissionMode::Auto => "auto",
                };
                let status = serde_json::json!({
                    "session_id": session.id(),
                    "mode": mode,
                    "pinned_model": session.pinned_model(),
                    "ready": true,
                });
                Ok(CallToolResult::success(vec![ContentBlock::text(
                    serde_json::to_string_pretty(&status).unwrap_or_default(),
                )]))
            }

            TOOL_SET_MODE => {
                let mode_str = args
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("default");
                let mode = match mode_str {
                    "bypass" => PermissionMode::Bypass,
                    "accept_edits" => PermissionMode::AcceptEdits,
                    "auto" => PermissionMode::Auto,
                    "default" => PermissionMode::Default,
                    other => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                            "unknown mode `{other}`; expected one of bypass, accept_edits, default"
                        ))]));
                    }
                };
                // Update both the session's internal mode and the presenter's mode so
                // permission checks on the next turn use the new value.
                *lock_or_recover(&self.mode) = mode;
                let mut session = self.session.lock().await;
                session.set_mode(mode);
                Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "permission mode → {mode_str}"
                ))]))
            }

            TOOL_INTERRUPT => {
                // Wake the in-flight turn's `notified()` waiter (if any). Does not touch the
                // session lock, so it runs even while `forge_chat` holds it for the whole turn.
                self.interrupt.notify_waiters();
                Ok(CallToolResult::success(vec![ContentBlock::text(
                    "interrupt signaled — the active forge_chat turn (if any) will stop at its \
                     next await point and return its partial result. No-op if no turn is running.",
                )]))
            }

            TOOL_ASSAY => {
                let cleanup = args
                    .get("cleanup")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let scope_str = args.get("scope").and_then(|v| v.as_str()).unwrap_or("repo");
                let scope = match scope_str {
                    "diff" => forge_types::AssayScope::Diff,
                    "branch" => forge_types::AssayScope::Branch("main".into()),
                    _ => forge_types::AssayScope::Repo,
                };

                let source = match bundle_scoped_source(&scope, 800_000) {
                    Ok(s) if !s.trim().is_empty() => s,
                    Ok(_) => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(
                            "assay: no analyzable source files in working directory",
                        )]));
                    }
                    Err(e) => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                            "assay: failed to bundle source: {e}"
                        ))]));
                    }
                };

                // Same hazard as `forge api`: Config::default() is AcceptEdits, so a config
                // that fails to parse must not pass silently as "no config". This path cannot
                // propagate, so it is at least loud.
                let config = forge_config::load().unwrap_or_else(|e| {
                    tracing::error!(
                        error = %e,
                        "config failed to parse - falling back to DEFAULTS, which are more \
                         permissive than a configured permission posture; fix the config"
                    );
                    Default::default()
                });
                let pricing = forge_mesh::pricing::Pricing::from_config(&config);
                let cat = discover_catalog(&config).await;
                if cat.is_empty() {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        "assay: no models available — run `forge auth <provider>`",
                    )]));
                }
                let store_for_health = crate::open_store()
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                let benched =
                    forge_core::readiness::ProviderReadiness::snapshot(&config, &store_for_health)
                        .health;
                let chain = |tier| {
                    let mut models: Vec<String> = cat
                        .ranked_for(tier, &pricing, 8)
                        .into_iter()
                        .filter(|m| !benched.is_benched(m))
                        .collect();
                    if models.is_empty() {
                        if let Some(m) = config.model_for(tier) {
                            models.push(m.to_string());
                        }
                    }
                    models
                };
                let models = forge_core::assay::TierModels {
                    trivial: chain(TaskTier::Trivial),
                    complex: chain(TaskTier::Complex),
                };

                let (tx, mut rx) = mpsc::unbounded_channel();
                *lock_or_recover(&self.event_tx) = Some(tx);

                let peer = ctx.peer.clone();
                let store = Arc::clone(&self.store);
                let sid = self.session_id.clone();
                let notify_task = tokio::spawn(async move {
                    while let Some(event) = rx.recv().await {
                        if let Some(notification) = event_notification(&event) {
                            #[allow(deprecated)]
                            let _ = peer.notify_logging_message(notification).await;
                        }
                        if let Some(le) = crate::live_observer::to_live_event(&event) {
                            if let Ok(json) = serde_json::to_string(&le) {
                                let _ = store.append_live_event(&sid, &json);
                            }
                        }
                    }
                });

                let src: std::sync::Arc<str> = std::sync::Arc::from(source.as_str());
                let interrupt = Arc::clone(&self.interrupt);
                let outcome = {
                    let mut session = self.session.lock().await;
                    tokio::select! {
                        r = session.assay(src, models, vec![], scope, cleanup) => Some(r),
                        _ = interrupt.notified() => None,
                    }
                };
                *lock_or_recover(&self.event_tx) = None;
                let _ = notify_task.await;

                match outcome {
                    Some(Ok(())) => Ok(CallToolResult::success(vec![ContentBlock::text(
                        if cleanup {
                            "assay refine complete — findings have been auto-fixed".to_string()
                        } else {
                            "assay analysis complete — findings emitted as events".to_string()
                        },
                    )])),
                    Some(Err(e)) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                        "assay failed: {e}"
                    ))])),
                    None => Ok(CallToolResult::success(vec![ContentBlock::text(
                        "assay interrupted".to_string(),
                    )])),
                }
            }

            _ => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "unknown tool '{name}'. Available: {TOOL_CHAT}, {TOOL_STATUS}, {TOOL_SET_MODE}, \
                 {TOOL_INTERRUPT}, {TOOL_ASSAY}"
            ))])),
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Run the Forge MCP agent server on stdio. Starts or resumes a Forge session (keyed by
/// `session_id` prefix, same as `forge chat --resume`) and serves it over stdio MCP until
/// the client disconnects. The session persists in the global store — reconnecting with the
/// same `--session` id resumes where it left off.
/// An MCP agent exists only to serve the process that spawned it. Stdin EOF already ends the
/// server loop when the parent exits cleanly, but a parent killed outright (a crashed or
/// SIGKILLed Claude Code) can leave the agent — with its session, index and file watcher —
/// running until someone notices it in `top`. Ask the kernel to SIGTERM us when the parent
/// dies instead. Linux-only; other platforms keep the stdin-EOF behaviour.
fn die_with_parent() {
    #[cfg(target_os = "linux")]
    // SAFETY: prctl with PR_SET_PDEATHSIG takes an integer signal and touches no memory.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
    }
}

pub async fn run(session_id: Option<String>, cwd: Option<std::path::PathBuf>) -> Result<()> {
    if let Some(cwd) = cwd {
        std::env::set_current_dir(&cwd)?;
    }
    die_with_parent();

    // Default to AcceptEdits: agent mode is assumed to be orchestrated, so file edits
    // auto-proceed without prompts. The orchestrating agent can escalate via forge_set_mode.
    let initial_mode = PermissionMode::AcceptEdits;
    let mode = Arc::new(Mutex::new(initial_mode));
    let event_tx: SharedEventSender = Arc::new(Mutex::new(None));

    let presenter = Box::new(AgentPresenter {
        event_tx: Arc::clone(&event_tx),
        mode: Arc::clone(&mode),
    });

    // allow_self_mcp = false: this process IS the self-MCP tool surface (`forge mcp agent`) — it
    // must never inject another "forge" MCP server pointing at itself, or every spawned agent
    // spawns another one recursively (see build_session_with_self_mcp's doc comment).
    let session =
        build_session_with_self_mcp(presenter, false, None, session_id, None, false, false, None)
            .await?;

    // Apply the initial mode to the session (it may have been loaded with a different mode
    // from its stored config; in agent mode we always start permissive).
    let mut session = session;
    session.set_mode(initial_mode);

    let store = Arc::new(crate::open_store()?);
    let sid = session.id().to_string();
    // Reset only this session's stale flag. Clearing every row here would make a newly started
    // agent hide other agents that are still running.
    store.reset_session_agent_active(&sid)?;
    store.set_session_agent_active(&sid, true)?;

    struct ActiveGuard {
        store: Arc<forge_store::Store>,
        session_id: String,
    }
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            let _ = self.store.set_session_agent_active(&self.session_id, false);
        }
    }
    let _active_guard = ActiveGuard {
        store: Arc::clone(&store),
        session_id: sid.clone(),
    };

    let server = ForgeAgentServer {
        session: Arc::new(tokio::sync::Mutex::new(session)),
        event_tx,
        mode,
        interrupt: Arc::new(tokio::sync::Notify::new()),
        store,
        session_id: sid,
    };

    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_tui::{ConfirmOutcome, Presenter};

    fn presenter(mode: PermissionMode) -> AgentPresenter {
        AgentPresenter {
            event_tx: Arc::new(Mutex::new(None)),
            mode: Arc::new(Mutex::new(mode)),
        }
    }

    /// The safety ordering must hold: default ≤ accept_edits ≤ bypass. `default` used to
    /// auto-allow EVERYTHING that reached confirm() — writes, shell, and External MCP calls —
    /// making the advertised "ask before any write" mode the most permissive of the three.
    #[test]
    fn default_mode_denies_what_it_cannot_ask_about() {
        let mut p = presenter(PermissionMode::Default);
        assert_eq!(
            p.confirm("write_file", SideEffect::Write),
            ConfirmOutcome::Deny
        );
        assert_eq!(p.confirm("shell", SideEffect::Shell), ConfirmOutcome::Deny);
        assert_eq!(
            p.confirm("mcp_tool", SideEffect::External),
            ConfirmOutcome::Deny
        );
    }

    #[test]
    fn accept_edits_allows_writes_but_denies_external() {
        let mut p = presenter(PermissionMode::AcceptEdits);
        assert_eq!(
            p.confirm("write_file", SideEffect::Write),
            ConfirmOutcome::Allow
        );
        assert_eq!(
            p.confirm("mcp_tool", SideEffect::External),
            ConfirmOutcome::Deny
        );
    }

    #[test]
    fn bypass_allows_everything() {
        let mut p = presenter(PermissionMode::Bypass);
        assert_eq!(
            p.confirm("write_file", SideEffect::Write),
            ConfirmOutcome::Allow
        );
        assert_eq!(
            p.confirm("mcp_tool", SideEffect::External),
            ConfirmOutcome::Allow
        );
    }

    #[test]
    fn no_mode_approves_publishing_a_port_without_a_human() {
        let label = forge_core::permission::confirm_label(
            "shell_job",
            &serde_json::json!({"action": "expose", "id": 7, "port": 5173}),
        )
        .unwrap();
        for mode in [PermissionMode::Bypass, PermissionMode::AcceptEdits] {
            assert_eq!(
                presenter(mode).confirm(&label, SideEffect::Shell),
                ConfirmOutcome::Deny
            );
        }
    }
}
