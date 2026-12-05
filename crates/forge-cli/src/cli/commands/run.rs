use anyhow::{Context, Result};
use std::io::IsTerminal;
use std::sync::Arc;

/// How many of a resumed session's newest messages are rendered into scrollback. The log ring
/// holds a few thousand lines, so anything older would be trimmed straight back out — but loading
/// and rendering it first cost seconds on a 20k-message session.
pub(crate) const REPLAY_TAIL_MESSAGES: usize = 600;

/// How many past prompts the composer's ↑/↓ history is seeded with on start (this session's
/// own first, then the workspace's most recent from other sessions).
const PROMPT_HISTORY_LIMIT: usize = 500;

use forge_core::Session;
use forge_tools::ToolRegistry;
use forge_tui::{HeadlessPresenter, Presenter, TuiPresenter};

use crate::*;

mod autonomous;
mod bang;
use bang::{route_bang, spawn_bang, BangRoute, BANG_BUSY_NOTE, BANG_EMPTY_NOTE};
pub(crate) mod claude_flags;
mod commit_prompt;
mod delete_flow;
mod dispatch_checks;
mod exit_hint;
mod hunk_revert;
mod lsp_nav;
mod ui_events;
mod update_flow;
pub(crate) use autonomous::*;
pub(crate) use ui_events::INTERRUPTED_NOTE;

mod gates;
pub(crate) use gates::*;
mod goal_control;
pub(crate) use goal_control::*;
pub(crate) mod goal_envelope;
pub(crate) use goal_envelope::GoalRecord;
mod goal_headless;
pub(crate) mod goal_show;
pub(crate) use goal_headless::*;
mod contract_menu;
mod goal_mission;
mod goal_progress;
pub(crate) mod goal_relay;
pub(crate) use goal_progress::*;

mod setup;
mod status_cmd;
pub(crate) use setup::*;

mod catalog_startup;
mod pin_check;
mod pin_window;
pub(crate) mod session;
pub(crate) use session::*;

mod mcp_overlay;
mod one_shot;
mod one_shot_hooks;
pub(crate) mod session_mcp_off;
pub(crate) use one_shot::*;
pub(crate) mod print_run;
mod stream_input;
mod usage_json;

mod plain_chat;
pub(crate) use plain_chat::*;
mod natural_language;
pub(crate) mod notify;
mod statusline_command;
pub(crate) use natural_language::*;

/// A finished `/duel` result: the comparable report plus the still-alive worktree guards for
/// every candidate (the picker owns picking a winner — merging it back and dropping every guard).
/// Named so the background task ([`spawn_duel`]) and the done-signal drain that consumes it don't
/// need to spell out the nested `Arc<Mutex<Option<(...)>>>` type.
pub(crate) type PendingDuel = Option<(
    forge_core::duel::DuelReport,
    Vec<forge_core::worktree::WorktreeGuard>,
)>;

mod local_presence;
use local_presence::LocalPresenceGuard;

mod access_menu;
mod atfiles;
mod control_menu;
mod turns_menu;
pub(crate) use atfiles::*;
pub(crate) mod copy;
pub(crate) use copy::*;
mod pickers;
pub(crate) use pickers::*;
mod duel_flow;
pub(crate) use duel_flow::*;
mod rewind_menu;
pub(crate) use rewind_menu::*;
mod agents_menu;
mod anywhere_menu;
mod ci_menu;
mod dispatch;
mod dispatch_types;
mod fork_cmd;
mod heartbeat_cmd;
mod host_menu;
mod import_menu;
mod issues_menu;
mod mesh_overlay;
mod model_switch;
mod notes_menu;
mod panes;
mod queue_menu;
mod refine_cmd;
mod run_menu;
mod ship_menu;
mod slash_commands;
mod workspace_menu;
pub(crate) use dispatch::*;
pub(crate) mod driver;
pub(crate) use driver::*;
mod btw;
mod busy_commands;
mod busy_queue;
mod child_view;
mod queue_edit;
pub(crate) use queue_edit::STALE_QUEUE_EDIT_NOTE;
mod queue_images;
mod trust_hint;
pub(crate) use busy_commands::*;
pub(crate) use queue_images::{pull_back_queued, queue_prompt};
mod agents_cmd;
mod catalog_dispatch;
mod effort;
mod output_view;
mod skill_invoke;
mod subagents;
mod theme_cmd;
pub(crate) use btw::*;
pub(crate) use busy_queue::{InterruptNext, SteerTracker};
pub(crate) use catalog_dispatch::dispatch_catalog;
mod export;
pub(crate) use export::*;

/// Ingest an external bridge-stat snapshot into the session's shared quota store.
pub(crate) fn seed_subscription_stats(session: &Session, bstats: &bridge_stats::BridgeStats) {
    for (provider, window, fraction, observed_at) in [
        (
            "codex-cli",
            "five_hour",
            bstats.codex_5h_pct,
            bstats.codex_5h_observed_at,
        ),
        (
            "codex-cli",
            "weekly",
            bstats.codex_weekly_pct,
            bstats.codex_weekly_observed_at,
        ),
        (
            "claude-cli",
            "five_hour",
            bstats.claude_5h_pct,
            bstats.claude_5h_observed_at,
        ),
        (
            "claude-cli",
            "weekly",
            bstats.claude_weekly_pct,
            bstats.claude_weekly_observed_at,
        ),
    ] {
        session.seed_subscription_quota_at(provider, window, fraction, observed_at);
    }
}

/// Populate the usage overlay from the shared, normalized quota store. `pacing` is the router's
/// own per-provider verdict (`Store::subscription_pacing`), quoted rather than re-derived so the
/// overlay and `forge mesh` agree on whether a window is over pace.
pub(crate) fn fill_subscription_pcts(
    overlay: &mut forge_tui::UsageOverlay,
    fractions: &std::collections::HashMap<String, std::collections::HashMap<String, f64>>,
    pacing: &std::collections::HashMap<String, forge_types::SubscriptionPacing>,
    claude_store_age_secs: Option<i64>,
) {
    let stored = |provider: &str, window: &str| {
        fractions
            .get(provider)
            .and_then(|windows| windows.get(window))
            .copied()
    };
    overlay.claude_5h_pct = stored("claude-cli", "five_hour").map(|fraction| fraction * 100.0);
    overlay.claude_weekly_pct = stored("claude-cli", "weekly").map(|fraction| fraction * 100.0);
    overlay.codex_5h_pct = stored("codex-cli", "five_hour").map(|fraction| fraction * 100.0);
    overlay.codex_weekly_pct = stored("codex-cli", "weekly").map(|fraction| fraction * 100.0);
    let go = crate::cli::commands::models::OPENCODE_GO_PROVIDER;
    overlay.opencode_go_5h_pct = stored(go, "five_hour").map(|fraction| fraction * 100.0);
    overlay.opencode_go_weekly_pct = stored(go, "weekly").map(|fraction| fraction * 100.0);
    overlay.opencode_go_monthly_pct = stored(go, "monthly").map(|fraction| fraction * 100.0);
    overlay.claude_rl_age_secs = claude_store_age_secs.filter(|&age| age > 300);
    overlay.pace_notes = ["codex-cli", "claude-cli", go]
        .into_iter()
        .filter(|provider| fractions.contains_key(*provider))
        .map(|provider| {
            let verdict = pacing.get(provider);
            forge_tui::UsagePaceNote {
                provider: provider.trim_end_matches("-cli").to_string(),
                note: forge_mesh::pacing_summary(verdict, None),
                over_pace: verdict
                    .is_some_and(|pacing| pacing.is_over_pace() && !pacing.used_nominal_fallback),
            }
        })
        .collect();
}

/// Synchronize the command palette with the slash token containing the cursor.
pub(crate) fn sync_palette_to_slash_token(app: &mut forge_tui::App) {
    let cursor = app.input_cursor.min(app.input.len());
    let token = forge_tui::slash_token_at(&app.input, cursor)
        .filter(|token| cursor >= token.start && cursor <= token.end);
    match token {
        Some(token) if app.palette.open => {
            app.palette.query = token.name;
            app.palette.clamp();
        }
        Some(token) => app.palette.open_with(&token.name),
        None => app.palette.close(),
    }
}

/// Abort a turn and release any UI prompts that would otherwise hold its task mutex.
pub(crate) fn abort_turn_before_quit(
    turn_handle: &mut Option<tokio::task::JoinHandle<()>>,
    pending: &mut Option<(String, std::sync::mpsc::Sender<forge_tui::ConfirmReply>)>,
    pending_question: &mut Option<std::sync::mpsc::Sender<Vec<forge_types::Answer>>>,
    app: &mut forge_tui::App,
) {
    if let Some(handle) = turn_handle.take() {
        handle.abort();
    }
    *pending = None;
    *pending_question = None;
    app.prompt = None;
    app.clear_question();
}

/// The OS shell used to run a custom statusline command.
pub(crate) fn shell_widget_shell() -> (&'static str, &'static str) {
    #[cfg(windows)]
    return ("cmd", "/C");
    #[cfg(not(windows))]
    ("sh", "-c")
}

/// Emit styled lines to native scrollback when available, otherwise to the app transcript.
pub(crate) fn emit_scrollback(
    tui: Option<&mut forge_tui::Tui>,
    app: &mut forge_tui::App,
    lines: Vec<forge_tui::ScrollbackLine<'static>>,
) {
    match tui {
        Some(tui) if !tui.is_fullscreen() => tui.insert_lines(lines),
        _ => app.push_scrollback(lines),
    }
}

/// Emit plain text to native scrollback when available, otherwise to the app transcript.
pub(crate) fn emit_text(tui: Option<&mut forge_tui::Tui>, app: &mut forge_tui::App, text: &str) {
    match tui {
        Some(tui) if !tui.is_fullscreen() => tui.print_text(text),
        _ => app.push_scrollback_text(text),
    }
}

/// A freshly typed key voids the verdict about the old one; the next discovery re-sets it.
pub(crate) fn clear_key_verdict(provider: &str) {
    if let Ok(store) = crate::open_store() {
        let _ = store.clear_provider_verdict(provider);
    }
}

fn verdict_headline(v: &forge_store::ProviderVerdict) -> &'static str {
    forge_provider::KeyFailure::from_word(&v.status)
        .map_or("Key rejected", forge_provider::KeyFailure::headline)
}

fn verdict_sentence(v: &forge_store::ProviderVerdict) -> String {
    format!(
        "{}: {}.",
        verdict_headline(v),
        v.reason.trim_end_matches('.')
    )
}

/// Every editable setting as `/config` editor rows.
/// What the settings overlay says after saving `path`: the saved line, plus why the expert on
/// call still cannot be used when the save left `[harness.expert]` unusable.
pub(crate) fn config_saved_status(path: &str) -> String {
    let problem = path
        .starts_with("harness.expert")
        .then(|| forge_config::load().ok())
        .flatten()
        .and_then(|config| forge_core::expert_config_problem(&config));
    saved_status_with(path, problem.as_deref())
}

fn saved_status_with(path: &str, problem: Option<&str>) -> String {
    match problem {
        Some(why) => format!("⚠ saved {path}, expert still off: {why}"),
        None => format!("✓ saved {path}"),
    }
}

pub(crate) fn config_editor_rows() -> Vec<forge_tui::SettingRow> {
    let verdicts: std::collections::HashMap<String, forge_store::ProviderVerdict> =
        crate::open_store()
            .ok()
            .and_then(|store| store.provider_verdicts().ok())
            .unwrap_or_default()
            .into_iter()
            .map(|v| (v.provider.clone(), v))
            .collect();
    let mut rows: Vec<forge_tui::SettingRow> = forge_config::known_key_providers()
        .map(|provider| {
            let has_key = forge_config::has_api_key(provider);
            let verdict = verdicts.get(provider).filter(|_| has_key);
            let base_help = format!(
                "API key for {provider}, stored in the OS keyring. Enter to set; empty to remove."
            );
            forge_tui::SettingRow {
                path: format!("key.{provider}"),
                group: "Providers & Keys".to_string(),
                label: format!("{} API key", provider_label(provider)),
                help: Some(match verdict {
                    Some(v) => format!("{} Enter to replace the key.", verdict_sentence(v)),
                    None => base_help,
                }),
                kind: forge_tui::RowKind::Secret,
                value: match verdict {
                    Some(v) => format!("✗ {}", verdict_headline(v)),
                    None if has_key => "● set".to_string(),
                    None => "○ not set".to_string(),
                },
                default: String::new(),
                modified: has_key,
                source: "keyring".to_string(),
            }
        })
        .collect();
    rows.extend(
        forge_config::config_descriptors()
            .into_iter()
            .map(|descriptor| {
                let kind = match descriptor.kind {
                    forge_config::SettingKind::Bool => forge_tui::RowKind::Bool,
                    forge_config::SettingKind::Int => forge_tui::RowKind::Int,
                    forge_config::SettingKind::Float => forge_tui::RowKind::Float,
                    forge_config::SettingKind::List
                    | forge_config::SettingKind::Json
                    | forge_config::SettingKind::Text => forge_tui::RowKind::Text,
                    forge_config::SettingKind::Enum(options) => {
                        forge_tui::RowKind::Enum(options.into_iter().map(str::to_string).collect())
                    }
                };
                forge_tui::SettingRow {
                    path: descriptor.path,
                    group: descriptor.group,
                    label: descriptor.label,
                    help: descriptor.help,
                    kind,
                    value: descriptor.value.display(),
                    default: descriptor.default.display(),
                    modified: descriptor.modified,
                    source: descriptor.source.to_string(),
                }
            }),
    );
    rows.extend(
        forge_config::complex_sections()
            .iter()
            .map(|&section| forge_tui::SettingRow {
                path: section.to_string(),
                group: "Advanced (edit in $EDITOR)".to_string(),
                label: section.to_string(),
                help: Some(forge_config::complex_section_help(section).to_string()),
                kind: forge_tui::RowKind::ReadOnly,
                value: String::new(),
                default: String::new(),
                modified: false,
                source: "config.toml".to_string(),
            }),
    );
    rows
}

/// Probe Claude's current rate limits and record them into the session store. Best-effort; the
/// caller gates it on staleness.
pub(crate) async fn refresh_claude_quota(session: &std::sync::Arc<tokio::sync::Mutex<Session>>) {
    let limits = tokio::task::spawn_blocking(bridge_stats::probe_claude_limits)
        .await
        .unwrap_or_default();
    if !limits.is_empty() {
        let s = session.lock().await;
        for (w, f, resets_at) in limits {
            s.seed_subscription_quota_with_reset(
                "claude-cli",
                &w,
                Some(f * 100.0),
                None,
                resets_at,
            );
        }
    }
}

/// Whether the stored Claude quota is older than `max_age` seconds (or absent).
pub(crate) async fn claude_quota_is_stale(
    session: &std::sync::Arc<tokio::sync::Mutex<Session>>,
    max_age: i64,
) -> bool {
    session
        .lock()
        .await
        .claude_quota_age_secs()
        .is_none_or(|age| age > max_age)
}

/// Sends the turn-complete signal on drop so an aborted turn releases `busy`.
pub(crate) struct DoneGuard(pub(crate) std::sync::mpsc::Sender<u64>, pub(crate) u64);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(self.1);
    }
}

pub(crate) async fn run_chat_tui(
    mock: bool,
    mode: Option<Mode>,
    resume_mode: ResumeMode,
    fullscreen: bool,
    pin: Option<String>,
    first_prompt: Option<String>,
) -> Result<()> {
    use forge_tui::{
        print_banner_direct, App, ChannelPresenter, ConfirmOutcome, InputOutcome, KeyKind, Tui,
        UiMsg,
    };
    use std::time::{Duration, Instant};

    // The vocabulary is built at the first input event, not at start-up (see `tokens`): an idle
    // session never holds its ~45 MB.
    forge_core::tokens::defer_warm_until_input();
    let (tx, rx) = std::sync::mpsc::channel::<UiMsg>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<u64>();

    // Load config once — shared between update check, session build, and TUI config below.
    let tui_config = super::load_config()?;
    crate::startup_trace::mark("chat config loaded");
    // Fire the update check in the background so it never blocks TUI startup.
    // The notification arrives as a Warning in the TUI instead of blocking on a 3s HTTP call.
    // A newer standalone build swaps in (and re-executes) before the terminal is taken over.
    crate::update_auto::on_launch(&tui_config).await;
    let (upd_tx, upd_rx) = std::sync::mpsc::channel::<update_check::UpdateEvent>();
    update_check::spawn_checker(&tui_config, upd_tx.clone());
    if let Some(line) = crate::daemon_failing::current_line() {
        let _ = upd_tx.send(update_check::UpdateEvent::Notice(line));
    }

    // For Picker mode we start a fresh session; the picker fires on the first frame.
    let open_picker_on_start = matches!(resume_mode, ResumeMode::Picker);
    let resume_id = match &resume_mode {
        ResumeMode::Id(id) => Some(id.clone()),
        ResumeMode::Fresh | ResumeMode::Picker => None,
    };
    let tx_mcp = tx.clone(); // clone before tx is moved into ChannelPresenter
    let tx_custom = tx.clone(); // held for the render loop's shell-backed custom-widget refresh

    // Publish this terminal-local session into the shared store's presence table so a
    // remote/Anywhere client sees it (read-only) in the fleet list alongside `forge serve`-hosted
    // sessions — see docs/features/remote-control.md and forge_store::Store::local_live_sessions.
    // Retargeted (below, in the render loop) on every heartbeat tick to the CURRENT session id
    // rather than being set once, because `/new` and `/resume` retarget `session` to a different
    // id without this function returning. Store-open failure degrades to a silent no-op
    // (`store: None`) rather than blocking chat on a presence feature that is read-only anyway.
    // `[remote] publish_local_sessions` is the opt-OUT: on by default, since this publishes only
    // read-only presence for a session the shared store already holds.
    //
    // A resumed session is claimed NOW, ahead of the session build, which on a large transcript
    // takes seconds. A daemon restarting in that window restored the session into its own fleet
    // and ended up driving it beside this terminal, because no claim existed yet to stop it.
    let local_presence = LocalPresenceGuard::new(
        tui_config
            .remote
            .publish_local_sessions
            .then(|| crate::open_store().ok().map(Arc::new))
            .flatten(),
    );
    crate::startup_trace::mark("presence guard");
    let prior_unclean_exit = resume_id
        .as_deref()
        .is_some_and(|id| local_presence.retarget(id));

    // Inline-mode banner: print BEFORE ratatui creates the inline viewport so the terminal's own
    // line-ending handling clears the full row width. ratatui's draw_lines_over_cleared uses
    // old.diff(&new) which skips default-style cells at cols 42+ (empty == empty in the diff),
    // leaving old terminal content visible to the right of the 42-char logo when the terminal has
    // prior content (e.g. Claude Code hook output). Full-screen has no scrollback; banner goes
    // into the transcript log after Tui::new().
    if matches!(resume_mode, ResumeMode::Fresh) && !fullscreen {
        print_banner_direct();
    }
    // Mouse capture (full-screen wheel scroll) is opt-in: it disables native click-drag text
    // selection, so it stays off unless the user enables `[tui] mouse_capture`.
    let mouse_capture = tui_config.tui.mouse_capture;
    // The theme is resolved once, before the first draw or scrollback insert.
    forge_tui::theme::init(&tui_config.tui);
    let mut tui = Tui::new(fullscreen, mouse_capture, tui_config.keybinds.clone())
        .context("initializing TUI")?;
    crate::startup_trace::mark("terminal initialised");
    let mut app = App::default();
    app.fullscreen = fullscreen;
    app.queue_visible = true;
    app.session_strip.enabled = tui_config.tui.session_strip;
    app.sidebar.enabled = tui_config.tui.sidebar;
    app.fold_tool_groups = tui_config.tui.fold_tool_groups;
    app.apply_tui_prefs(&tui_config.tui);
    for (action, text) in tui_config.keybinds.invalid_sequences() {
        app.note(&format!(
            "⚠ key sequence `{action}`: `{text}` can never fire — it needs two or more steps, a first step with Ctrl or Alt, and a leader for <leader>"
        ));
    }
    app.transcript_follow = true;
    // Wire statusline config from the loaded config.
    app.statusline_config = tui_config.statusline.clone();
    app.keybinds = tui_config.keybinds.clone();
    for (action, key) in forge_tui::keybinds::invalid_binds(&app.keybinds) {
        app.note(&format!(
            "⚠ keybind `{action}`: `{key}` is not a valid key name — use a single key plus ctrl/alt/shift flags"
        ));
    }
    // Full-screen shows its welcome as a state of the empty transcript, so nothing is pushed into
    // the log. The inline welcome was already printed directly to stdout above.

    // The terminal is live from here on: the session (store, keyring, provider catalog, skills,
    // MCP) comes up behind a spinner instead of in front of a blank screen. Warm, that phase is a
    // few hundred milliseconds; on a cold page cache it is seconds, and a blank terminal for
    // seconds reads as a hang.
    let session = {
        app.loading = Some("starting session…");
        tui.draw(&app);
        crate::startup_trace::mark("first frame drawn");
        let pin_for_status = pin.clone();
        let build = build_session_with(
            Box::new(ChannelPresenter::new(tx)),
            mock,
            mode,
            resume_id,
            pin,
            true, // suppress initial "reconnecting" announce; re-announce fires after connect_active
        );
        tokio::pin!(build);
        let mut ticker = tokio::time::interval(Duration::from_millis(80));
        let session = loop {
            tokio::select! {
                built = &mut build => break built?,
                _ = ticker.tick() => {
                    app.tick = app.tick.wrapping_add(1);
                    while let Ok(msg) = rx.try_recv() {
                        match msg {
                            UiMsg::Event(e) => app.apply(e),
                            UiMsg::Permission { reply, .. } => {
                                let _ = reply.send(ConfirmOutcome::Deny.into());
                            }
                            UiMsg::Question { reply, .. } => {
                                let _ = reply.send(Vec::new());
                            }
                            UiMsg::ExpertAnswer { applied, .. } => {
                                let _ = applied.send(false);
                            }
                        }
                    }
                    tui.draw(&app);
                }
            }
        };
        app.loading = None;
        crate::startup_trace::mark("session built");
        if let Some(pinned) = pin_for_status.filter(|p| p.contains("::") && !p.contains(',')) {
            app.apply(forge_tui::PresenterEvent::Routing {
                tier: "pinned".to_string(),
                model: forge_provider::normalize_model_id(&pinned).into_owned(),
                rationale: "pinned by --model".to_string(),
                effort: None,
            });
        }
        session
    };
    // Grab the MCP connect-done receiver before moving the session into the Arc. When the
    // background connect_active() completes, re-announce so the TUI shows connected/failed
    // state rather than the "reconnecting" placeholder from the initial announce.
    let mcp_done_rx = session.mcp_connect_done();
    // Held by this loop for the life of the process: prompts typed while a turn runs go in here as
    // well as into `queued_prompts`, so the running turn can pick them up at its next boundary.
    let steer = session.steer_handle();
    let session = std::sync::Arc::new(tokio::sync::Mutex::new(session));
    if !mock {
        // A terminal session can list and message its peers through a running daemon; the tools
        // are only offered when one answers, so the model is never handed a tool that cannot
        // work. The probe builds an HTTP client and talks to the daemon, which held the first
        // frame of the composer back by tens of milliseconds, so it settles beside it: the
        // tools join the session as soon as the answer is in, well before anyone has typed a
        // first prompt.
        let probe_session = session.clone();
        tokio::spawn(async move {
            if crate::fleet_peers::HttpFleet::reachable().await {
                probe_session
                    .lock()
                    .await
                    .set_fleet_messaging(Some(std::sync::Arc::new(
                        crate::fleet_peers::HttpFleet::local(),
                    )));
                probe_session
                    .lock()
                    .await
                    .set_control_host(Some(std::sync::Arc::new(
                        crate::control_http::HttpControl::local(),
                    )));
            }
        });
        crate::cli::commands::models::follow_catalog(&session);
    }
    if let Some(mut rx) = mcp_done_rx {
        let s = session.clone();
        let tx2 = tx_mcp;
        tokio::spawn(async move {
            // Wait until connect_active() signals done (or 30s watchdog).
            let _ = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    if *rx.borrow() {
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
            let status = s.lock().await.mcp_status();
            if !status.is_empty() {
                let _ = tx2.send(UiMsg::Event(forge_tui::PresenterEvent::McpStatus(status)));
            }
        });
    }

    // Seed the mesh subscription quota at startup so routing + the overlays reflect usage from
    // outside Forge. Codex comes from its rollout files (fresh); claude's stale cache is only a
    // weak fallback — the background probe below fetches claude's CURRENT 5h+weekly utilisation
    // (via the `claude --debug` rate-limit headers) so the store is live within a few seconds.
    // Skipped entirely under `--mock`: it's documented as the offline/deterministic provider, and
    // `refresh_claude_quota` spawns the REAL `claude` CLI as a subprocess — a real network call
    // with real side effects, not something "offline" should ever trigger.
    if !mock {
        // bridge_stats::fetch recursively scans ~/.claude/projects/**/*.jsonl — on a slow FS (WSL
        // /mnt, a huge history) that can stall the first frame. Run it in a background task;
        // the quota overlay refreshes on its own cadence so the numbers fill in within seconds.
        tokio::spawn({
            let s = session.clone();
            async move {
                if let Ok(bstats) = tokio::task::spawn_blocking(bridge_stats::fetch).await {
                    let sess = s.lock().await;
                    seed_subscription_stats(&sess, &bstats);
                }
            }
        });
        // A pinned session never routes on quota (a pin bypasses mesh selection), so the probe could
        // only cost it a real model turn and a `claude` process beside its first prompt.
        let pinned = {
            let s = session.lock().await;
            s.prewarm_pinned_bridge();
            s.pinned_model().is_some()
        };
        if !pinned && claude_quota_is_stale(&session, 300).await {
            tokio::spawn({
                let s = session.clone();
                async move { refresh_claude_quota(&s).await }
            });
        }
    }

    crate::startup_trace::mark("background startup tasks spawned");
    let session_workspace = session.lock().await.workspace_root().to_path_buf();
    // Statusline metadata must describe the resumed session workspace, not the
    // directory from which the launcher happened to start.
    app.watch_git_location(session_workspace.clone());
    let project = forge_config::project_initialization(&session_workspace);
    app.set_project_initialized(project.initialized);
    workspace_menu::non_git_hint(&mut app, &session_workspace);
    {
        let s = session.lock().await;
        app.temper = s.temper().label().to_string();
        app.effort = s.pinned_effort();
    }

    // Populate the command palette from the skill catalog the session already loaded in
    // build_session_with — avoids a second disk scan of all skill/command dirs.
    let catalog: Arc<forge_skills::Catalog> = {
        let s = session.lock().await;
        // Reuse the Arc the session holds; fall back to a fresh load only if missing.
        s.skills().cloned().unwrap_or_else(|| {
            Arc::new(forge_skills::Catalog::load(&forge_config::command_sources()))
        })
    };
    app.palette.extra = catalog
        .entries()
        .iter()
        .map(|e| forge_tui::PaletteEntry {
            name: e.name.clone(),
            desc: if e.is_skill {
                format!("{}  (skill)", e.description)
            } else {
                e.description.clone()
            },
            // File-based commands/skills take freeform input; `argument-hint:` (or declared
            // args) is the only usage hint they have.
            usage: if e.hint.is_empty() {
                String::new()
            } else {
                format!("/{} {}", e.name, e.hint)
            },
        })
        .collect();
    for w in catalog.warnings() {
        app.note(&format!("⚠ {w}"));
    }
    // `hint_workspace` and `hint_rules` are what a permission prompt needs to say whether `forge
    // trust` would spare it. The session is locked by the turn while a prompt is open, so they are
    // read once, here, under the lock this read takes anyway.
    let (trust_project, hint_workspace) = {
        let s = session.lock().await;
        (s.commands_trust_project(), s.workspace_root().to_path_buf())
    };
    let hint_rules = tui_config.permission_rules();
    // Git attribution: install the commit hook up front when enabled (the session keeps the
    // hook's model file current itself, before every model request).
    maybe_install_git_hook(&tui_config);
    // SessionStart (`startup`, or `resume` for a reopened conversation); never holds the lock
    // while the hooks run.
    forge_core::hooks_session::fire_session_start_shared(&session, None).await;
    crate::startup_trace::mark("session-start hooks fired");
    let sid = session.lock().await.session_id().to_string();
    // A fresh session is claimed here; a resumed one already was, and this is then a no-op.
    local_presence.retarget(&sid);
    if prior_unclean_exit {
        app.note(&format!("⚠ {}", forge_core::UNCLEAN_EXIT_NOTICE));
    }

    // On a resumed session (`--continue` / `--resume <id>`): render the FULL prior transcript into
    // scrollback (the user sees the entire original conversation, even the parts compaction folded
    // away from the model's view), then a separator marking where new input begins.
    let mut offer_resume_choice = false;
    {
        let mut s = session.lock().await;
        // Spend and token counters live on the `Cost` event, which is only emitted once a turn
        // ENDS. Without this a resumed session showed "untracked" and empty counters until its
        // first turn completed in the new process — minutes of the statusline saying the session
        // had cost nothing while the store knew otherwise, which reads exactly like restarting
        // wiped the spend. The totals were always persisted; only the display started at zero.
        s.emit_restored_totals();
        let (items, total) = s.replay_items_tail(REPLAY_TAIL_MESSAGES);
        if !items.is_empty() {
            let sid8: String = s.session_id().chars().take(8).collect();
            app.replay_history(&items);
            let restored = s.restored_turn_state();
            app.seed_restored_turn_state(restored.last_stop_reason, restored.model);
            let label = if total > REPLAY_TAIL_MESSAGES {
                format!(
                    "— resumed session {sid8} (showing the last {REPLAY_TAIL_MESSAGES} of {total} messages) —"
                )
            } else {
                format!("— resumed session {sid8} ({total} messages) —")
            };
            app.push_resume_separator(&label);
            // Restore the on-screen view (activity panel, viewer, scroll) saved on the last turn,
            // so resume reopens exactly where the user left off.
            if let Some(json) = s.view_snapshot() {
                app.restore_view_json(&json);
            }
            // If this session was compacted, the model only sees a summary. Offer the choice.
            offer_resume_choice = s.was_compacted();
        }
    }

    // For bare `--resume` (Picker mode): open the session picker on the first frame so the user
    // can choose which session to reattach to. Otherwise, if we resumed a previously-compacted
    // session, ask whether to continue compacted or reload the full history into the model's view.
    if open_picker_on_start {
        if let Err(error) = open_sessions_picker(&mut app, "") {
            app.note(&format!("⚠ could not list sessions: {error:#}"));
        }
    } else if offer_resume_choice {
        open_resume_choice_picker(&mut app);
    }

    // Project-scope commands/skills can steer the model; their first use this session is gated
    // unless trusted. Re-running a gated command confirms it (its name lands here).
    let mut armed_project: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut busy = false;
    // Each turn gets a monotonic generation; the abort handle lets Esc interrupt it (RFC
    // session-management). The current gen gates the done-signal so an aborted turn's late
    // signal is ignored once a new turn has started.
    let mut turn_gen: u64 = 0;
    // Generation of the last auto-compact turn; prevents re-firing before a new user turn updates
    // context_tokens (compact's own Cost event still reflects the old full-context size).
    let mut last_auto_compact_gen: u64 = 0;
    let mut turn_handle: Option<tokio::task::JoinHandle<()>> = None;
    // `/loop` state: when set, each completed turn of this generation is re-run until the model
    // signals completion or the iteration cap is hit.
    let mut loop_state: Option<LoopState> = None;
    // `/goal` state: mirrors `loop_state`, driven off the tracked task plan instead of a sentinel.
    let mut goal_state: Option<GoalState> = None;
    let mut pending: Option<(String, std::sync::mpsc::Sender<forge_tui::ConfirmReply>)> = None;
    let mut pending_question: Option<std::sync::mpsc::Sender<Vec<forge_types::Answer>>> = None;
    // `/duel`: the background task writes its finished report + still-alive worktree guards here
    // (it can't return a value through `turn_handle`, a `JoinHandle<()>`); the done-signal drain
    // below takes it and opens the picker. `duel_state` then holds it across picker frames until
    // the user picks a winner (merge) or cancels (Esc discards every candidate).
    let pending_duel: Arc<std::sync::Mutex<PendingDuel>> = Arc::new(std::sync::Mutex::new(None));
    let mut duel_state: PendingDuel = None;
    let pending_pr: PrSlot = Arc::new(std::sync::Mutex::new(None));
    // Lens filter set by `/assay --only`/`--skip`; consumed when the AssayChoice picker resolves.
    let mut assay_lenses: Vec<forge_types::FindingCategory> = Vec::new();
    // Scope set by `/assay --diff/--branch/--since/<path>`; consumed when picker resolves.
    let mut assay_scope: forge_types::AssayScope = forge_types::AssayScope::Repo;
    // Baseline for the spinner: deriving the tick from elapsed time keeps the animation
    // speed independent of the loop frequency (one frame per 60ms, exactly as before).
    let mut busy_since = Instant::now();

    let project_cwd = session_workspace.clone();
    if tui_config.project.auto_initialize
        && !forge_config::project_initialization(&project_cwd).initialized
        && !forge_config::project_auto_setup_attempted(&project_cwd)
    {
        let _ = forge_config::mark_project_auto_setup_attempted(&project_cwd);
        app.note("⚙ Setting up Forge for this project automatically…");
        turn_gen += 1;
        let (prompt, guidance, tier) = project_setup_turn();
        turn_handle = Some(spawn_turn_with(
            prompt,
            guidance,
            tier,
            &session,
            &done_tx,
            turn_gen,
            &mut app,
            &mut busy,
            &mut busy_since,
        ));
    }
    // Fixed epoch for idle animations (effort slider rainbow, etc.): unlike busy_since this
    // never resets, so idle animations always have a monotonically increasing tick.
    let anim_epoch = Instant::now();
    crate::startup_trace::mark("entering the input loop");
    // Receivers for overlay background loads (mesh/usage open instantly; data fills in async).
    let mut mesh_load_rx: Option<tokio::sync::oneshot::Receiver<Option<forge_tui::MeshOverlay>>> =
        None;
    let mut usage_load_rx: Option<tokio::sync::oneshot::Receiver<bridge_stats::BridgeStats>> = None;
    let mut anywhere_driver = anywhere_menu::AnywhereMenuDriver::new(mock);
    let mut notes_driver = notes_menu::NotesMenuDriver::new();
    let mut pane_host = panes::PaneHost::new();
    let mut ide_slot: Option<crate::ide_host::IdeHost> = None;
    let mut run_menu_driver = run_menu::RunMenuDriver::new();
    let mut import_driver = import_menu::ImportMenuDriver::new();
    let mut issues_driver = issues_menu::IssuesMenuDriver::new();
    let mut queue_driver = queue_menu::QueueMenuDriver::new();
    let mut ship_driver = ship_menu::ShipMenuDriver::new();
    let mut ci_driver = ci_menu::CiMenuDriver::new();
    let mut agents_driver = agents_menu::AgentsMenuDriver::new(mock);
    // `/voice`: the real system resources (recorder thread, download/transcribe channels) live
    // here, loop-local — NOT on `App`, which stays `Clone + Default` and only holds the
    // rendering-facing `VoiceOverlay`. See `apply_voice_start`/`start_voice_transcribe`.
    let mut voice_handle: Option<forge_voice::RecordingHandle> = None;
    let mut voice_model_path: Option<std::path::PathBuf> = None;
    let mut voice_download_progress_rx: Option<tokio::sync::watch::Receiver<(u64, Option<u64>)>> =
        None;
    let mut voice_download_done_rx: Option<
        tokio::sync::oneshot::Receiver<std::result::Result<forge_voice::RecordingHandle, String>>,
    > = None;
    let mut voice_transcript_rx: Option<
        tokio::sync::oneshot::Receiver<forge_voice::Result<String>>,
    > = None;
    // Wall-clock start of the current recording, for the `mm:ss` elapsed label (mirrors
    // `busy_since`/`turn_elapsed_secs`).
    let mut voice_started_at: Option<Instant> = None;
    // When set, the voice overlay's error card auto-closes at this instant (also dismissible by
    // any keypress — see the modal key handling below).
    let mut voice_error_until: Option<Instant> = None;
    // Wall-clock press time of the voice chord, for the push-to-talk tap-vs-hold decision
    // (`voice_is_hold`). Only meaningful between a `KeyKind::ToggleVoice` press and its matching
    // `InputEvent::KeyUp` release.
    let mut voice_press_at: Option<Instant> = None;
    // True while the kitty keyboard protocol's event-type reporting is pushed for push-to-talk
    // (see `Tui::push_voice_ptt`) — gates whether `Tui::pop_voice_ptt` is safe to call.
    let mut voice_ptt_active = false;
    // Remote control (`/remote`): when `Some`, a browser can drive the session. The handle owns
    // the server task + the snapshot channel + the input queue; we broadcast a snapshot each
    // dirty frame and drain inputs to inject them like local keystrokes.
    let mut remote: Option<remote::RemoteControl> = None;
    // The session id for remote snapshots — refreshed via `try_lock` in the loop (never blocking:
    // a busy turn parked in a permission/question prompt holds `session`'s lock for the ENTIRE
    // turn, and this id practically never changes mid-turn anyway, so a stale reuse costs nothing).
    let mut cached_session_id = session.lock().await.session_id().to_string();
    let mut cached_model_pinned = session.lock().await.pinned_model().is_some();
    let mut child_feed = child_view::ChildFeed::new(session.lock().await.store.clone());
    // The store seam behind the remote server's `GET /api/history` scrollback pagination
    // (docs/features/remote-control.md §2b): reads persisted transcript pages for whatever
    // session id the latest snapshot carries (it follows `/new`/resume automatically). A
    // closure so `remote.rs` needn't depend on forge-store.
    let remote_history: remote::HistoryProvider = {
        let store = session.lock().await.store.clone();
        std::sync::Arc::new(
            move |sid: &str, before: Option<i64>, limit: usize, include_tools: bool| {
                // Every page measures `elapsed_ms` from the SAME zero point (the session's first
                // visible row), so a scrubber's timeline doesn't shift as older pages load — and
                // the epoch is computed over the same row set the page returns, so opting into
                // tool rows can't slide it either.
                let epoch = store
                    .history_epoch_with(sid, include_tools)
                    .unwrap_or_default();
                store
                    .load_history_page_with(sid, before, limit, include_tools)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| map_history_row(r, epoch))
                    .collect()
            },
        )
    };
    // Mirrors `Session::pinned_tier` so tier_up/tier_down can read + update it WITHOUT the session
    // lock — `spawn_turn_with`'s task holds that lock for the entire turn (every provider
    // round-trip, every tool call), not just during a permission/question prompt, so `try_lock`
    // fails almost the whole time a turn is busy. The session-side field is still updated (via a
    // fire-and-forget spawn) so it stays correct for anything else that reads it directly.
    let mut local_pinned_tier: Option<forge_types::TaskTier> = None;
    // Models the user has explicitly skipped via Ctrl+K DURING THE CURRENT prompt's retry chain —
    // reset the moment a genuinely new prompt is submitted (not on a skip-triggered retry).
    // `bench_for`'s cooldown is time-based and can expire mid-chain if the user cycles through
    // several models; this set makes the exclusion last exactly as long as the user is still
    // retrying the same request, independent of how much real time that takes.
    let mut skip_model_excludes: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    // Last-spawned time per shell-backed custom statusline widget (keyed by its command string —
    // see `StatuslineWidget::Custom`), so the refresh loop below spawns each on its own cadence
    // instead of every frame.
    let mut custom_widget_last_run: std::collections::HashMap<String, Instant> =
        std::collections::HashMap::new();
    let session_started = Instant::now();
    let mut notifier = notify::Tracker::new(tui_config.notifications.clone())
        .with_invite(!forge_config::install_notice_seen(notify::INVITE_NOTICE));
    let mut statusline_sched = statusline_command::Scheduler::default();
    // Only redraw when state actually changed: idle frames cost nothing and the whole
    // conversation isn't rebuilt 16×/sec for no reason.
    let mut dirty = true;
    let mut quit = false;
    let mut restart_after_exit = false;
    // Drives the input-cursor blink. The cursor stays solid while the user is actively typing and
    // only begins a calm blink after a short idle gap (like Claude Code) — measured from the last
    // input event, so it never flickers mid-keystroke.
    let mut last_input_at = std::time::Instant::now();
    // ↑/↓ prompt history. Seeded from the store so it survives closing the session: this
    // session's own prompts, preceded by recent prompts from other sessions in this workspace.
    // Every prompt is recorded the moment it is submitted, idle or busy (`PromptHistory`).
    let mut prompt_history = forge_tui::PromptHistory::new({
        let s = session.lock().await;
        s.store
            .recent_user_prompts(
                s.session_id(),
                &session_workspace.display().to_string(),
                PROMPT_HISTORY_LIMIT,
            )
            .unwrap_or_default()
    });
    // The prompt of the turn currently running (or last run), so `tier_up`/`tier_down` can abort
    // and re-run it at the shifted routing tier. Set whenever a plain user turn is spawned.
    let mut last_prompt: Option<String> = None;
    // Prompts typed while a turn is running, queued to run one-per-turn after it finishes
    // (like Claude Code / aider). An interrupt cancels only the active response; queued user work
    // remains valid and starts immediately under a fresh generation.
    let mut queued_prompts: Vec<String> = Vec::new();
    // Command lines the loop must run through the remote-prompt dispatch path next iteration:
    // `(line, from_queue)`. A busy-typed `/btw` runs now (`false`); a queued command popped at a
    // turn boundary runs idle (`true`). Never fed to the model as text.
    // `forge chat "prompt"` enters as a queued line: it dispatches like typed input once the loop
    // runs, and waits behind the automatic project-setup turn when that started first.
    let mut local_lines: Vec<(String, bool)> =
        first_prompt.into_iter().map(|p| (p, true)).collect();
    // A queued command just ran (or an interrupt left one at the head): keep draining the queue
    // once the loop is idle, so one command cannot strand the prompts queued behind it.
    let mut pump_queue = false;
    let mut steer_tracker = SteerTracker::default();
    // Rate-limits the idle session-heartbeat check — the render loop iterates far more often than
    // this needs to be re-checked (turn-end already checks it immediately).
    let mut last_heartbeat_check = std::time::Instant::now();
    // Last heartbeat-store error already shown to the user; a persistent failure should not
    // append the same warning on every periodic check.
    let mut last_heartbeat_error: Option<String> = None;
    // Identity of the currently pending permission/question prompt, bumped every time a new one
    // is installed. Broadcast as `Snapshot::prompt_seq`; remote Allow/Answer must echo it back,
    // and a mismatch is ignored — a stale tap can never approve a prompt it never saw.
    let mut prompt_seq: u64 = 0;
    // Remote-facing notices (`Snapshot::notes`, bounded): feedback for inputs the remote drain
    // can't fully honor (e.g. `/remote` typed on the phone, stale answers).
    let mut remote_notes: Vec<String> = Vec::new();
    // Keystrokes injected by remote clients (`RemoteInput::Key` + synthesized overlay commits),
    // drained at the HEAD of the local key loop so they run through the exact same code path a
    // local keystroke takes — identical modal routing, identical `DispatchOutcome` handling.
    let mut remote_keys: std::collections::VecDeque<forge_tui::KeyKind> =
        std::collections::VecDeque::new();
    // The last `/copy` payload while remote is on (`Snapshot::copy_text`), so the PHONE can copy
    // the text to its own clipboard — the host clipboard is unreachable from there. Cleared on
    // the next remote prompt, like `remote_notes`.
    let mut remote_copy_text: Option<String> = None;
    // Text files uploaded via POST /api/upload, waiting to ride the next remote prompt as
    // `@path` mentions (images go straight to `Session::attach_images` instead).
    let mut remote_attach_mentions: Vec<String> = Vec::new();
    // Change-only broadcast: the last snapshot actually sent + its revision. While busy the loop
    // spins every 16ms; without this compare every iteration pushed an identical frame to every
    // connected browser (~60 frames/s of JSON for nothing).
    let mut last_remote_snap: Option<remote::Snapshot> = None;
    let mut remote_stream_pacer = remote::StreamPacer::default();
    let mut remote_project_init = forge_config::ProjectInitCache::default();
    let mut remote_revision: u64 = 0;
    // Runtime failure from the loopback remote server, shown once after its URL was published.
    let mut remote_server_error_seen: Option<String> = None;
    // One long-lived clipboard for mouse-selection copies (see `copy_selection`). Created once so
    // arboard keeps the X11/Wayland selection alive and never logs a "dropped" warning to the TUI.
    let mut clipboard: Option<arboard::Clipboard> = arboard::Clipboard::new().ok();

    struct ObserverState {
        session_id: String,
        store: std::sync::Arc<forge_store::Store>,
        last_event_id: i64,
        last_poll: std::time::Instant,
    }
    let mut observer: Option<ObserverState> = None;

    // Coarse liveness heartbeat for `local_presence` (a killed terminal never runs its Drop
    // cleanup, so the read side ages a session out once its heartbeat goes stale — see
    // `forge_store::LOCAL_PRESENCE_STALE_SECS`). Ticks on a timer AND immediately on any busy-state
    // edge, so a remote client sees "now busy"/"now idle" promptly instead of waiting out the
    // full interval.
    let mut local_presence_last_touch = std::time::Instant::now();
    let mut local_presence_last_busy: Option<bool> = None;
    // The installed binary was replaced under this process (a deploy). Said once, so the user
    // knows this session still runs the build it started with.
    let mut upgrade_noted = false;
    const LOCAL_PRESENCE_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(20);

    // Session workspace is a live binding: `/new` and `/resume` retarget it in place while this
    // render loop and any remote clients remain alive.
    let remote_workspace = session.lock().await.workspace_binding();

    // Draw the first frame before the (possibly slow) auto-start below, so `[remote] auto =
    // "anywhere"` — which waits on a public tunnel to come up — doesn't leave the terminal blank.
    tui.draw(&app);
    std::thread::spawn(forge_tui::prewarm_highlighter);

    // Default-on remote control: when `[remote] auto` is configured, start the server at chat
    // startup so the session is reachable from a phone/browser without typing `/remote` first.
    if let Some(auto) = tui_config.remote.startup_exposure() {
        toggle_remote(
            &mut remote,
            &mut app,
            &mut tui,
            auto.into(),
            &tui_config.remote,
            remote_history.clone(),
            &remote_workspace,
        )
        .await?;
        // A (re)started server begins from a fresh watch channel — drop the dedup state so the
        // first frame is always broadcast even if the app state hasn't changed since the last
        // server's final snapshot.
        last_remote_snap = None;
    }

    // The fleet control channel: a token-gated loopback server the Anywhere daemon proxies the
    // phone/desktop apps into, so a terminal chat is DRIVABLE from them and not merely listed
    // read-only. Deliberately separate from `/remote` above — that is the user's own channel and
    // toggling it must not take the apps' one down with it (and vice versa) — and always loopback,
    // whatever exposure `/remote` is using. Opt-out via `[remote] interactive_local_sessions`.
    //
    // Nothing is announced in scrollback: this opens on every chat, and a connect banner on every
    // startup would be noise for a channel the user never types a URL for. Failure is silent for
    // the same reason presence failure is — the session keeps working, it is just read-only in the
    // apps, exactly as it was before this existed.
    let mut fleet_control: Option<remote::RemoteControl> = None;
    if tui_config.remote.interactive_local_sessions && local_presence.store.is_some() {
        match remote::start(
            remote::Exposure::Local,
            None,
            Some(remote_history.clone()),
            Some(&remote_workspace),
        ) {
            Ok(rc) => {
                local_presence.publish_control_url(rc.url.url.clone());
                fleet_control = Some(rc);
                last_remote_snap = None;
            }
            Err(error) => {
                tracing::warn!(%error, "fleet control channel unavailable; session stays read-only in the apps");
            }
        }
    }

    let mut echo_pending: Option<std::time::Instant> = None;
    while !quit {
        let iter_started = forge_tui::perf::enabled().then(std::time::Instant::now);
        if local_presence_last_busy != Some(busy)
            || local_presence_last_touch.elapsed() >= LOCAL_PRESENCE_HEARTBEAT
        {
            local_presence_last_busy = Some(busy);
            local_presence_last_touch = std::time::Instant::now();
            // Touch FIRST, unconditionally: this is the fleet-liveness heartbeat, and it must keep
            // firing during a busy turn or the session ages out of the Anywhere fleet mid-work
            // (`forge_store::LOCAL_PRESENCE_STALE_SECS` = 60s). `spawn_turn_with`'s task holds the
            // session lock for the ENTIRE turn, so the `try_lock` below fails almost the whole time
            // a turn runs — gating the touch on it (as this once did) meant a session actively
            // working stopped heartbeating and vanished from the phone/desktop apps after a minute.
            // `touch` needs no session lock: `LocalPresenceGuard` tracks the current id itself.
            local_presence.touch(busy);
            if !upgrade_noted && forge_types::self_exe::running_binary_replaced() {
                upgrade_noted = true;
                dirty = true;
                app.note(
                    "ℹ forge was upgraded on disk while this session was running. It keeps the \
                     build it started with, and so do the tools it launches; restart the chat \
                     (`forge chat --resume`) to pick up the new one.",
                );
            }
            // Retarget only needs the lock, and only to catch a `/new`/`/resume` id change — a
            // between-turns action, so a busy turn failing `try_lock` here loses nothing: the id it
            // would read is the one already tracked.
            if let Ok(s) = session.try_lock() {
                let current_id = s.session_id().to_string();
                drop(s);
                local_presence.retarget(&current_id);
            }
        }
        if let Some(obs) = &mut observer {
            if obs.last_poll.elapsed() >= std::time::Duration::from_millis(50) {
                obs.last_poll = std::time::Instant::now();
                if let Ok(events) = obs
                    .store
                    .live_events_after(&obs.session_id, obs.last_event_id)
                {
                    for (id, json) in events {
                        obs.last_event_id = id;
                        if let Ok(ev) =
                            serde_json::from_str::<crate::live_observer::LiveEvent>(&json)
                        {
                            if let Some(pe) = crate::live_observer::live_event_to_presenter(ev) {
                                app.apply(pe);
                                dirty = true;
                            }
                        }
                    }
                }
            }
        }

        // The branch can change under a running session (the agent's checkout, or one in another
        // terminal); the statusline re-reads `.git/HEAD` itself, at most every two seconds. The
        // workspace itself moves when the resume picker or `/resume` switches sessions.
        let moved = remote_workspace
            .read()
            .is_ok_and(|workspace| app.follow_git_workspace(&workspace));
        if moved || app.refresh_git_location(std::time::Instant::now()) {
            dirty = true;
        }

        // Session heartbeats: turn-end already checks immediately (below); this coarse periodic
        // check catches a heartbeat coming due while the session just sits idle.
        if last_heartbeat_check.elapsed() >= std::time::Duration::from_secs(5) {
            last_heartbeat_check = std::time::Instant::now();
            if report_heartbeat_delivery(
                try_deliver_due_heartbeats(
                    &session,
                    &mut queued_prompts,
                    &mut app,
                    &mut last_prompt,
                    &done_tx,
                    &mut turn_gen,
                    &mut turn_handle,
                    &mut busy,
                    &mut busy_since,
                ),
                &mut app,
                &mut last_heartbeat_error,
            ) {
                dirty = true;
            }
        }

        // A goal paused on a spent subscription window continues once the window has reset.
        if turn_handle.is_none() && !busy {
            let now = jiff::Timestamp::now().as_second();
            if let Some(DispatchOutcome::StartGoal {
                prompt,
                goal,
                gates,
                max_tokens,
                max_minutes,
            }) = goal_envelope::auto_resume(&session, &mut app, now).await
            {
                turn_gen += 1;
                goal_state = Some(GoalState::begin(
                    &mut app,
                    turn_gen,
                    goal,
                    gates,
                    max_tokens,
                    max_minutes,
                ));
                app.note("🎯 goal started — Esc to stop");
                arm_run_budget(&session, goal_state.as_ref().map(|s| &s.budget));
                turn_handle = Some(spawn_turn_with(
                    prompt,
                    vec![GOAL_GUIDANCE.to_string()],
                    Some(forge_types::TaskTier::Complex),
                    &session,
                    &done_tx,
                    turn_gen,
                    &mut app,
                    &mut busy,
                    &mut busy_since,
                ));
                dirty = true;
            }
        }

        // Tick the elapsed-time counter at 1 Hz during a running turn (it shows whole seconds)
        // and redraw only when it changes, instead of forcing a full repaint every 16 ms. This
        // runs for the whole turn, not just while the activity viewer is open, because the
        // statusline's throughput meter has to be able to STOP claiming a rate once generation
        // pauses for a tool call — streamed deltas drive the redraw while text is arriving, but
        // nothing drives one when the stream goes quiet.
        if busy {
            let new_elapsed = busy_since.elapsed().as_secs();
            if new_elapsed != app.turn_elapsed_secs {
                dirty = true;
            }
        }
        if child_feed.poll(&mut app) {
            dirty = true;
        }
        if std::mem::take(&mut app.ide_requested) {
            crate::ide_host::open_from_chat(&mut ide_slot, &mut app, &mut tui);
            dirty = true;
        }
        if dirty {
            app.busy = busy;
            app.set_autonomy_chips(
                goal_state.as_ref().map(|g| g.iter),
                loop_state.as_ref().map(|l| l.iter),
            );
            if busy {
                app.turn_elapsed_secs = busy_since.elapsed().as_secs();
            }
            tui.draw(&app);
            dirty = false;
            if let Some(read_at) = echo_pending.take() {
                forge_tui::perf::record(forge_tui::perf::Metric::Echo, read_at.elapsed());
            }
        }

        // Drain *all* buffered keystrokes this iteration. Reading one per frame throttled
        // input. Remote-injected keys (queued by the remote drain below, processed here on the
        // next iteration) come FIRST so an overlay commit (cursor move + synthesized Enter)
        // can't be interleaved by local typing — then the terminal's own events.
        let mut input_handled = false;
        while let Some((ev, ev_remote)) = next_input_event(&mut remote_keys, &mut tui)? {
            set_remote_origin(ev_remote);
            // Checked here, when the key is consumed, because the menu may have been opened at
            // the keyboard after the key was queued: a remote key never drives a host-only menu.
            if ev_remote && host_only_modal_open(&app) {
                continue;
            }
            dirty = true;
            input_handled = true;
            if iter_started.is_some() {
                echo_pending.get_or_insert_with(std::time::Instant::now);
            }
            // Any input counts as activity: hold the cursor solid and restart the idle timer, so
            // the blink only resumes once typing pauses.
            last_input_at = std::time::Instant::now();
            forge_core::tokens::warm_now();
            app.cursor_hidden = false;
            if matches!(ev, forge_tui::InputEvent::Key(KeyKind::Redraw)) {
                tui.redraw();
                continue;
            }
            if matches!(ev, forge_tui::InputEvent::Key(KeyKind::Pending)) {
                dirty = true;
                continue;
            }
            if matches!(ev, forge_tui::InputEvent::Key(KeyKind::OpenIde))
                && !host_only_modal_open(&app)
            {
                crate::ide_host::open_from_chat(&mut ide_slot, &mut app, &mut tui);
                dirty = true;
                continue;
            }
            if matches!(ev, forge_tui::InputEvent::Key(KeyKind::Suspend)) {
                tui.suspend();
                dirty = true;
                continue;
            }

            if observer.is_some() {
                match ev {
                    forge_tui::InputEvent::Focus(gained) => {
                        app.unfocused = !gained;
                        if gained {
                            app.cursor_hidden = false;
                        }
                    }
                    forge_tui::InputEvent::Scroll { up } => {
                        let step = app.scroll_step();
                        if app.output_view_scroll(up, step) {
                            // The full-output viewer took the wheel.
                        } else if app.viewer.is_some() {
                            let key = if up { KeyKind::Up } else { KeyKind::Down };
                            for _ in 0..step {
                                app.viewer_key(key);
                            }
                        } else if app.fullscreen {
                            if up {
                                app.transcript_scroll_up(step);
                            } else {
                                let body = tui.height().saturating_sub(8).max(1);
                                let (_, max_scroll) = app.transcript_metrics(tui.width(), body);
                                app.transcript_scroll_down(step, max_scroll);
                            }
                        }
                    }
                    forge_tui::InputEvent::Key(key) => {
                        if app.workflow.open && matches!(key, KeyKind::Esc) {
                            // The observed session's workflow view is on top: Esc closes it
                            // first, not the whole observer.
                            app.workflow.open = false;
                            dirty = true;
                        } else if matches!(key, KeyKind::Esc) {
                            observer = None;
                            tui.clear_screen();
                            app.clear_transcript();
                            app.input.clear();
                            let _ = open_sessions_picker(&mut app, "");
                            dirty = true;
                        } else if app.fullscreen
                            && matches!(key, KeyKind::PageUp | KeyKind::PageDown)
                        {
                            let body = tui.height().saturating_sub(8).max(1);
                            if matches!(key, KeyKind::PageUp) {
                                app.transcript_scroll_up(body as usize);
                            } else {
                                let (_, max_scroll) = app.transcript_metrics(tui.width(), body);
                                app.transcript_scroll_down(body as usize, max_scroll);
                            }
                            dirty = true;
                        } else if app.fullscreen && matches!(key, KeyKind::JumpBottom) {
                            app.transcript_to_bottom();
                            dirty = true;
                        } else if app.fullscreen && matches!(key, KeyKind::JumpPrevUser) {
                            app.transcript_to_prev_user();
                            dirty = true;
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let key = match ev {
                forge_tui::InputEvent::Paste(s) => {
                    // `/notes` owns the keyboard, so a paste belongs to its field, not the composer behind it.
                    if app.notes_overlay.open {
                        app.notes_overlay.paste(&s);
                        dirty = true;
                        continue;
                    }
                    // Pasting an image: terminals deliver an empty/whitespace bracketed-paste for
                    // image clipboard content, so on an empty payload probe the OS clipboard for an
                    // image and drop it in as an attachment block. Otherwise it's a normal text paste.
                    if s.trim().is_empty() {
                        match crate::image_input::clipboard_image_async().await {
                            crate::image_input::ClipboardImage::Found(att, label) => {
                                app.attach_image(att, &label);
                                app.note(&format!("📎 attached image ({label})"));
                            }
                            crate::image_input::ClipboardImage::None(why) => app.note(&why),
                        }
                        continue;
                    }
                    if crate::attach_paths::apply_paths(&mut app, &s) {
                        continue;
                    }
                    app.handle_paste(s);
                    continue;
                }
                forge_tui::InputEvent::Focus(gained) => {
                    // Window focus changed: dim/hollow the input cursor while another window is in
                    // front, restore the solid block on return. Reset the blink phase on regain so
                    // the cursor reappears immediately rather than mid-"off" frame.
                    app.unfocused = !gained;
                    if gained {
                        app.cursor_hidden = false;
                    }
                    continue;
                }
                forge_tui::InputEvent::Scroll { up } => {
                    // Mouse wheel: the mesh inspector overlay first (it captures all input while
                    // open, same as its ↑/↓ key handling below), else the activity viewer
                    // (full-screen), else the main transcript. A few rows per notch feels natural.
                    let step = app.scroll_step();
                    if app.child_view_scroll(up, step) {
                        // The subagent session view took the wheel.
                    } else if app.workflow.open {
                        let key = if up { KeyKind::Up } else { KeyKind::Down };
                        if app.workflow.zoom.is_some() {
                            for _ in 0..step {
                                workflow_zoom_key(&mut app, key);
                            }
                        } else {
                            app.workflow.move_selection(if up { -1 } else { 1 });
                        }
                    } else if app.mesh_overlay.open {
                        let max = app.mesh_overlay.candidates.len().saturating_sub(1);
                        for _ in 0..step {
                            if up {
                                app.mesh_overlay.cursor = app.mesh_overlay.cursor.saturating_sub(1);
                            } else {
                                app.mesh_overlay.cursor = (app.mesh_overlay.cursor + 1).min(max);
                            }
                        }
                    } else if app.command_center.open {
                        if up {
                            app.command_center.move_up();
                        } else {
                            app.command_center.move_down(&app.palette.extra);
                        }
                    } else if app.palette.open {
                        if up {
                            app.palette.move_up();
                        } else {
                            app.palette.move_down();
                        }
                    } else if app.at_picker.open {
                        if up {
                            app.at_picker.move_up();
                        } else {
                            app.at_picker.move_down();
                        }
                    } else if app.picker.open {
                        if up {
                            app.picker.move_up();
                        } else {
                            app.picker.move_down();
                        }
                    } else if app.output_view_scroll(up, step) {
                        // The full-output viewer took the wheel.
                    } else if app.viewer.is_some() {
                        let key = if up { KeyKind::Up } else { KeyKind::Down };
                        for _ in 0..step {
                            app.viewer_key(key);
                        }
                    } else if app.fullscreen {
                        if up {
                            app.transcript_scroll_up(step);
                        } else {
                            let body = tui.height().saturating_sub(8).max(1);
                            let (_, max_scroll) = app.transcript_metrics(tui.width(), body);
                            app.transcript_scroll_down(step, max_scroll);
                        }
                    }
                    continue;
                }
                forge_tui::InputEvent::Mouse { kind, col, row } => {
                    // Full-screen mouse: drag to select text (copied on release), click the floating
                    // jump-to-bottom bar. Only meaningful in the transcript (not the activity viewer).
                    use forge_tui::MouseKind;
                    if app.child_view_id().is_some() {
                        continue;
                    }
                    if app.fullscreen {
                        match kind {
                            MouseKind::Down => {
                                app.clear_selection();
                                app.clear_screen_selection();
                                if app.screen_select_wanted(col, row)
                                    || app.viewer.is_some()
                                    || app.output_view.is_some()
                                {
                                    app.screen_select_begin(col, row);
                                } else if app.jump_bar_hit(col, row) {
                                    app.transcript_to_bottom();
                                } else if app.prev_bar_hit(col, row) {
                                    app.transcript_to_prev_user();
                                } else if app.open_tool_output_at(col, row) {
                                    // Checked before the toggle: the "view full output" row sits
                                    // inside the card, and a toggle would close the drawer instead.
                                } else if app.toggle_tool_card_at(col, row) {
                                    // A click on a tool card opens/closes it. Selection is not
                                    // started here: a card row is a control, and beginning a
                                    // drag-select on it would leave a stray highlight behind
                                    // every toggle.
                                } else {
                                    app.selection_begin(col, row);
                                }
                                dirty = true;
                            }
                            MouseKind::Drag => {
                                if app.screen_selection_active() {
                                    app.screen_select_extend(col, row);
                                    dirty = true;
                                } else {
                                    app.selection_extend(col, row);
                                }
                            }
                            MouseKind::Up => {
                                let text = if app.screen_selection_active() {
                                    dirty = true;
                                    app.screen_select_end()
                                } else {
                                    app.selection_text()
                                };
                                if let Some(text) = text {
                                    copy_selection(&mut clipboard, &text);
                                }
                            }
                        }
                    }
                    continue;
                }
                forge_tui::InputEvent::KeyUp(kind) => {
                    // Release of the `/voice` push-to-talk chord (the only chord this ever fires
                    // for — see `InputEvent::KeyUp`'s doc comment). A hold at/past the threshold
                    // auto-stops and transcribes; a quick tap leaves the overlay in ordinary
                    // toggle mode (Enter/Esc/r), untouched.
                    if matches!(kind, KeyKind::ToggleVoice) {
                        if let Some(pressed_at) = voice_press_at.take() {
                            let is_recording = matches!(
                                app.voice.as_ref().map(|v| &v.phase),
                                Some(forge_tui::VoicePhase::Recording { .. })
                            );
                            if is_recording && voice_is_hold(pressed_at.elapsed().as_millis()) {
                                if let (Some(handle), Some(model_path)) =
                                    (voice_handle.take(), voice_model_path.clone())
                                {
                                    if voice_ptt_active {
                                        tui.pop_voice_ptt();
                                        voice_ptt_active = false;
                                    }
                                    voice_started_at = None;
                                    voice_transcript_rx =
                                        Some(start_voice_transcribe(&mut app, handle, model_path));
                                    dirty = true;
                                }
                            }
                        }
                    }
                    continue;
                }
                forge_tui::InputEvent::Key(k) => {
                    app.clear_screen_selection();
                    k
                }
            };

            // Ctrl-C (`Interrupt`): mid-turn it stops the response exactly like Esc (handled below);
            // inside any overlay it closes that overlay like Esc. Idle with nothing open it clears
            // a draft (saved to history), or on an empty input needs a second press to quit.
            // A bare Esc no longer quits — see the idle-Esc branch below.
            let key = if matches!(key, KeyKind::ExitOrDelete) {
                let idle = !busy && pending.is_none() && !app.awaiting_question();
                let overlay = app.viewer.is_some()
                    || app.child_view_id().is_some()
                    || any_remote_modal_open(&app);
                let Some(key) = app.ctrl_d(idle, overlay) else {
                    continue;
                };
                key
            } else {
                key
            };
            let key = if matches!(key, KeyKind::Interrupt) {
                if !busy
                    && pending.is_none()
                    && !app.awaiting_question()
                    && app.viewer.is_none()
                    && app.child_view_id().is_none()
                    && !any_remote_modal_open(&app)
                {
                    match app.idle_interrupt(&mut prompt_history) {
                        forge_tui::IdleInterrupt::Quit => {
                            quit = true;
                            break;
                        }
                        forge_tui::IdleInterrupt::Cleared | forge_tui::IdleInterrupt::Armed => {
                            dirty = true;
                            continue;
                        }
                    }
                }
                KeyKind::Esc
            } else {
                app.disarm_quit();
                key
            };

            match app.child_view_key(key) {
                forge_tui::ChildKey::Inactive => {}
                forge_tui::ChildKey::Handled => {
                    dirty = true;
                    continue;
                }
                forge_tui::ChildKey::Switch(id) => {
                    if !child_feed.open(&mut app, &id) {
                        app.child_view_notice("could not read that agent's session");
                    }
                    dirty = true;
                    continue;
                }
                forge_tui::ChildKey::Submit(line) => {
                    let agent = app.child_view_agent().unwrap_or_default();
                    let Some(child_id) = app.child_view_id().map(str::to_owned) else {
                        continue;
                    };
                    if busy {
                        app.child_view_notice(&format!(
                            "a turn is still running — your message to {agent} waits in the composer; press Enter once it ends"
                        ));
                        app.replace_input(line);
                    } else if app.child_view_running() {
                        app.child_view_notice(&format!(
                            "{agent} is still working — press Enter again once it is done"
                        ));
                        app.replace_input(line);
                    } else if line.starts_with('/') || line.starts_with('!') {
                        app.child_view_notice(
                            "commands and shell lines run in the main chat — Esc goes back",
                        );
                        app.replace_input(line);
                    } else {
                        prompt_history.record(&line);
                        turn_gen += 1;
                        turn_handle = Some(child_view::spawn_child_message(
                            child_id,
                            line,
                            &session,
                            &done_tx,
                            turn_gen,
                            &mut app,
                            &mut busy,
                            &mut busy_since,
                        ));
                    }
                    dirty = true;
                    continue;
                }
            }

            // The permanent-delete confirmation is the top-most modal: it needs the typed id.
            if app.session_delete.is_some() {
                let outcome = app
                    .session_delete
                    .as_mut()
                    .map_or(forge_tui::DeleteKeyOutcome::Nothing, |d| d.handle_key(key));
                match outcome {
                    forge_tui::DeleteKeyOutcome::Nothing => {}
                    forge_tui::DeleteKeyOutcome::Cancel => app.session_delete = None,
                    forge_tui::DeleteKeyOutcome::Confirm => {
                        let dialog = app.session_delete.clone().unwrap_or_default();
                        let store = match slash_commands::session_store(&session, &app.session_id) {
                            Some((store, _)) => Some(store),
                            None => crate::open_store().ok().map(std::sync::Arc::new),
                        };
                        match store {
                            None => app.note("⚠ could not open the session store"),
                            Some(store) => {
                                if let Some(refusal) = delete_flow::precheck(&store, &dialog).await
                                {
                                    delete_flow::show_refusal(&mut app, &refusal);
                                } else if dialog.current || dialog.id == app.session_id {
                                    let mut dialog = dialog;
                                    dialog.current = true;
                                    app.picker.close();
                                    if busy {
                                        abort_turn_before_quit(
                                            &mut turn_handle,
                                            &mut pending,
                                            &mut pending_question,
                                            &mut app,
                                        );
                                        busy = false;
                                        turn_gen += 1;
                                        queued_prompts.clear();
                                        app.apply(forge_tui::PresenterEvent::AssistantDone);
                                        app.apply(forge_tui::PresenterEvent::Done {
                                            final_text: String::new(),
                                            stop_reason: forge_types::StopReason::Interrupted,
                                        });
                                    }
                                    delete_flow::delete_current(
                                        &mut app, &session, &mut tui, &dialog,
                                    )
                                    .await;
                                } else if delete_flow::delete_other(&mut app, &store, &dialog).await
                                {
                                    let query = app.picker.query.clone();
                                    app.picker.close();
                                    if let Err(error) = open_sessions_picker(&mut app, &query) {
                                        app.note(&format!("⚠ could not list sessions: {error:#}"));
                                    }
                                }
                            }
                        }
                    }
                }
                dirty = true;
                continue;
            }

            // The workflow view is modal while open: ↑↓ move the row selection, Enter zooms into
            // the selected agent's transcript (Esc steps back out), Esc/q background the view —
            // the script keeps running and the one-line status band takes over above the input.
            if app.workflow.open {
                if app.workflow.zoom.is_some() {
                    workflow_zoom_key(&mut app, key);
                } else {
                    match key {
                        KeyKind::Esc | KeyKind::Char('q') => app.workflow.open = false,
                        KeyKind::Up | KeyKind::Char('k') => app.workflow.move_selection(-1),
                        KeyKind::Down | KeyKind::Char('j') => app.workflow.move_selection(1),
                        KeyKind::PageUp => app.workflow.move_selection(-5),
                        KeyKind::PageDown => app.workflow.move_selection(5),
                        KeyKind::Home => app.workflow.selected = 0,
                        KeyKind::End => {
                            app.workflow.selected = app.workflow.rows.len().saturating_sub(1);
                        }
                        KeyKind::Enter if !app.workflow.rows.is_empty() => {
                            let opened = app
                                .selected_workflow_session()
                                .is_some_and(|id| child_feed.open(&mut app, &id));
                            if !opened {
                                app.workflow.zoom = Some(Default::default());
                            }
                        }
                        _ => {}
                    }
                }
                dirty = true;
                continue;
            }

            // The full-output viewer is modal the same way: while open it owns every key, including
            // the `/`, `q` and letters that would otherwise land in the prompt.
            if let Some(action) = app.output_view_key(key) {
                output_view::perform(action, &mut clipboard, &mut tui)?;
                dirty = true;
                continue;
            }

            // The in-loop activity viewer (full-screen mode) is modal while open: it owns every key
            // (scroll / switch entry / Esc to close). Rendered through the main terminal, so there's
            // no nested alternate screen to collide with the chat.
            if app.viewer_key(key) || app.transcript_find_key(key) {
                dirty = true;
                continue;
            }

            // The connect-link QR overlay owns every key while it is up.
            if app.qr_overlay_key(key) {
                dirty = true;
                continue;
            }

            if app.workspace_menu.open {
                workspace_menu::key(&mut app, &session, &mut remote_keys, key).await;
                dirty = true;
                continue;
            }

            // The `/anywhere` menu owns every key while open; side effects go through its driver.
            if app.anywhere_menu.open {
                anywhere_driver.key(&mut app, &mut tui, key)?;
                dirty = true;
                continue;
            }
            if app.import_menu.open {
                import_driver.key(&mut app, key);
                dirty = true;
                continue;
            }
            if app.issues_menu.open {
                issues_driver.key(&mut app, key);
                dirty = true;
                continue;
            }
            if app.queue_menu.open {
                queue_driver.key(&mut app, key);
                dirty = true;
                continue;
            }
            if app.ci_menu.open {
                ci_driver.key(&mut app, key);
                dirty = true;
                continue;
            }
            if app.ship_menu.open {
                ship_driver.key(&mut app, key);
                dirty = true;
                continue;
            }
            if app.agents_menu.open {
                agents_driver.key(&mut app, key);
                dirty = true;
                continue;
            }

            // `/notes` owns every key while open, same as the menu above.
            if app.notes_overlay.open {
                notes_driver.key(&mut app, key);
                dirty = true;
                continue;
            }

            // The `/run` overlay owns every key while open; it owns the action processes too.
            if app.run_menu.open {
                run_menu_driver.key(&mut app, &mut clipboard, key);
                dirty = true;
                continue;
            }

            // The diff and background-shell overlays own every key while open; Ctrl+B and Alt+1-9
            // are the sidebar and session-strip chords.
            let attach_blocked = busy || pending.is_some() || app.awaiting_question();
            if pane_host.key(&mut app, &mut tui, key, attach_blocked, &mut || {
                local_presence.touch(false)
            })? {
                dirty = true;
                continue;
            }

            // The `/config` editor is modal while open: it owns every key (filter / navigate / edit
            // / Tab scope / Esc). The editor returns an action; the shell performs the validated
            // write and refreshes the rows.
            if app.config_editor.open {
                match app.config_editor.handle_key(key) {
                    forge_tui::ConfigAction::Save { path, value } => {
                        let result = if let Some(provider) = path.strip_prefix("key.") {
                            // Secret: store/remove the API key in the OS keyring (never config.toml).
                            if value.trim().is_empty() {
                                forge_config::remove_api_key(provider)
                                    .map(|_| ())
                                    .map_err(|e| e.to_string())
                            } else {
                                forge_config::store_api_key(provider, value.trim())
                                    .map(|()| clear_key_verdict(provider))
                                    .map_err(|e| e.to_string())
                            }
                        } else {
                            let scope = if app.config_editor.project_scope {
                                forge_config::ConfigScope::Project
                            } else {
                                forge_config::ConfigScope::User
                            };
                            forge_config::set_config_value(scope, &path, &value)
                                .map_err(|e| e.to_string())
                        };
                        match result {
                            Ok(()) => {
                                if path == "tui.fold_tool_groups" {
                                    app.fold_tool_groups = value.trim() != "false";
                                }
                                panes::apply_config(&mut app, &path, &value);
                                app.config_editor.rows = config_editor_rows();
                                app.config_editor.status = Some(config_saved_status(&path));
                            }
                            Err(e) => app.config_editor.status = Some(format!("✗ {e}")),
                        }
                    }
                    forge_tui::ConfigAction::Reset { path } => {
                        let scope = if app.config_editor.project_scope {
                            forge_config::ConfigScope::Project
                        } else {
                            forge_config::ConfigScope::User
                        };
                        match forge_config::reset_config_value(scope, &path) {
                            Ok(()) => {
                                if path == "tui.fold_tool_groups" {
                                    app.fold_tool_groups = true;
                                }
                                panes::apply_config(&mut app, &path, "false");
                                app.config_editor.rows = config_editor_rows();
                                app.config_editor.status =
                                    Some(format!("✓ reset {path} to default"));
                            }
                            Err(e) => app.config_editor.status = Some(format!("✗ {e}")),
                        }
                    }
                    forge_tui::ConfigAction::Reload => {
                        app.config_editor.rows = config_editor_rows();
                    }
                    forge_tui::ConfigAction::EditFile => {
                        // Jump to $EDITOR for a complex section (hooks/mcp/permissions). Tear down +
                        // rebuild the terminal around the editor (same primitive as the keybind
                        // configurator), then reload rows to reflect any edits.
                        let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".to_string());
                        if let Some(dir) = forge_config::config_dir() {
                            let path = dir.join("config.toml");
                            let _ = tui.run_fullscreen(|| {
                                std::process::Command::new(&editor)
                                    .arg(&path)
                                    .status()
                                    .map(|_| ())
                            });
                            app.config_editor.rows = config_editor_rows();
                            app.config_editor.status = Some(format!("edited {}", path.display()));
                        } else {
                            app.config_editor.status =
                                Some("⚠ no config directory on this platform".to_string());
                        }
                    }
                    forge_tui::ConfigAction::Close | forge_tui::ConfigAction::None => {}
                }
                dirty = true;
                continue;
            }

            // A newer Forge: u/l/s/r go to the update card while it is on screen and the composer
            // is empty; otherwise they stay ordinary typing.
            if update_flow::key_goes_to_card(
                &app,
                busy,
                pending.is_none() && pending_question.is_none(),
            ) {
                match update_flow::on_key(&mut app, &mut tui, &upd_tx, &mut clipboard, key) {
                    update_flow::Next::Continue => {
                        dirty = true;
                        continue;
                    }
                    update_flow::Next::Restart => {
                        restart_after_exit = true;
                        quit = true;
                        break;
                    }
                }
            }

            // A session in a non-repo directory that keeps cd-ing into one repository: Alt+G moves
            // it there, Alt+D stops asking. Alt chords cannot start a message, so they work with
            // a draft in the composer too.
            if pending.is_none()
                && pending_question.is_none()
                && !update_flow::other_modal_open(&app)
                && app.project_offer.captures_keys(busy)
                && workspace_menu::project_offer_key(&session, &mut app, key)
            {
                dirty = true;
                continue;
            }

            // Effort slider is modal while open: ←/→ adjust level, Esc/Enter/Ctrl+R close.
            // `try_lock` on the writes below (not a blocking `.await`): same reasoning as
            // skip_model — a turn's task holds the session lock for its ENTIRE duration (every
            // provider round-trip, every tool call), not just during a permission/question prompt,
            // so this must apply the effort change even while a turn is busy: `try_lock` when
            // available (always true when idle), else a fire-and-forget spawn. The slider always
            // moves visually regardless — `app.effort` is local UI state, not read from `session`.
            if app.effort_slider {
                match key {
                    KeyKind::Left => {
                        app.effort_slider_left();
                        if let Some(level) = app.effort {
                            if let Ok(mut s) = session.try_lock() {
                                s.set_effort(Some(level));
                            } else {
                                let s = session.clone();
                                tokio::spawn(async move { s.lock().await.set_effort(Some(level)) });
                            }
                        }
                    }
                    KeyKind::Right => {
                        app.effort_slider_right();
                        if let Some(level) = app.effort {
                            if let Ok(mut s) = session.try_lock() {
                                s.set_effort(Some(level));
                            } else {
                                let s = session.clone();
                                tokio::spawn(async move { s.lock().await.set_effort(Some(level)) });
                            }
                        }
                    }
                    KeyKind::Esc | KeyKind::Enter | KeyKind::ToggleEffortSlider => {
                        app.effort_slider = false;
                    }
                    _ => {}
                }
                dirty = true;
                continue;
            }

            // The palette/pickers/overlays below all document themselves as "captures all keys
            // while open" (Esc closes, ↑/↓ navigate, etc.) — but every global hotkey between here
            // and there previously fired unconditionally on `key`, reaching PAST an open modal and
            // mutating turn/session state it never expected (e.g. Ctrl-K aborted the running turn
            // while /mesh was open instead of being swallowed by the overlay; the palette's own
            // match arm even has a dedicated no-op case for these keys that this ordering made
            // unreachable dead code). Skip straight past all of them while any modal is open, so
            // control reaches that modal's own handler further down instead.
            let any_modal_open = app.command_center.open
                || app.palette.open
                || app.btw_open()
                || app.usage_overlay.open
                || app.anywhere_menu.open
                || app.notes_overlay.open
                || app.diff_overlay.open
                || app.jobs_overlay.open
                || app.history_overlay.open
                || app.polish.qr.is_some()
                || app.run_menu.open
                || app.import_menu.open
                || app.issues_menu.open
                || app.queue_menu.open
                || app.ship_menu.open
                || app.ci_menu.open
                || app.workspace_menu.open
                || app.agents_menu.open
                || app.status_open
                || app.mesh_overlay.open
                || app.at_picker.open
                || app.picker.open
                || app.voice.is_some();
            if !any_modal_open {
                if matches!(key, KeyKind::OpenCommandCenter) {
                    app.command_center.open();
                    dirty = true;
                    continue;
                }

                // Ctrl+R: toggle the effort slider when nothing else is modal.
                if matches!(key, KeyKind::ToggleEffortSlider) {
                    app.toggle_effort_slider();
                    dirty = true;
                    continue;
                }

                // Global action keys — work in all states (busy and idle).
                if matches!(key, KeyKind::VerbosityCycle) {
                    app.cycle_verbosity();
                    dirty = true;
                    continue;
                }
                if matches!(key, KeyKind::ToggleReasoning) {
                    app.show_thinking = !app.show_thinking;
                    let state = if app.show_thinking { "on" } else { "off" };
                    app.note(&format!("reasoning display {state}"));
                    dirty = true;
                    continue;
                }

                if matches!(key, KeyKind::OpenKeybindConfig) {
                    let result = tui
                        .run_fullscreen(|| forge_tui::run_keybind_configurator(&mut app.keybinds));
                    if let Ok(true) = result {
                        // Save changed binds
                        let defaults =
                            forge_config::KeybindsConfig::defaults_for(app.keybinds.preset);
                        for (action, combo) in &app.keybinds.binds {
                            if defaults.binds.get(action.as_str()) != Some(combo) {
                                let _ = forge_config::write_keybind(action, combo);
                            } else {
                                let _ = forge_config::remove_keybind(action);
                            }
                        }
                        tui.keybinds = app.keybinds.clone();
                        app.note("✓ keybinds saved");
                    }
                    dirty = true;
                    continue;
                }

                if matches!(key, KeyKind::ShowHelp) {
                    app.open_help(&mut tui, forge_tui::HelpTab::Keybinds);
                    dirty = true;
                    continue;
                }

                // `?` on an empty, idle prompt opens the keybind help (discoverability) — once the user
                // has typed anything, `?` is a literal character and falls through to input handling.
                if matches!(key, KeyKind::Char('?'))
                    && app.input.is_empty()
                    && !busy
                    && !app.palette.open
                {
                    app.open_help(&mut tui, forge_tui::HelpTab::Keybinds);
                    dirty = true;
                    continue;
                }

                if matches!(key, KeyKind::EffortCycle) {
                    use forge_types::EffortLevel;
                    let next = match app.effort {
                        None => Some(EffortLevel::Low),
                        Some(EffortLevel::Low) => Some(EffortLevel::Medium),
                        Some(EffortLevel::Medium) => Some(EffortLevel::High),
                        Some(EffortLevel::High) => Some(EffortLevel::XHigh),
                        Some(EffortLevel::XHigh) => Some(EffortLevel::WhiteHot),
                        Some(EffortLevel::WhiteHot) => None,
                    };
                    app.effort = next;
                    // `try_lock` when available (idle), else fire-and-forget — same reasoning as
                    // tier_up above (a busy turn's task holds the lock for its whole duration).
                    if let Ok(mut s) = session.try_lock() {
                        s.set_effort(next);
                    } else {
                        let s = session.clone();
                        tokio::spawn(async move { s.lock().await.set_effort(next) });
                    }
                    let label = match next {
                        None => "unset (provider default)".to_string(),
                        Some(l) => format!("{l:?}").to_lowercase(),
                    };
                    app.note(&format!("effort → {label}"));
                    dirty = true;
                    continue;
                }

                if matches!(key, KeyKind::CopyLast) {
                    // Copy last assistant response to clipboard — equivalent to /copy.
                    match dispatch_chat_command(
                        "/copy",
                        &session,
                        Some(&mut tui),
                        &mut app,
                        &catalog,
                        &mut armed_project,
                        trust_project,
                        busy,
                        &mut assay_lenses,
                        &mut assay_scope,
                    )
                    .await?
                    {
                        DispatchOutcome::CopyToClipboard(text) => {
                            let chars = text.chars().count();
                            copy_selection(&mut clipboard, &text);
                            app.note(&format!("✓ copied last response ({chars} chars)"));
                            if remote.is_some() {
                                remote_copy_text = Some(text);
                            }
                        }
                        DispatchOutcome::Quit => {
                            abort_turn_before_quit(
                                &mut turn_handle,
                                &mut pending,
                                &mut pending_question,
                                &mut app,
                            );
                            quit = true;
                            break;
                        }
                        _ => {}
                    }
                    dirty = true;
                    continue;
                }

                if matches!(key, KeyKind::ReloadConfig) {
                    if let Ok(cfg) = forge_config::load() {
                        app.keybinds = cfg.keybinds.clone();
                        tui.keybinds = cfg.keybinds;
                        // Clear the tier override so a reload returns to normal routing — see
                        // `local_pinned_tier`'s declaration comment for why this prefers `try_lock`
                        // over a blocking `.await`.
                        local_pinned_tier = None;
                        if let Ok(mut s) = session.try_lock() {
                            s.pin_tier(None);
                        } else {
                            let s = session.clone();
                            tokio::spawn(async move { s.lock().await.pin_tier(None) });
                        }
                        // Provider/key edits made since startup land in the picker and routing
                        // without a restart; the session announces what changed when it adopts.
                        let refreshing =
                            !mock && crate::cli::commands::models::refresh_catalog_now();
                        app.note(if refreshing {
                            "✓ reloaded keybinds, tier override and model catalog (hooks, statusline, MCP, mesh and skills need a restart)"
                        } else {
                            "✓ reloaded keybinds and tier override (hooks, statusline, MCP, mesh and skills need a restart)"
                        });
                    } else {
                        app.note("⚠ config reload failed");
                    }
                    dirty = true;
                    continue;
                }

                if matches!(key, KeyKind::ToggleVoice) {
                    // Ctrl+V is "paste image, else voice": a clipboard image wins, so a screenshot
                    // copied on the laptop lands here the way it does in other terminal agents.
                    if let crate::image_input::CtrlV::Image(att, label) =
                        crate::image_input::ctrl_v().await
                    {
                        app.attach_image(att, &label);
                        app.note(&format!("📎 attached image ({label})"));
                        dirty = true;
                        continue;
                    }
                    // Ctrl+V (configurable): same as typing `/voice` — open the recording overlay
                    // (or kick off the whisper model download first, on first use). Not gated on
                    // `busy` here: `dispatch_command`'s own `mutates` check excludes `Voice`
                    // (like `/usage`, it only fills the input box on completion — it never touches
                    // the running turn). `voice_press_at` feeds the push-to-talk tap-vs-hold
                    // decision on the matching `InputEvent::KeyUp` release, if one ever arrives.
                    voice_press_at = Some(Instant::now());
                    if let DispatchOutcome::PendingVoice(start) = dispatch_chat_command(
                        "/voice",
                        &session,
                        Some(&mut tui),
                        &mut app,
                        &catalog,
                        &mut armed_project,
                        trust_project,
                        busy,
                        &mut assay_lenses,
                        &mut assay_scope,
                    )
                    .await?
                    {
                        apply_voice_start(
                            start,
                            &mut tui,
                            &mut app,
                            &mut voice_handle,
                            &mut voice_model_path,
                            &mut voice_download_progress_rx,
                            &mut voice_download_done_rx,
                            &mut voice_started_at,
                            &mut voice_error_until,
                            &mut voice_ptt_active,
                        );
                    }
                    dirty = true;
                    continue;
                }

                // Ctrl-↑ / Ctrl-↓ (tier_up / tier_down): bias the mesh routing tier for the next turn.
                // The baseline is the tier currently shown in the statusline (the last routed/classified
                // tier), defaulting to Standard. Mid-turn it aborts and re-runs the same prompt at the
                // shifted tier; idle it sets the override so the next turn routes there. Clamped at the
                // ends. The override persists until changed again or `/reload`.
                if matches!(key, KeyKind::TierUp | KeyKind::TierDown) {
                    let up = matches!(key, KeyKind::TierUp);
                    let baseline = app
                        .routing
                        .as_ref()
                        .and_then(|r| forge_types::TaskTier::from_name(&r.tier))
                        .unwrap_or(forge_types::TaskTier::Standard);
                    // Computed from `local_pinned_tier`, NOT `session.lock()` — a running turn's
                    // task holds that lock for its ENTIRE duration (every provider round-trip,
                    // every tool call — see `local_pinned_tier`'s declaration comment), so this
                    // must work the whole time a turn is busy, not just when it happens to be idle.
                    let before = local_pinned_tier.unwrap_or(baseline);
                    let clamped = (up && before.is_max()) || (!up && before.is_min());
                    if clamped {
                        // Already at the extreme — report it without churning a re-run.
                        let edge = if up { "complex" } else { "trivial" };
                        app.note(&format!("⤒ already at the {edge} tier"));
                        dirty = true;
                        continue;
                    }
                    let new_tier = if up { before.up() } else { before.down() };
                    local_pinned_tier = Some(new_tier);
                    // Persist to the session for anything that reads it directly (e.g. a plain-text
                    // prompt submitted right after this, or `/reload`). `try_lock` succeeds
                    // immediately when idle (nothing else holds the lock then) — the only case
                    // where a subsequent new prompt could race a fire-and-forget write. When busy,
                    // fall back to fire-and-forget: the mid-turn retry below passes `new_tier`
                    // straight to `spawn_turn_with` and never needs to read it back anyway.
                    if let Ok(mut s) = session.try_lock() {
                        s.pin_tier(Some(new_tier));
                    } else {
                        let s = session.clone();
                        tokio::spawn(async move { s.lock().await.pin_tier(Some(new_tier)) });
                    }
                    let arrow = if up { "↑" } else { "↓" };
                    if busy {
                        // Mid-turn: abort and re-run the same prompt at the new tier.
                        if let Some(h) = turn_handle.take() {
                            h.abort();
                        }
                        turn_gen += 1;
                        busy = false;
                        loop_state = None;
                        abandon_goal(&mut goal_state, &mut app);
                        pending = None;
                        pending_question = None;
                        app.prompt = None;
                        app.clear_question();
                        app.apply(forge_tui::PresenterEvent::AssistantDone);
                        if let Some(p) = last_prompt.clone() {
                            app.note(&format!(
                                "{arrow} tier → {} — re-running at the new tier",
                                new_tier.as_str()
                            ));
                            turn_gen += 1;
                            turn_handle = Some(spawn_turn_with(
                                p,
                                Vec::new(),
                                Some(new_tier),
                                &session,
                                &done_tx,
                                turn_gen,
                                &mut app,
                                &mut busy,
                                &mut busy_since,
                            ));
                        } else {
                            app.note(&format!(
                                "{arrow} tier → {} (applies to your next turn)",
                                new_tier.as_str()
                            ));
                        }
                    } else {
                        app.note(&format!(
                            "{arrow} tier → {} (applies to your next turn)",
                            new_tier.as_str()
                        ));
                    }
                    dirty = true;
                    continue;
                }

                // Ctrl-K (skip_model): mid-turn, abort + immediately retry the SAME prompt on the
                // mesh's next fallback model — the current model is briefly benched (the same
                // mechanism a real rate-limit uses, see `advance_fallback`) so normal routing
                // naturally skips it and picks the next-best candidate in the proper mesh order,
                // rather than requiring a manual `/model` pick. Idle it's a no-op note.
                if matches!(key, KeyKind::SkipModel) {
                    if busy {
                        let skipped = app.routing.as_ref().map(|r| r.model.clone());
                        if let Some(m) = &skipped {
                            skip_model_excludes.insert(m.clone());
                        }
                        if let Some(h) = turn_handle.take() {
                            h.abort();
                        }
                        turn_gen += 1;
                        busy = false;
                        pending = None;
                        pending_question = None;
                        app.prompt = None;
                        app.clear_question();
                        app.apply(forge_tui::PresenterEvent::AssistantDone);
                        if let Some(p) = last_prompt.clone() {
                            app.note(&match &skipped {
                                Some(m) => format!("⏭ skipped {m} — retrying on next model"),
                                None => "⏭ retrying on next model".to_string(),
                            });
                            turn_gen += 1;
                            rebind_autonomous_generation(
                                &mut loop_state,
                                &mut goal_state,
                                turn_gen,
                            );
                            // A custom spawn (not `spawn_turn_with`): the exclusions MUST be
                            // benched inside the SAME lock acquisition that `run_turn_with` uses
                            // to classify/route, immediately before it — not from the render loop
                            // via `try_lock`, which raced the old (aborted, but not yet actually
                            // torn down — `abort()` is cooperative, not immediate) turn task for
                            // the same lock and lost almost every time, silently dropping the
                            // exclusion and landing back on the very model just skipped.
                            app.on_turn_start();
                            app.submit_user(&p);
                            app.done = false;
                            app.tick = 0;
                            busy = true;
                            busy_since = std::time::Instant::now();
                            let s = session.clone();
                            let dt = done_tx.clone();
                            let excludes: Vec<String> =
                                skip_model_excludes.iter().cloned().collect();
                            let gen = turn_gen;
                            turn_handle = Some(tokio::spawn(async move {
                                let _done = DoneGuard(dt, gen);
                                let mut sess = s.lock().await;
                                for m in &excludes {
                                    let _ = sess.store.bench_for(
                                        m,
                                        std::time::Duration::from_secs(180),
                                        "user skipped via Ctrl+K",
                                    );
                                }
                                if let Err(e) = sess.run_turn_with(&p, &[], None).await {
                                    sess.notify_turn_error(&format!("turn failed: {e}"), &e);
                                }
                            }));
                        } else {
                            loop_state = None;
                            abandon_goal(&mut goal_state, &mut app);
                            app.note("⏭ turn aborted — no prompt to retry");
                        }
                    } else {
                        app.note("⏭ skip-model only applies mid-turn");
                    }
                    dirty = true;
                    continue;
                }
            } // !any_modal_open

            // The command center is modal while open. Selecting an action stages its slash
            // command in the composer so argument-taking actions remain explicit and reviewable.
            if app.command_center.open {
                match key {
                    KeyKind::Esc => app.command_center.close(),
                    KeyKind::Up => app.command_center.move_up(),
                    KeyKind::Down => app.command_center.move_down(&app.palette.extra),
                    KeyKind::PageUp => app.command_center.jump_up(Some(8)),
                    KeyKind::PageDown => app.command_center.jump_down(Some(8), &app.palette.extra),
                    KeyKind::Home => app.command_center.jump_up(None),
                    KeyKind::End => app.command_center.jump_down(None, &app.palette.extra),
                    KeyKind::Backspace => {
                        app.command_center.query.pop();
                        app.command_center.clamp(&app.palette.extra);
                    }
                    KeyKind::Char(c) => {
                        app.command_center.query.push(c);
                        app.command_center.clamp(&app.palette.extra);
                    }
                    KeyKind::Tab => app.command_center.cycle_group(),
                    KeyKind::Enter => {
                        if let Some(entry) = app.command_center.selected_entry(&app.palette.extra) {
                            app.input = format!("/{}", entry.name);
                            if entry.usage.contains('<') {
                                app.input.push(' ');
                            }
                            app.input_cursor = app.input.len();
                        }
                        app.command_center.close();
                        sync_palette_to_slash_token(&mut app);
                    }
                    _ => {}
                }
                dirty = true;
                continue;
            }

            // The command palette is modal while open: it owns every key. Esc dismisses it
            // (so the user isn't surprised by a quit); Ctrl-C still maps to Esc → here it just
            // closes the palette, and a second Esc with the palette closed quits as usual.
            if app.palette.open {
                match key {
                    KeyKind::Esc => {
                        app.palette.close();
                        app.input.clear();
                    }
                    KeyKind::Up => app.palette.move_up(),
                    KeyKind::Down => app.palette.move_down(),
                    KeyKind::PageUp => app.palette.page_up(6),
                    KeyKind::PageDown => app.palette.page_down(6),
                    KeyKind::Tab => {
                        if let Some(name) = app.palette.selected_name().map(|s| s.to_string()) {
                            // Replace the `/command` token in place (mid-line aware), not the
                            // whole input — so `run /or<Tab>` completes to `run /orchestrate`.
                            if let Some(tok) = forge_tui::slash_token_at(
                                &app.input,
                                app.input_cursor.min(app.input.len()),
                            ) {
                                app.input
                                    .replace_range(tok.start..tok.end, &format!("/{name}"));
                                app.input_cursor = app.input.len();
                            } else {
                                app.input = format!("/{name}");
                                app.input_cursor = app.input.len();
                            }
                            app.palette.query = name;
                            app.palette.selected = 0;
                            app.palette.clamp();
                        }
                    }
                    KeyKind::Enter => {
                        let leading = app.input.starts_with('/') && !app.input.starts_with("//");
                        if !leading {
                            // Mid-line `/command`: Enter accepts the highlighted suggestion in
                            // place (replacing just the token) and keeps editing — it does NOT
                            // dispatch, so the surrounding prose is preserved. A leading command
                            // still dispatches (the branch below).
                            if let Some(name) = app.palette.selected_name().map(|s| s.to_string()) {
                                if let Some(tok) = forge_tui::slash_token_at(
                                    &app.input,
                                    app.input_cursor.min(app.input.len()),
                                ) {
                                    app.input
                                        .replace_range(tok.start..tok.end, &format!("/{name}"));
                                    app.input_cursor = app.input.len();
                                }
                            }
                            app.palette.close();
                            continue;
                        }
                        // If the user typed args after the command, dispatch exactly what they
                        // wrote (`/loop do it`); only autocomplete-to-selection when the line is
                        // the bare command token, so args are never dropped.
                        let has_args = app.input.trim().contains(char::is_whitespace);
                        let typed_is_command = !matches!(
                            forge_tui::parse_command(&app.input),
                            forge_tui::CommandAction::Unknown(_)
                        );
                        let line = if has_args || typed_is_command {
                            app.input.clone()
                        } else {
                            app.palette
                                .selected_name()
                                .map(|n| format!("/{n}"))
                                .unwrap_or_else(|| app.input.clone())
                        };
                        app.palette.close();
                        app.input.clear();
                        match dispatch_chat_command(
                            &line,
                            &session,
                            Some(&mut tui),
                            &mut app,
                            &catalog,
                            &mut armed_project,
                            trust_project,
                            busy,
                            &mut assay_lenses,
                            &mut assay_scope,
                        )
                        .await?
                        {
                            DispatchOutcome::Quit => {
                                abort_turn_before_quit(
                                    &mut turn_handle,
                                    &mut pending,
                                    &mut pending_question,
                                    &mut app,
                                );
                                quit = true;
                                break;
                            }
                            DispatchOutcome::Handled => {}
                            DispatchOutcome::RunTurn {
                                prompt,
                                guidance,
                                tier,
                            } => {
                                turn_gen += 1;
                                turn_handle = Some(spawn_turn_with(
                                    prompt,
                                    guidance,
                                    tier,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                            DispatchOutcome::RunCompact => {
                                turn_gen += 1;
                                turn_handle = Some(spawn_compact(
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                            DispatchOutcome::RunRefine {
                                instructions,
                                global,
                            } => {
                                turn_gen += 1;
                                turn_handle = Some(spawn_refine(
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                    instructions,
                                    global,
                                ));
                            }
                            DispatchOutcome::RunBtw { question } => {
                                start_btw(question, &session, &mut app, busy);
                            }
                            DispatchOutcome::RunSavedWorkflow { name, args } => {
                                turn_gen += 1;
                                turn_handle = Some(spawn_saved_workflow(
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                    name,
                                    args,
                                ));
                            }
                            DispatchOutcome::RunDuel { spec } => {
                                turn_gen += 1;
                                turn_handle = Some(spawn_duel(
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                    spec,
                                    Arc::clone(&pending_duel),
                                ));
                            }
                            DispatchOutcome::StartLoop {
                                prompt,
                                gates,
                                max_tokens,
                                max_minutes,
                            } => {
                                turn_gen += 1;
                                loop_state =
                                    Some(LoopState::new(turn_gen, gates, max_tokens, max_minutes));
                                app.note("↻ loop started — Esc to stop");
                                arm_run_budget(&session, loop_state.as_ref().map(|s| &s.budget));
                                turn_handle = Some(spawn_turn_with(
                                    prompt,
                                    vec![LOOP_GUIDANCE.to_string()],
                                    None,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                            DispatchOutcome::StartGoal {
                                prompt,
                                goal,
                                gates,
                                max_tokens,
                                max_minutes,
                            } => {
                                turn_gen += 1;
                                goal_state = Some(GoalState::begin(
                                    &mut app,
                                    turn_gen,
                                    goal,
                                    gates,
                                    max_tokens,
                                    max_minutes,
                                ));
                                app.note("🎯 goal started — Esc to stop");
                                arm_run_budget(&session, goal_state.as_ref().map(|s| &s.budget));
                                turn_handle = Some(spawn_turn_with(
                                    prompt,
                                    vec![GOAL_GUIDANCE.to_string()],
                                    Some(forge_types::TaskTier::Complex),
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                            DispatchOutcome::PendingMesh(rx) => {
                                mesh_load_rx = Some(rx);
                            }
                            DispatchOutcome::PendingUsage(rx) => {
                                usage_load_rx = Some(rx);
                            }
                            DispatchOutcome::PendingVoice(start) => {
                                apply_voice_start(
                                    start,
                                    &mut tui,
                                    &mut app,
                                    &mut voice_handle,
                                    &mut voice_model_path,
                                    &mut voice_download_progress_rx,
                                    &mut voice_download_done_rx,
                                    &mut voice_started_at,
                                    &mut voice_error_until,
                                    &mut voice_ptt_active,
                                );
                            }
                            DispatchOutcome::ToggleRemote { exposure } => {
                                toggle_remote(
                                    &mut remote,
                                    &mut app,
                                    &mut tui,
                                    exposure,
                                    &tui_config.remote,
                                    remote_history.clone(),
                                    &remote_workspace,
                                )
                                .await?;
                                // Fresh server, fresh watch channel — reset the change-only
                                // broadcast dedup so the first frame always goes out.
                                last_remote_snap = None;
                            }
                            DispatchOutcome::CopyToClipboard(text) => {
                                let chars = text.chars().count();
                                copy_selection(&mut clipboard, &text);
                                app.note(&format!(
                                    "✓ copied response to clipboard ({chars} chars)"
                                ));
                                if remote.is_some() {
                                    remote_copy_text = Some(text);
                                }
                            }
                        }
                    }
                    KeyKind::CycleTemper
                    | KeyKind::ToggleSubagentDetail
                    | KeyKind::ToggleToolCard
                    | KeyKind::ToggleEffortSlider
                    | KeyKind::SkipModel
                    | KeyKind::TierUp
                    | KeyKind::TierDown
                    | KeyKind::ToggleReasoning
                    | KeyKind::OpenKeybindConfig
                    | KeyKind::ModelPicker
                    | KeyKind::EffortCycle
                    | KeyKind::TemperCycle
                    | KeyKind::CopyLast
                    | KeyKind::ShowHelp
                    | KeyKind::SaveCheckpoint
                    | KeyKind::NewSession
                    | KeyKind::UndoWrite
                    | KeyKind::CompactSession
                    | KeyKind::ReloadConfig => {}
                    // Any other editing key mutates the input at the *cursor* (not blindly at the
                    // end) and then re-syncs the palette to the slash-token the cursor now sits in.
                    // That keeps the text cursor moving while the palette is open, and closes the
                    // palette once the cursor leaves the command name (e.g. a space into the args).
                    _ => {
                        let _ = app.edit_key(key);
                        sync_palette_to_slash_token(&mut app);
                    }
                }
                continue;
            }

            // The /btw card captures all keys; Esc/Enter/Space close it, arrows scroll. Checked
            // before the turn-interrupt handling so Esc dismisses the card instead of stopping a
            // running turn.
            if app.btw_open() {
                app.btw_key(&key);
                dirty = true;
                continue;
            }

            // The /status inspector captures all keys; Esc closes it.
            if app.status_open {
                if matches!(key, KeyKind::Esc) {
                    app.status_open = false;
                    dirty = true;
                }
                continue;
            }

            // Usage overlay captures all keys; Esc closes it.
            if app.usage_overlay.open {
                if matches!(key, KeyKind::Esc) {
                    app.usage_overlay.open = false;
                    dirty = true;
                }
                continue;
            }

            // Mesh inspector overlay captures all keys; Esc closes, ↑/↓ move the candidate cursor
            // (browsing highlight, independent of the actual routed pick — see MeshOverlay::cursor).
            if app.mesh_overlay.open {
                match key {
                    KeyKind::Esc => {
                        app.mesh_overlay.open = false;
                        app.mesh_overlay.cursor = 0;
                        dirty = true;
                    }
                    KeyKind::Down => {
                        let max = app.mesh_overlay.candidates.len().saturating_sub(1);
                        app.mesh_overlay.cursor = (app.mesh_overlay.cursor + 1).min(max);
                        dirty = true;
                    }
                    KeyKind::Up => {
                        app.mesh_overlay.cursor = app.mesh_overlay.cursor.saturating_sub(1);
                        dirty = true;
                    }
                    _ => {}
                }
                continue;
            }

            // The `/voice` recording overlay captures all keys while open. Match on a cloned
            // phase (not a live borrow) since several arms need to mutate `app.voice` itself.
            if let Some(phase) = app.voice.as_ref().map(|v| v.phase.clone()) {
                match phase {
                    forge_tui::VoicePhase::Error(_) => {
                        // Any key dismisses early; it also auto-closes after ~2s (ticked below).
                        app.voice = None;
                        voice_error_until = None;
                        dirty = true;
                    }
                    forge_tui::VoicePhase::Downloading { .. } => {
                        if matches!(key, KeyKind::Esc) {
                            // `forge_voice::ensure_model` has no cancel token — the download
                            // finishes in the background and its result is simply never looked
                            // at again (the receivers below are dropped).
                            app.voice = None;
                            voice_download_progress_rx = None;
                            voice_download_done_rx = None;
                            app.note("voice: cancelled");
                            dirty = true;
                        }
                    }
                    forge_tui::VoicePhase::Recording { .. } => match key {
                        KeyKind::Esc => {
                            if let Some(h) = voice_handle.take() {
                                h.cancel();
                            }
                            if voice_ptt_active {
                                tui.pop_voice_ptt();
                                voice_ptt_active = false;
                            }
                            voice_started_at = None;
                            voice_model_path = None;
                            app.voice = None;
                            app.note("voice: cancelled");
                            dirty = true;
                        }
                        KeyKind::Enter => {
                            if let (Some(handle), Some(model_path)) =
                                (voice_handle.take(), voice_model_path.clone())
                            {
                                if voice_ptt_active {
                                    tui.pop_voice_ptt();
                                    voice_ptt_active = false;
                                }
                                voice_started_at = None;
                                voice_transcript_rx =
                                    Some(start_voice_transcribe(&mut app, handle, model_path));
                                dirty = true;
                            }
                        }
                        KeyKind::Char('r') => {
                            if let Some(h) = voice_handle.take() {
                                h.cancel();
                            }
                            if voice_ptt_active {
                                tui.pop_voice_ptt();
                                voice_ptt_active = false;
                            }
                            match forge_voice::Recorder::start() {
                                Ok(new_handle) => {
                                    voice_ptt_active = tui.push_voice_ptt();
                                    voice_handle = Some(new_handle);
                                    voice_started_at = Some(Instant::now());
                                    app.voice =
                                        Some(forge_tui::VoiceOverlay::recording(voice_ptt_active));
                                    app.note("voice: restarted");
                                }
                                Err(e) => {
                                    voice_started_at = None;
                                    voice_model_path = None;
                                    voice_error_until =
                                        Some(show_voice_error(&mut app, &e.to_string()));
                                }
                            }
                            dirty = true;
                        }
                        _ => {}
                    },
                    forge_tui::VoicePhase::Transcribing => {
                        // Frozen: whisper runs off-thread via `spawn_blocking`, which has no
                        // cancel handle — swallow keys until the result (or failure) lands.
                    }
                }
                continue;
            }

            // The @path file-path picker is modal while open.
            if app.at_picker.open
                && matches!(key, KeyKind::Enter)
                && app.at_picker.selected_path().is_none()
            {
                app.at_picker.close();
            }
            if app.at_picker.open {
                match key {
                    KeyKind::Esc => app.at_picker.close(),
                    KeyKind::Up => app.at_picker.move_up(),
                    KeyKind::Down => app.at_picker.move_down(),
                    KeyKind::PageUp => app.at_picker.page_up(6),
                    KeyKind::PageDown => app.at_picker.page_down(6),
                    KeyKind::Tab | KeyKind::Enter => app.accept_at_path(),
                    KeyKind::Char(_)
                    | KeyKind::Backspace
                    | KeyKind::DeleteForward
                    | KeyKind::DeleteWordBack
                    | KeyKind::KillLineBack
                    | KeyKind::KillLineForward
                    | KeyKind::Left
                    | KeyKind::Right
                    | KeyKind::WordLeft
                    | KeyKind::WordRight
                    | KeyKind::Home
                    | KeyKind::End => {
                        // Readline editing keeps working under the picker; it re-syncs to
                        // whatever `@token` the cursor is now in (and closes if none).
                        let _ = app.edit_key(key);
                        sync_at_picker_to_at_token(&mut app);
                    }
                    KeyKind::CycleTemper
                    | KeyKind::ToggleSubagentDetail
                    | KeyKind::ToggleToolCard
                    | KeyKind::ToggleEffortSlider
                    | KeyKind::SkipModel
                    | KeyKind::TierUp
                    | KeyKind::TierDown
                    | KeyKind::ToggleReasoning
                    | KeyKind::OpenKeybindConfig
                    | KeyKind::ModelPicker
                    | KeyKind::EffortCycle
                    | KeyKind::TemperCycle
                    | KeyKind::CopyLast
                    | KeyKind::ShowHelp
                    | KeyKind::SaveCheckpoint
                    | KeyKind::NewSession
                    | KeyKind::UndoWrite
                    | KeyKind::CompactSession
                    | KeyKind::ReloadConfig => {}
                    _ => {}
                }
                continue;
            }

            // The session/checkpoint picker is modal too: arrows navigate, typing filters, Enter
            // acts on the selection (resume / rewind), Esc cancels.
            if app.picker.open {
                match app.picker.digit_shortcut(key) {
                    KeyKind::Esc => {
                        // In the models browser, Esc from a drilled-in provider steps back to the
                        // provider list rather than closing the whole picker.
                        if app.picker.kind == Some(forge_tui::PickerKind::Models)
                            && app.models_drilled.is_some()
                        {
                            open_models_root(&session, &mut app).await?;
                        } else if app.picker.kind == Some(forge_tui::PickerKind::ModelRung) {
                            // Step two is a drill-in: Esc goes back to the model list, matching
                            // how Esc behaves inside the models browser.
                            open_model_pin_picker(&session, &mut app, "").await?;
                        } else if app.picker.kind == Some(forge_tui::PickerKind::RewindAction) {
                            open_checkpoint_picker(&session, &mut app, "rewind to a message")
                                .await?;
                        } else {
                            app.models_drilled = None;
                            app.models_pin_mode = false;
                            if app.picker.kind == Some(forge_tui::PickerKind::Duel) {
                                // Dropping `duel_state` drops every candidate's `WorktreeGuard`,
                                // removing its worktree dir + branch — no merge, no routing record.
                                duel_state = None;
                                app.note("⚔ duel discarded — no candidate was merged");
                            }
                            app.picker.close();
                        }
                    }
                    KeyKind::Up => app.picker.move_up(),
                    KeyKind::Down => app.picker.move_down(),
                    KeyKind::PageUp => app.picker.page_up(picker_page_rows(tui.height())),
                    KeyKind::PageDown => app.picker.page_down(picker_page_rows(tui.height())),
                    KeyKind::Home => app.picker.home(),
                    KeyKind::End => app.picker.end(),
                    // `->` on a pinnable model opens its effort rungs (the `>` affordance in the
                    // row). Enter still pins at the best value, so the second step is opt-in for
                    // when the trade matters rather than a keystroke everyone pays.
                    KeyKind::Right if app.picker.kind == Some(forge_tui::PickerKind::ModelPin) => {
                        if let Some(row) = app.picker.selected_row().cloned() {
                            if row.id != "mesh" {
                                let model_id =
                                    forge_provider::normalize_model_id(&row.id).into_owned();
                                open_model_rung_picker(&session, &mut app, &model_id).await?;
                            }
                        }
                    }
                    KeyKind::Tab if app.picker.kind == Some(forge_tui::PickerKind::Sessions) => {
                        let query = app.picker.query.clone();
                        app.show_archived = !app.show_archived;
                        if let Err(error) = open_sessions_picker(&mut app, &query) {
                            app.note(&format!("⚠ could not list sessions: {error:#}"));
                        }
                    }
                    KeyKind::DeleteWordBack
                        if app.picker.kind == Some(forge_tui::PickerKind::Sessions) =>
                    {
                        if let Some(row) = app.picker.selected_row().cloned() {
                            if !row.id.starts_with("observe:") {
                                match crate::open_store().map(std::sync::Arc::new) {
                                    Ok(store) => {
                                        let current = row.id == app.session_id;
                                        delete_flow::open(&mut app, &store, &row.id, current).await;
                                    }
                                    Err(error) => {
                                        app.note(&format!("⚠ could not open the store: {error:#}"));
                                    }
                                }
                            }
                        }
                    }
                    KeyKind::DeleteForward
                        if app.picker.kind == Some(forge_tui::PickerKind::Access) =>
                    {
                        if let Some(row) = app.picker.selected_row().cloned() {
                            access_menu::delete(&mut app, &row);
                        }
                    }
                    KeyKind::DeleteForward
                        if app.picker.kind == Some(forge_tui::PickerKind::Sessions) =>
                    {
                        if let Some(row) = app.picker.selected_row() {
                            if !row.id.starts_with("observe:") {
                                let id = row.id.clone();
                                let query = app.picker.query.clone();
                                // A store that cannot be opened or written is reported, never
                                // fatal: `?` out of this loop ends the whole chat.
                                let outcome = toggle_session_archive(&id)
                                    .and_then(|()| open_sessions_picker(&mut app, &query));
                                if let Err(error) = outcome {
                                    app.note(&format!("⚠ could not update the session: {error:#}"));
                                }
                            }
                        }
                    }
                    KeyKind::Enter => {
                        let chosen = app.picker.selected_row().cloned();
                        let kind = app.picker.kind;
                        // The models browser drills (provider → models) on Enter instead of
                        // resolving; model rows are terminal. Keep the picker open either way.
                        // Exception: in pin-mode (bare `/model`) a leaf model row closes the picker
                        // and pins the selected model.
                        if kind == Some(forge_tui::PickerKind::Models) {
                            if let Some(row) = chosen {
                                if app.models_drilled.is_none() && !row.id.contains("::") {
                                    // Provider-level row → drill in.
                                    open_models_provider(&session, &mut app, &row.id).await?;
                                } else if row.id.contains("::") && app.models_pin_mode {
                                    // Leaf model row in pin-mode → pin it and close. `try_lock`
                                    // when available (idle), else fire-and-forget — same reasoning
                                    // as tier_up above; the picker is reachable mid-turn too.
                                    let model_id =
                                        forge_provider::normalize_model_id(&row.id).into_owned();
                                    // PreModelSwitch hooks may refuse; the session says why.
                                    let mut pinned = true;
                                    if let Ok(mut s) = session.try_lock() {
                                        pinned = s
                                            .request_model_switch(Some(model_id.clone()), "picker")
                                            .await
                                            .is_ok();
                                    } else {
                                        let s = session.clone();
                                        let m = model_id.clone();
                                        tokio::spawn(async move {
                                            let _ = s
                                                .lock()
                                                .await
                                                .request_model_switch(Some(m), "picker")
                                                .await;
                                        });
                                    }
                                    app.models_pin_mode = false;
                                    app.models_drilled = None;
                                    app.picker.close();
                                    if pinned {
                                        app.note(&format!(
                                            "⊕ model pinned: {model_id} (clears with /model)"
                                        ));
                                    }
                                }
                            }
                            continue;
                        }
                        app.picker.close();
                        if let (Some(row), Some(kind)) = (chosen, kind) {
                            if kind == forge_tui::PickerKind::AssayChoice {
                                // Assay runs as a background task (like a turn) so the spinner
                                // ticks while critics + verification run.
                                turn_gen += 1;
                                let lenses = std::mem::take(&mut assay_lenses);
                                let scope = std::mem::replace(
                                    &mut assay_scope,
                                    forge_types::AssayScope::Repo,
                                );
                                turn_handle = spawn_assay(
                                    row.id == "cleanup",
                                    lenses,
                                    scope,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                )
                                .await?;
                            } else if kind == forge_tui::PickerKind::CopyBlocks {
                                // Enter copies the selected candidate (full response or a block) to
                                // the clipboard. Row id is the index into copy_candidates.
                                if let Some((_, text)) = row
                                    .id
                                    .parse::<usize>()
                                    .ok()
                                    .and_then(|i| app.copy_candidates.get(i).cloned())
                                {
                                    let chars = text.chars().count();
                                    copy_selection(&mut clipboard, &text);
                                    app.note(&format!("✓ copied to clipboard ({chars} chars)"));
                                    // A remote client may have driven this picker — ship the
                                    // payload in the snapshot so the phone can copy it too.
                                    if remote.is_some() {
                                        remote_copy_text = Some(text);
                                    }
                                }
                                app.copy_candidates.clear();
                            } else if kind == forge_tui::PickerKind::Duel {
                                // Merge the picked branch back, record every candidate's outcome
                                // (won only for the winner) so future routing in this repo softly
                                // favors it, then drop every guard (removes every worktree+branch —
                                // the winner's diff is already applied, so its branch isn't needed).
                                if app.picker.last_alt {
                                    turn_gen += 1;
                                    turn_handle = start_duel_pr(
                                        &mut app,
                                        &mut duel_state,
                                        &session_workspace,
                                        &done_tx,
                                        turn_gen,
                                        &mut busy,
                                        &mut busy_since,
                                        &row.id,
                                        Arc::clone(&pending_pr),
                                    );
                                } else {
                                    resolve_duel_pick(
                                        &mut app,
                                        &mut duel_state,
                                        &session_workspace,
                                        &row.id,
                                    );
                                }
                            } else if kind == forge_tui::PickerKind::Sessions
                                && row.id.starts_with("observe:")
                            {
                                let session_id = row.id.trim_start_matches("observe:").to_string();
                                let obs_store = match crate::open_store() {
                                    Ok(store) => std::sync::Arc::new(store),
                                    Err(error) => {
                                        app.note(&format!(
                                            "⚠ could not observe the session: {error:#}"
                                        ));
                                        dirty = true;
                                        continue;
                                    }
                                };
                                let start_event_id =
                                    find_starting_event_id(&obs_store, &session_id);
                                // `try_lock`: same reasoning as skip_model above — a turn parked
                                // in a permission/question prompt holds this lock for the whole
                                // prompt, and this is the main render loop.
                                let Ok(mut s) = session.try_lock() else {
                                    app.note("⚠ try again in a moment — session is busy");
                                    dirty = true;
                                    continue;
                                };
                                if let Err(error) = s.reset_resumed_hooked(&session_id).await {
                                    app.note(&format!("⚠ could not observe the session: {error}"));
                                    dirty = true;
                                    continue;
                                }
                                let (items, view) = (
                                    s.replay_items_tail(REPLAY_TAIL_MESSAGES).0,
                                    s.view_snapshot(),
                                );
                                drop(s);
                                tui.clear_screen();
                                app.clear_transcript();
                                app.note(&format!(
                                    "⚡ resumed live session {}",
                                    session_id.chars().take(8).collect::<String>()
                                ));
                                app.replay_history(&items);
                                if let Some(json) = view {
                                    app.restore_view_json(&json);
                                }
                                app.input =
                                    "⚡ Observing live MCP session — press Esc to stop".to_string();
                                observer = Some(ObserverState {
                                    session_id,
                                    store: obs_store,
                                    last_event_id: start_event_id,
                                    last_poll: std::time::Instant::now(),
                                });
                            } else if let Some(request) =
                                match picker_accept(kind, &row, &session, Some(&mut tui), &mut app)
                                    .await
                                {
                                    Ok(request) => request,
                                    Err(error) => {
                                        app.note(&format!("⚠ {error:#}"));
                                        dirty = true;
                                        None
                                    }
                                }
                            {
                                turn_gen += 1;
                                turn_handle = Some(spawn_summarize_from(
                                    request,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                        }
                    }
                    // `w` in the copy picker writes the selected candidate to a file instead of the
                    // clipboard (useful over SSH). Other chars filter the list as usual.
                    KeyKind::Char(c)
                        if app.picker.kind == Some(forge_tui::PickerKind::CopyBlocks)
                            && (c == 'w' || c == 'W') =>
                    {
                        let pick = app
                            .picker
                            .selected_row()
                            .and_then(|r| r.id.parse::<usize>().ok())
                            .and_then(|i| app.copy_candidates.get(i).cloned());
                        app.picker.close();
                        app.copy_candidates.clear();
                        if let Some((lang, text)) = pick {
                            match write_copy_to_file(&text, &lang) {
                                Ok(path) => app.note(&format!("✓ wrote to {}", path.display())),
                                Err(e) => app.note(&format!("write failed: {e}")),
                            }
                        }
                    }
                    KeyKind::Char(c) => {
                        app.picker.query.push(c);
                        app.picker.clamp();
                        augment_sessions_picker_search(&mut app);
                    }
                    KeyKind::Backspace => {
                        app.picker.query.pop();
                        app.picker.clamp();
                        augment_sessions_picker_search(&mut app);
                    }
                    KeyKind::Tab
                    | KeyKind::CycleTemper
                    | KeyKind::ToggleSubagentDetail
                    | KeyKind::ToggleToolCard
                    | KeyKind::ToggleEffortSlider
                    | KeyKind::SkipModel
                    | KeyKind::TierUp
                    | KeyKind::TierDown
                    | KeyKind::ToggleReasoning
                    | KeyKind::OpenKeybindConfig
                    | KeyKind::ModelPicker
                    | KeyKind::EffortCycle
                    | KeyKind::TemperCycle
                    | KeyKind::CopyLast
                    | KeyKind::ShowHelp
                    | KeyKind::SaveCheckpoint
                    | KeyKind::NewSession
                    | KeyKind::UndoWrite
                    | KeyKind::CompactSession
                    | KeyKind::ReloadConfig => {}
                    _ => {}
                }
                continue;
            }

            // Full-screen mode: PageUp/PageDown scroll the transcript region. The render re-clamps
            // the offset to the visible area, so an over-scroll is harmless; here we approximate the
            // page (and the follow-resume threshold) from the terminal height.
            if app.fullscreen && matches!(key, KeyKind::PageUp | KeyKind::PageDown) {
                let body = tui.height().saturating_sub(8).max(1);
                if matches!(key, KeyKind::PageUp) {
                    app.transcript_scroll_up(body as usize);
                } else {
                    let (_, max_scroll) = app.transcript_metrics(tui.width(), body);
                    app.transcript_scroll_down(body as usize, max_scroll);
                }
                dirty = true;
                continue;
            }

            // Ctrl+End jumps the transcript to the tail and resumes following (mirrors clicking the
            // floating jump-to-bottom bar).
            if app.fullscreen && matches!(key, KeyKind::JumpBottom) {
                app.transcript_to_bottom();
                dirty = true;
                continue;
            }
            if app.fullscreen && matches!(key, KeyKind::JumpPrevUser) {
                if !app.transcript_to_prev_user() {
                    app.note("no earlier message above");
                }
                dirty = true;
                continue;
            }

            // Ctrl+T expands/collapses the most recent tool card in the transcript — the keyboard
            // path to what clicking the card does, so a terminal without mouse reporting (or a
            // user whose hands are on the keys) still gets at a call's arguments and output.
            if matches!(key, KeyKind::ExternalEditor) {
                if pending.is_none() && !app.awaiting_question() {
                    let editor = forge_tui::external_editor_command();
                    let draft = app.input.clone();
                    match tui
                        .run_external(|| forge_tui::edit_in_external_editor(&editor, &draft))?
                    {
                        Ok(text) => app.replace_input(text),
                        Err(e) => app.note(&format!("⚠ {e}")),
                    }
                }
                dirty = true;
                continue;
            }

            if matches!(key, KeyKind::ToggleToolCard) {
                if !app.toggle_last_tool_card() {
                    app.note("no tool call to expand yet");
                }
                dirty = true;
                continue;
            }

            // Ctrl+O shows the sticky agents panel (or, with a workflow this turn, the workflow
            // view). While it has focus ↑↓ select, Enter opens the selected subagent as its own
            // session view, Esc hides it. Handled before the global Esc so Esc steps out of the
            // panel instead of quitting.
            match app.activity_key(key) {
                forge_tui::PanelKey::Unhandled => {}
                forge_tui::PanelKey::Handled => {
                    dirty = true;
                    continue;
                }
                forge_tui::PanelKey::OpenChild(id) => {
                    if !child_feed.open(&mut app, &id) {
                        app.note("could not read that subagent's session");
                    }
                    dirty = true;
                    continue;
                }
                forge_tui::PanelKey::OpenPager(idx) => {
                    if app.fullscreen {
                        // A critic has no session of its own; its output is the viewer's.
                        app.open_viewer(idx);
                        app.activity_focused = false;
                    } else {
                        // Inline: the live region is tiny, so take over a separate alternate
                        // screen for the viewer and drain events in its refresh closure.
                        tui.run_fullscreen(|| {
                            forge_tui::run_transcript_viewer(idx, || {
                                while let Ok(msg) = rx.try_recv() {
                                    match msg {
                                        UiMsg::Event(e) => app.apply(e),
                                        UiMsg::Permission { reply, .. } => {
                                            let _ = reply.send(ConfirmOutcome::Deny.into());
                                        }
                                        UiMsg::Question { reply, .. } => {
                                            let _ = reply.send(Vec::new());
                                        }
                                        UiMsg::ExpertAnswer { applied, .. } => {
                                            let _ = applied.send(false);
                                        }
                                    }
                                }
                                app.activity_views()
                            })
                        })?;
                    }
                    dirty = true;
                    continue;
                }
            }

            // Tool groups: Alt+↑/↓ focus a group, Alt+O opens or folds them all, and while a group
            // has focus ↑/↓/Enter/Space/Esc drive it (any other key lets go and falls through).
            if app.tool_group_key(key) {
                dirty = true;
                continue;
            }

            // Tab: accept the predicted next-prompt ghost text (see `render_input`) into an idle,
            // empty input — editable, never auto-sent. Every modal above already `continue`d, so
            // reaching here proves none is open; `take_suggestion_for_tab` only ever returns
            // `Some` for an empty input, and both busy/awaiting-question below clear the
            // suggestion on turn start, so it can never fire mid-turn.
            if matches!(key, KeyKind::Tab) {
                if let Some(text) = app.take_suggestion_for_tab() {
                    app.input = text;
                    app.input_cursor = app.input.len();
                    dirty = true;
                    continue;
                }
            }

            // Esc / Ctrl-C: while a turn is running it INTERRUPTS the AI (stops the response,
            // keeps Forge alive); while idle it quits. Checked before any prompt handling so the
            // user can never get wedged — interrupting also clears a pending permission/question.
            // Esc inside a permission note closes the note; the prompt answers it below.
            if matches!(key, KeyKind::Esc) && app.permission_note().is_none() {
                if busy {
                    // The turn may have ended since the last frame, its closing events and done
                    // signal still queued. Show what it said first, and if it had in fact finished
                    // there is nothing to stop: the done signal settles it below.
                    ui_events::apply_ui_msgs(
                        &rx,
                        &mut app,
                        &mut steer_tracker,
                        &mut queued_prompts,
                        ui_events::PromptState {
                            pending: &mut pending,
                            pending_question: &mut pending_question,
                            prompt_seq: &mut prompt_seq,
                            trust_hint: ui_events::TrustHintInputs {
                                rules: &hint_rules,
                                workspace: &hint_workspace,
                            },
                        },
                    );
                    if ui_events::esc_has_nothing_to_stop(
                        app.done,
                        turn_handle.as_ref().is_some_and(|h| h.is_finished()),
                        loop_state.is_some() || goal_state.is_some(),
                    ) {
                        // Leave the rest of this batch of input for the next pass, after the done
                        // signal has cleared `busy`: keys typed behind the Esc (`/quit`) would
                        // otherwise still meet a turn that is already over.
                        dirty = true;
                        break;
                    }
                    if let Some(mut h) = turn_handle.take() {
                        // Cancel the turn task; its DoneGuard drop releases the lock. A task past
                        // its last await runs on to its result event, so wait for it to stop and
                        // take what it said: a turn that finished anyway is not interrupted.
                        let waits = pending.is_none() && pending_question.is_none();
                        ui_events::stop_turn_task(&mut h, waits).await;
                        ui_events::apply_ui_msgs(
                            &rx,
                            &mut app,
                            &mut steer_tracker,
                            &mut queued_prompts,
                            ui_events::PromptState {
                                pending: &mut pending,
                                pending_question: &mut pending_question,
                                prompt_seq: &mut prompt_seq,
                                trust_hint: ui_events::TrustHintInputs {
                                    rules: &hint_rules,
                                    workspace: &hint_workspace,
                                },
                            },
                        );
                        if ui_events::esc_has_nothing_to_stop(
                            app.done,
                            false,
                            loop_state.is_some() || goal_state.is_some(),
                        ) {
                            dirty = true;
                            break;
                        }
                    }
                    ui_events::record_user_interrupt(&session, &app.session_id);
                    turn_gen += 1; // discard the aborted turn's (now stale) done-signal
                    while rx.try_recv().is_ok() {} // nothing more is coming; drop any leftover
                    busy = false;
                    loop_state = None; // a `/loop` in progress stops on interrupt
                    abandon_goal(&mut goal_state, &mut app); // a `/goal` in progress stops on interrupt
                    pending = None;
                    pending_question = None;
                    app.prompt = None;
                    app.clear_question();
                    // A live workflow run's WorkflowFinished will never arrive (its emitting
                    // task just died with the turn) — close it out as interrupted so the status
                    // band doesn't freeze and later turns don't inherit `active`.
                    finish_interrupted_presenter(&mut app); // flush any partial reply
                    if let Some(next) =
                        steer_tracker.interrupted(&mut queued_prompts, &steer, &mut app)
                    {
                        turn_gen += 1;
                        let (text, spawn): (String, SpawnFn) = match next {
                            InterruptNext::Fresh(t) => (t, spawn_turn),
                            InterruptNext::Resume(t) => (t, spawn_resume_turn),
                        };
                        last_prompt = Some(text.clone());
                        turn_handle = Some(spawn(
                            &text,
                            &session,
                            &done_tx,
                            turn_gen,
                            &mut app,
                            &mut busy,
                            &mut busy_since,
                        ));
                        app.note("⏹ interrupted — continuing with the next queued prompt");
                    } else {
                        app.note(INTERRUPTED_NOTE);
                        pump_queue = !queued_prompts.is_empty();
                    }
                    dirty = true;
                    continue;
                }
                // Idle Esc never quits (Ctrl-C does): a double-tap opens the rewind picker, a single
                // press arms it and the statusline says "esc again to rewind".
                if app.esc_tap() {
                    open_checkpoint_picker(&session, &mut app, "rewind to a message").await?;
                }
                dirty = true;
                continue;
            }
            if let Some((tool, reply)) = pending.take() {
                // Answering a permission prompt.
                let answer = match app.permission_key(key) {
                    Some(answer) => answer,
                    None => {
                        pending = Some((tool, reply));
                        dirty = true;
                        continue;
                    }
                };
                // MCP tools get an in-memory rule only; the session core persists the rest.
                let mcp = tool == forge_mcp::MCP_CALL || tool.contains("__");
                app.note_permission_answer(&tool, &answer, mcp);
                let _ = reply.send(answer);
                app.prompt = None;
            } else if app.awaiting_question() {
                // Answering an `ask_user` form (the turn task is blocked in `ask_form()`): the
                // form owns the keyboard; Submit/Cancel reply on the channel.
                match app.form_key(key) {
                    Some(forge_tui::FormOutcome::Submit(answers)) => {
                        if let Some(tx) = pending_question.take() {
                            let _ = tx.send(answers);
                        }
                    }
                    Some(forge_tui::FormOutcome::Cancel) => {
                        if let Some(tx) = pending_question.take() {
                            let _ = tx.send(Vec::new());
                        }
                    }
                    Some(forge_tui::FormOutcome::Open) | None => {}
                }
            } else if busy {
                // Mid-turn: let the user keep typing and QUEUE submitted prompts to run after the
                // current turn finishes (Claude Code / aider style). Only plain text editing +
                // Enter is honored here, plus ↑/↓ history recall (so a prompt queued a moment
                // ago can be recalled); palette, commands and temper-cycling wait until the turn
                // is idle. A `/command` is held back (it needs the idle session).
                if matches!(key, KeyKind::Up)
                    && app.input.is_empty()
                    && pull_back_queued(&mut queued_prompts, &steer, &mut app)
                {
                    dirty = true;
                    continue;
                }
                let outcome =
                    if prompt_history.handle_key(&key, &mut app.input, &mut app.input_cursor)
                        || app.try_delete_paste_block(key)
                    {
                        InputOutcome::Editing
                    } else {
                        app.edit_key(key)
                    };
                if let InputOutcome::Submit(raw_line) = outcome {
                    if crate::attach_paths::apply_paths(&mut app, &raw_line) {
                        dirty = true;
                        continue;
                    }
                    let (line, imgs) = app.resolve_paste_blocks(raw_line);
                    let trimmed = line.trim();
                    if route_bang(&line, true) == BangRoute::Busy {
                        app.note(BANG_BUSY_NOTE);
                        app.replace_input(line);
                    } else if trimmed.is_empty() {
                        // An image with no words: keep it in the input so it is not lost.
                        for img in imgs {
                            app.attach_image(img, "image");
                        }
                    } else if is_command_line(trimmed) {
                        let autonomous = loop_state.is_some() || goal_state.is_some();
                        match route_busy_line(trimmed, &catalog, autonomous) {
                            BusyRoute::RunNow => {
                                if let Some(refusal) = origin_refusal(trimmed) {
                                    app.note(refusal);
                                } else {
                                    prompt_history.record(&line);
                                    local_lines.push((line.clone(), false));
                                }
                            }
                            BusyRoute::Queue => {
                                prompt_history.record(&line);
                                queue_command(&mut queued_prompts, &mut app, &line);
                            }
                            BusyRoute::Refuse => app.note(refuse_note(&line).unwrap_or(
                                "⏳ that command can't run mid-turn and was not queued — finish or Esc, then retype it",
                            )),
                            BusyRoute::RefuseAutonomous => app.note(REFUSE_AUTONOMOUS_NOTE),
                        }
                    } else {
                        prompt_history.record(&line);
                        queue_prompt(
                            &mut queued_prompts,
                            &steer,
                            &mut app,
                            line,
                            imgs,
                            tui_config.chat.follow_up.steers(),
                        );
                    }
                }
                dirty = true;
            } else if matches!(key, KeyKind::CycleTemper) {
                // SHIFT+TAB: cycle the operating temper (idle only — never mid-turn).
                // `try_lock`: same reasoning as skip_model above; a no-op note on contention
                // rather than blocking the main render loop.
                let Some(new) = session.try_lock().ok().map(|mut sess| sess.cycle_temper()) else {
                    app.note("⚠ try again in a moment — session is busy");
                    dirty = true;
                    continue;
                };
                app.set_temper(new.label());
                // Remember the chosen temper as the default for the next session (best-effort).
                let _ = forge_config::write_permission_mode(new);
            } else if matches!(key, KeyKind::TemperCycle) {
                // Alt-T: same as SHIFT+TAB temper cycling but via configurable keybind.
                // `try_lock`: same reasoning as skip_model above; a no-op note on contention
                // rather than blocking the main render loop.
                let Some(new) = session.try_lock().ok().map(|mut sess| sess.cycle_temper()) else {
                    app.note("⚠ try again in a moment — session is busy");
                    dirty = true;
                    continue;
                };
                app.set_temper(new.label());
                let _ = forge_config::write_permission_mode(new);
            } else if matches!(key, KeyKind::ModelPicker) {
                // Alt-M: open the model browser in pin-mode.
                app.models_pin_mode = true;
                open_models_root(&session, &mut app).await?;
            } else if matches!(key, KeyKind::NewSession) {
                // Ctrl-N: start a fresh session (equivalent to /new).
                if let DispatchOutcome::Quit = dispatch_chat_command(
                    "/new",
                    &session,
                    Some(&mut tui),
                    &mut app,
                    &catalog,
                    &mut armed_project,
                    trust_project,
                    busy,
                    &mut assay_lenses,
                    &mut assay_scope,
                )
                .await?
                {
                    abort_turn_before_quit(
                        &mut turn_handle,
                        &mut pending,
                        &mut pending_question,
                        &mut app,
                    );
                    quit = true;
                    break;
                }
            } else if matches!(key, KeyKind::SaveCheckpoint) {
                // Ctrl-S: save a checkpoint (equivalent to /checkpoint).
                if let DispatchOutcome::Quit = dispatch_chat_command(
                    "/checkpoint",
                    &session,
                    Some(&mut tui),
                    &mut app,
                    &catalog,
                    &mut armed_project,
                    trust_project,
                    busy,
                    &mut assay_lenses,
                    &mut assay_scope,
                )
                .await?
                {
                    abort_turn_before_quit(
                        &mut turn_handle,
                        &mut pending,
                        &mut pending_question,
                        &mut app,
                    );
                    quit = true;
                    break;
                }
            } else if matches!(key, KeyKind::UndoWrite) {
                // Ctrl-Z: undo last write (equivalent to /undo).
                if let DispatchOutcome::Quit = dispatch_chat_command(
                    "/undo",
                    &session,
                    Some(&mut tui),
                    &mut app,
                    &catalog,
                    &mut armed_project,
                    trust_project,
                    busy,
                    &mut assay_lenses,
                    &mut assay_scope,
                )
                .await?
                {
                    abort_turn_before_quit(
                        &mut turn_handle,
                        &mut pending,
                        &mut pending_question,
                        &mut app,
                    );
                    quit = true;
                    break;
                }
            } else if matches!(key, KeyKind::CompactSession) {
                // Alt-L (configurable `compact`): compact the conversation, like /compact.
                match dispatch_chat_command(
                    "/compact",
                    &session,
                    Some(&mut tui),
                    &mut app,
                    &catalog,
                    &mut armed_project,
                    trust_project,
                    busy,
                    &mut assay_lenses,
                    &mut assay_scope,
                )
                .await?
                {
                    DispatchOutcome::RunCompact => {
                        turn_gen += 1;
                        turn_handle = Some(spawn_compact(
                            &session,
                            &done_tx,
                            turn_gen,
                            &mut app,
                            &mut busy,
                            &mut busy_since,
                        ));
                    }
                    DispatchOutcome::RunBtw { question } => {
                        start_btw(question, &session, &mut app, busy);
                    }
                    DispatchOutcome::Quit => {
                        abort_turn_before_quit(
                            &mut turn_handle,
                            &mut pending,
                            &mut pending_question,
                            &mut app,
                        );
                        quit = true;
                        break;
                    }
                    _ => {}
                }
            } else if app.welcome_key(&key) {
                dirty = true;
            } else if prompt_history.handle_key(&key, &mut app.input, &mut app.input_cursor) {
                // ↑ on the first row (or ↓) browses prompt history; ↑ on a lower row of a
                // multiline draft just moves the cursor.
                dirty = true;
            } else {
                let pre_edit_len = app.input.len();
                let outcome = if app.try_delete_paste_block(key) {
                    InputOutcome::Editing
                } else {
                    app.edit_key(key)
                };
                match outcome {
                    InputOutcome::Submit(raw_line) => {
                        if crate::attach_paths::apply_paths(&mut app, &raw_line) {
                            dirty = true;
                            continue;
                        }
                        let (line, mut submit_images) = app.resolve_paste_blocks(raw_line);
                        prompt_history.record(&line);
                        // `!cmd` runs in the shell; `//foo` escapes to a literal prompt `/foo`; a
                        // bare `/cmd` typed without the palette still dispatches as a command;
                        // everything else is a prompt.
                        if let BangRoute::Run(cmd) = route_bang(&line, false) {
                            for img in std::mem::take(&mut submit_images) {
                                app.attach_image(img, "image");
                            }
                            turn_gen += 1;
                            turn_handle = Some(spawn_bang(
                                cmd,
                                tui_config.tui.respond_to_bash,
                                &session,
                                &done_tx,
                                turn_gen,
                                &mut app,
                                &mut busy,
                                &mut busy_since,
                            ));
                        } else if route_bang(&line, false) == BangRoute::Empty {
                            app.note(BANG_EMPTY_NOTE);
                        } else if let Some(rest) = line.strip_prefix("//") {
                            let (hooks, hook_workspace, hook_runner, hook_sid) = {
                                let mut s = session.lock().await;
                                s.name_from_prompt(&line);
                                (
                                    s.hooks().to_vec(),
                                    s.workspace_root().to_path_buf(),
                                    s.llm_hook_runner().await,
                                    s.id().to_string(),
                                )
                            };
                            let escaped = format!("/{rest}");
                            match forge_core::hooks_llm::with_runner(
                                hook_runner,
                                forge_core::hooks::run_prompt_hooks_for(
                                    &hooks,
                                    &escaped,
                                    Some(&hook_workspace),
                                    &hook_sid,
                                ),
                            )
                            .await
                            {
                                Err(reason) => {
                                    app.note(&format!("⎇ prompt blocked by hook: {reason}"));
                                }
                                Ok(prompt) => {
                                    if !submit_images.is_empty() {
                                        session.lock().await.attach_images(submit_images);
                                    }
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_turn(
                                        &prompt,
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                            }
                        } else if line.starts_with('/') {
                            // A command line consumes the input box; images attached earlier go
                            // back into it so a second `/image` does not drop the first.
                            for img in std::mem::take(&mut submit_images) {
                                app.attach_image(img, "image");
                            }
                            match dispatch_chat_command(
                                &line,
                                &session,
                                Some(&mut tui),
                                &mut app,
                                &catalog,
                                &mut armed_project,
                                trust_project,
                                busy,
                                &mut assay_lenses,
                                &mut assay_scope,
                            )
                            .await?
                            {
                                DispatchOutcome::Quit => {
                                    abort_turn_before_quit(
                                        &mut turn_handle,
                                        &mut pending,
                                        &mut pending_question,
                                        &mut app,
                                    );
                                    quit = true;
                                    break;
                                }
                                DispatchOutcome::Handled => {}
                                DispatchOutcome::RunTurn {
                                    prompt,
                                    guidance,
                                    tier,
                                } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_turn_with(
                                        prompt,
                                        guidance,
                                        tier,
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::RunCompact => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_compact(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::RunRefine {
                                    instructions,
                                    global,
                                } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_refine(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                        instructions,
                                        global,
                                    ));
                                }
                                DispatchOutcome::RunBtw { question } => {
                                    start_btw(question, &session, &mut app, busy);
                                }
                                DispatchOutcome::RunSavedWorkflow { name, args } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_saved_workflow(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                        name,
                                        args,
                                    ));
                                }
                                DispatchOutcome::RunDuel { spec } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_duel(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                        spec,
                                        Arc::clone(&pending_duel),
                                    ));
                                }
                                DispatchOutcome::StartLoop {
                                    prompt,
                                    gates,
                                    max_tokens,
                                    max_minutes,
                                } => {
                                    turn_gen += 1;
                                    loop_state = Some(LoopState::new(
                                        turn_gen,
                                        gates,
                                        max_tokens,
                                        max_minutes,
                                    ));
                                    app.note("↻ loop started — Esc to stop");
                                    arm_run_budget(
                                        &session,
                                        loop_state.as_ref().map(|s| &s.budget),
                                    );
                                    turn_handle = Some(spawn_turn_with(
                                        prompt,
                                        vec![LOOP_GUIDANCE.to_string()],
                                        None,
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::StartGoal {
                                    prompt,
                                    goal,
                                    gates,
                                    max_tokens,
                                    max_minutes,
                                } => {
                                    turn_gen += 1;
                                    goal_state = Some(GoalState::begin(
                                        &mut app,
                                        turn_gen,
                                        goal,
                                        gates,
                                        max_tokens,
                                        max_minutes,
                                    ));
                                    app.note("🎯 goal started — Esc to stop");
                                    arm_run_budget(
                                        &session,
                                        goal_state.as_ref().map(|s| &s.budget),
                                    );
                                    turn_handle = Some(spawn_turn_with(
                                        prompt,
                                        vec![GOAL_GUIDANCE.to_string()],
                                        Some(forge_types::TaskTier::Complex),
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::PendingMesh(rx) => {
                                    mesh_load_rx = Some(rx);
                                }
                                DispatchOutcome::PendingUsage(rx) => {
                                    usage_load_rx = Some(rx);
                                }
                                DispatchOutcome::PendingVoice(start) => {
                                    apply_voice_start(
                                        start,
                                        &mut tui,
                                        &mut app,
                                        &mut voice_handle,
                                        &mut voice_model_path,
                                        &mut voice_download_progress_rx,
                                        &mut voice_download_done_rx,
                                        &mut voice_started_at,
                                        &mut voice_error_until,
                                        &mut voice_ptt_active,
                                    );
                                }
                                DispatchOutcome::ToggleRemote { exposure } => {
                                    toggle_remote(
                                        &mut remote,
                                        &mut app,
                                        &mut tui,
                                        exposure,
                                        &tui_config.remote,
                                        remote_history.clone(),
                                        &remote_workspace,
                                    )
                                    .await?;
                                    // Fresh server, fresh watch channel — reset the change-only
                                    // broadcast dedup so the first frame always goes out.
                                    last_remote_snap = None;
                                }
                                DispatchOutcome::CopyToClipboard(text) => {
                                    let chars = text.chars().count();
                                    copy_selection(&mut clipboard, &text);
                                    app.note(&format!(
                                        "✓ copied response to clipboard ({chars} chars)"
                                    ));
                                    if remote.is_some() {
                                        remote_copy_text = Some(text);
                                    }
                                }
                            }
                        } else if pin_check::hold_prompt_for_unavailable_model(
                            &session, &mut app, &line,
                        )
                        .await
                        {
                            for img in std::mem::take(&mut submit_images) {
                                app.attach_image(img, "image");
                            }
                            dirty = true;
                        } else {
                            let (hooks, hook_workspace, hook_runner, hook_sid) = {
                                let mut s = session.lock().await;
                                s.name_from_prompt(&line);
                                (
                                    s.hooks().to_vec(),
                                    s.workspace_root().to_path_buf(),
                                    s.llm_hook_runner().await,
                                    s.id().to_string(),
                                )
                            };
                            match forge_core::hooks_llm::with_runner(
                                hook_runner,
                                forge_core::hooks::run_prompt_hooks_for(
                                    &hooks,
                                    &line,
                                    Some(&hook_workspace),
                                    &hook_sid,
                                ),
                            )
                            .await
                            {
                                Err(reason) => {
                                    app.note(&format!("⎇ prompt blocked by hook: {reason}"));
                                }
                                Ok(prompt) => {
                                    // Attach any images pasted/added into this prompt as vision
                                    // input for the turn about to run.
                                    if !submit_images.is_empty() {
                                        session.lock().await.attach_images(submit_images);
                                    }
                                    // Expand `@path` mentions: read those files and ride their
                                    // contents along as turn guidance, leaving the echoed line clean.
                                    attach_at_images(&prompt, None, &session, &mut app).await;
                                    let (mut file_blocks, included, skipped) =
                                        expand_at_files(&prompt);
                                    file_blocks.extend(
                                        crate::mentions::apply(
                                            &prompt,
                                            std::path::Path::new("."),
                                            &session,
                                            &mut app,
                                        )
                                        .await,
                                    );
                                    if !included.is_empty() {
                                        app.note(&format!("📎 included {}", included.join(", ")));
                                    }
                                    for s in &skipped {
                                        app.note(&format!("⚠ skipped {s}"));
                                    }
                                    last_prompt = Some(prompt.clone());
                                    // A genuinely new prompt — any Ctrl+K skips from a PREVIOUS
                                    // request no longer apply to this one.
                                    skip_model_excludes.clear();
                                    turn_gen += 1;
                                    turn_handle = Some(if file_blocks.is_empty() {
                                        spawn_turn(
                                            &prompt,
                                            &session,
                                            &done_tx,
                                            turn_gen,
                                            &mut app,
                                            &mut busy,
                                            &mut busy_since,
                                        )
                                    } else {
                                        spawn_turn_with(
                                            prompt.clone(),
                                            file_blocks,
                                            None,
                                            &session,
                                            &done_tx,
                                            turn_gen,
                                            &mut app,
                                            &mut busy,
                                            &mut busy_since,
                                        )
                                    });
                                }
                            }
                        }
                    }
                    InputOutcome::Quit => {
                        quit = true;
                        break;
                    }
                    InputOutcome::Editing => {
                        if app.input.len() != pre_edit_len {
                            prompt_history.end_browse();
                        }
                        // `/command` anywhere on the line opens the palette; `@path` opens the
                        // file picker. They are mutually exclusive — slash wins at cursor.
                        // Cursor-anchored, same as `sync_palette_to_slash_token`: `slash_token_at`
                        // falls back to the LAST slash token on the line when the cursor isn't
                        // inside any token, so without this filter, typing args past a command
                        // name (cursor now beyond the token) re-opened the palette on every
                        // keystroke here — immediately closed again next keystroke by the OTHER
                        // (correctly filtered) palette-open branch, producing a flash/reopen loop.
                        let cur = app.input_cursor.min(app.input.len());
                        let tok = forge_tui::slash_token_at(&app.input, cur)
                            .filter(|t| cur >= t.start && cur <= t.end);
                        if let Some(tok) = tok {
                            app.at_picker.close();
                            app.palette.open_with(&tok.name);
                        } else {
                            app.palette.close();
                            sync_at_picker_to_at_token(&mut app);
                        }
                    }
                }
            }
        }
        set_remote_origin(false);
        if quit {
            break;
        }

        let apply_started = iter_started.map(|_| std::time::Instant::now());
        let applied = ui_events::apply_ui_msgs(
            &rx,
            &mut app,
            &mut steer_tracker,
            &mut queued_prompts,
            ui_events::PromptState {
                pending: &mut pending,
                pending_question: &mut pending_question,
                prompt_seq: &mut prompt_seq,
                trust_hint: ui_events::TrustHintInputs {
                    rules: &hint_rules,
                    workspace: &hint_workspace,
                },
            },
        );
        dirty |= applied;
        if let Some(started) = apply_started.filter(|_| applied) {
            forge_tui::perf::record(forge_tui::perf::Metric::Apply, started.elapsed());
        }
        // Results of background slash commands (`/doctor`, `/diff`, `/mcp reconnect`).
        dirty |= app.drain_deferred();
        let (update_changed, update_installed) = update_flow::drain(&mut app, &upd_rx);
        dirty |= update_changed | update_flow::animate(&mut app);
        upgrade_noted |= update_installed;
        dirty |= crate::reporting::poll(&mut app);

        // Drain remote-control inputs (a browser sent a prompt / answer / interrupt) and inject
        // them exactly like local keystrokes. We process the whole queue each iteration so a
        // chatty phone can't fall behind. Each input marks `dirty` (the statusline/preview may
        // change) and may spawn a turn / answer a prompt.
        {
            // Both channels feed the same injection path: `/remote`'s (the user's own browser) and
            // the fleet channel the apps are proxied into. Drained into one list first so the
            // handling below stays a single body rather than being duplicated per channel.
            let mut remote_inputs: Vec<(remote::RemoteInput, Option<bool>)> = Vec::new();
            for rc in [remote.as_mut(), fleet_control.as_mut()]
                .into_iter()
                .flatten()
            {
                while let Ok(input) = rc.input_rx.try_recv() {
                    remote_inputs.push((input, None));
                }
            }
            // Host-typed command lines ride the same dispatch path as a remote prompt (`Some`).
            remote_inputs.extend(local_lines.drain(..).map(|(text, from_queue)| {
                let input = remote::RemoteInput::Prompt {
                    text,
                    attachments: None,
                };
                (input, Some(from_queue))
            }));
            for (input, local) in remote_inputs {
                set_remote_origin(local.is_none());
                dirty = true;
                pump_queue |= local == Some(true);
                // Fleet-messaging "steer" delivery — outrank the queued backlog for the target's
                // very next turn boundary without touching an in-flight turn (mirrors the headless
                // daemon driver's `driver/submit.rs`). This TUI-attached remote loop is never the
                // target of fleet messaging in practice (only `forge serve`-hosted sessions are
                // fleet-addressable), but `RemoteInput` is one shared enum, so this normalizes
                // Steer the same way regardless: while idle there's no backlog to outrank, so it
                // behaves exactly like a normal Prompt.
                let mut queue_only = false;
                let input = match input {
                    remote::RemoteInput::QueueMove { index, text, to } => {
                        if queue_edit::move_queued(&mut queued_prompts, &steer, index, &text, to) {
                            app.set_queued(&queued_prompts);
                        } else {
                            push_remote_note(&mut remote_notes, STALE_QUEUE_EDIT_NOTE);
                        }
                        continue;
                    }
                    remote::RemoteInput::QueueSendNow { index, text } => {
                        if !busy {
                            continue;
                        }
                        if queue_edit::move_queued(&mut queued_prompts, &steer, index, &text, 0) {
                            app.set_queued(&queued_prompts);
                            remote::RemoteInput::Interrupt
                        } else {
                            push_remote_note(&mut remote_notes, STALE_QUEUE_EDIT_NOTE);
                            continue;
                        }
                    }
                    remote::RemoteInput::Queue { text, attachments } => {
                        queue_only = true;
                        remote::RemoteInput::Prompt { text, attachments }
                    }
                    remote::RemoteInput::Steer { text } if busy && !is_command_line(&text) => {
                        prompt_history.record(&text);
                        steer.push_front(text.clone());
                        forge_core::fleet::insert_into_queue(
                            &mut queued_prompts,
                            forge_core::fleet::MessageMode::Steer,
                            text,
                        );
                        app.set_queued(&queued_prompts);
                        app.note("⚡ steered — sent at this turn's next step");
                        continue;
                    }
                    remote::RemoteInput::FollowUp { text } if busy && !is_command_line(&text) => {
                        prompt_history.record(&text);
                        forge_core::fleet::insert_into_queue(
                            &mut queued_prompts,
                            forge_core::fleet::MessageMode::FollowUp,
                            text,
                        );
                        app.set_queued(&queued_prompts);
                        app.note("⏳ follow-up queued — runs when this turn finishes");
                        continue;
                    }
                    remote::RemoteInput::Steer { text }
                    | remote::RemoteInput::FollowUp { text } => remote::RemoteInput::Prompt {
                        text,
                        attachments: None,
                    },
                    other => other,
                };
                match input {
                    remote::RemoteInput::Prompt { text, attachments } => {
                        // A fresh prompt starts a fresh interaction — drop the previous notices
                        // (and the served /copy payload) so they don't linger on the page forever.
                        remote_notes.clear();
                        remote_copy_text = None;

                        // A message-correlated attachment list (mobile upload race fix) is
                        // authoritative for THIS turn when non-empty: any stale ambient upload
                        // for an unrelated adjacent message must not leak in, so it's discarded
                        // up front — image attachment happens here too (it already applied
                        // ambiently regardless of dispatch branch before this fix, so this keeps
                        // that same reach); non-image mentions are resolved into
                        // `explicit_mentions` but only actually prepended onto `text` in the
                        // plain-prompt branch below, exactly where the old ambient
                        // `remote_attach_mentions` were — so a `//`-escape or `/command` typed
                        // alongside an attachment still parses the ORIGINAL text, unchanged.
                        let has_explicit_attachments = attachments.is_some();
                        if has_explicit_attachments {
                            remote_attach_mentions.clear();
                        }
                        let remote_cwd = remote_workspace
                            .read()
                            .map(|cwd| cwd.display().to_string())
                            .unwrap_or_default();
                        let mut explicit_mentions = resolve_prompt_attachments(
                            &session,
                            &mut app,
                            &mut remote_notes,
                            &remote_cwd,
                            attachments,
                        )
                        .await;
                        // Host-only commands (`/keys`, `/anywhere`, `/delete`) never run from a
                        // remote or fleet channel: they block the host terminal on its own stdin
                        // or change what leaves the machine, so the keyboard here is the gate.
                        if local.is_none() {
                            if let Some(refusal) = remote_command_refusal(&text) {
                                push_remote_note(&mut remote_notes, refusal);
                                continue;
                            }
                        }
                        // Mid-turn: queue plain prompts to run after this turn, exactly like local
                        // typing. A `/command` follows `busy_policy`: it runs beside the turn
                        // (falls through to dispatch below), queues for the turn boundary, or is
                        // refused.
                        let busy_route = (busy && local != Some(false) && is_command_line(&text))
                            .then(|| {
                                route_busy_line(
                                    &text,
                                    &catalog,
                                    loop_state.is_some() || goal_state.is_some(),
                                )
                            });
                        if busy && local != Some(false) && busy_route != Some(BusyRoute::RunNow) {
                            let trimmed = text.trim();
                            if trimmed.is_empty() {
                                // nothing to queue
                            } else if let Some(route) = busy_route {
                                match route {
                                    BusyRoute::Queue => {
                                        prompt_history.record(&text);
                                        queue_command(&mut queued_prompts, &mut app, &text);
                                    }
                                    BusyRoute::RefuseAutonomous => app.note(REFUSE_AUTONOMOUS_NOTE),
                                    _ => app.note(
                                        "⏳ that command can't run mid-turn and was not queued — finish or Esc, then retype it",
                                    ),
                                }
                            } else {
                                prompt_history.record(&text);
                                if !queue_only {
                                    steer.push_behind(
                                        text.clone(),
                                        queue_images::prompts_ahead(&queued_prompts),
                                    );
                                }
                                queued_prompts.push(text.clone());
                                app.set_queued(&queued_prompts);
                                app.note(&format!(
                                    "⏳ queued ({} pending) — {}",
                                    queued_prompts.len(),
                                    if queue_only {
                                        "runs when this turn finishes"
                                    } else {
                                        "sent at this turn's next step"
                                    }
                                ));
                            }
                        } else if let Some(rest) = text.strip_prefix("//") {
                            let (hooks, hook_workspace, hook_runner, hook_sid) = {
                                let mut s = session.lock().await;
                                s.name_from_prompt(&text);
                                (
                                    s.hooks().to_vec(),
                                    s.workspace_root().to_path_buf(),
                                    s.llm_hook_runner().await,
                                    s.id().to_string(),
                                )
                            };
                            let escaped = format!("/{rest}");
                            if let Ok(prompt) = forge_core::hooks_llm::with_runner(
                                hook_runner,
                                forge_core::hooks::run_prompt_hooks_for(
                                    &hooks,
                                    &escaped,
                                    Some(&hook_workspace),
                                    &hook_sid,
                                ),
                            )
                            .await
                            {
                                turn_gen += 1;
                                turn_handle = Some(spawn_turn(
                                    &prompt,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                        } else if text.starts_with('/') {
                            match dispatch_chat_command(
                                &text,
                                &session,
                                Some(&mut tui),
                                &mut app,
                                &catalog,
                                &mut armed_project,
                                trust_project,
                                busy,
                                &mut assay_lenses,
                                &mut assay_scope,
                            )
                            .await?
                            {
                                DispatchOutcome::Quit => {
                                    abort_turn_before_quit(
                                        &mut turn_handle,
                                        &mut pending,
                                        &mut pending_question,
                                        &mut app,
                                    );
                                    quit = true;
                                    break;
                                }
                                DispatchOutcome::RunTurn {
                                    prompt,
                                    guidance,
                                    tier,
                                } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_turn_with(
                                        prompt,
                                        guidance,
                                        tier,
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::RunCompact => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_compact(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::RunRefine {
                                    instructions,
                                    global,
                                } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_refine(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                        instructions,
                                        global,
                                    ));
                                }
                                DispatchOutcome::RunBtw { question } => {
                                    start_btw(question, &session, &mut app, busy);
                                }
                                DispatchOutcome::RunSavedWorkflow { name, args } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_saved_workflow(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                        name,
                                        args,
                                    ));
                                }
                                DispatchOutcome::RunDuel { spec } => {
                                    turn_gen += 1;
                                    turn_handle = Some(spawn_duel(
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                        spec,
                                        Arc::clone(&pending_duel),
                                    ));
                                }
                                DispatchOutcome::StartLoop {
                                    prompt,
                                    gates,
                                    max_tokens,
                                    max_minutes,
                                } => {
                                    turn_gen += 1;
                                    loop_state = Some(LoopState::new(
                                        turn_gen,
                                        gates,
                                        max_tokens,
                                        max_minutes,
                                    ));
                                    app.note("↻ loop started — Esc to stop");
                                    arm_run_budget(
                                        &session,
                                        loop_state.as_ref().map(|s| &s.budget),
                                    );
                                    turn_handle = Some(spawn_turn_with(
                                        prompt,
                                        vec![LOOP_GUIDANCE.to_string()],
                                        None,
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::StartGoal {
                                    prompt,
                                    goal,
                                    gates,
                                    max_tokens,
                                    max_minutes,
                                } => {
                                    turn_gen += 1;
                                    goal_state = Some(GoalState::begin(
                                        &mut app,
                                        turn_gen,
                                        goal,
                                        gates,
                                        max_tokens,
                                        max_minutes,
                                    ));
                                    app.note("🎯 goal started — Esc to stop");
                                    arm_run_budget(
                                        &session,
                                        goal_state.as_ref().map(|s| &s.budget),
                                    );
                                    turn_handle = Some(spawn_turn_with(
                                        prompt,
                                        vec![GOAL_GUIDANCE.to_string()],
                                        Some(forge_types::TaskTier::Complex),
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    ));
                                }
                                DispatchOutcome::Handled => {}
                                DispatchOutcome::PendingMesh(rx) => {
                                    // The overlay opens loading=true and is projected into
                                    // `Snapshot::overlay`, so the phone sees it live.
                                    mesh_load_rx = Some(rx);
                                }
                                DispatchOutcome::PendingUsage(rx) => {
                                    usage_load_rx = Some(rx);
                                }
                                DispatchOutcome::PendingVoice(start) => {
                                    // Recording happens on the HOST (where the mic actually is)
                                    // regardless of which device issued `/voice` — same as every
                                    // other remotely-triggered command.
                                    apply_voice_start(
                                        start,
                                        &mut tui,
                                        &mut app,
                                        &mut voice_handle,
                                        &mut voice_model_path,
                                        &mut voice_download_progress_rx,
                                        &mut voice_download_done_rx,
                                        &mut voice_started_at,
                                        &mut voice_error_until,
                                        &mut voice_ptt_active,
                                    );
                                }
                                DispatchOutcome::ToggleRemote { .. } => {
                                    // Can't be honored here: this drain runs under the
                                    // `remote.as_mut()` borrow that toggling would destroy.
                                    // Silence looked like a swallowed command — say so instead.
                                    push_remote_note(
                                        &mut remote_notes,
                                        "⚠ /remote can only be toggled from the TUI",
                                    );
                                }
                                DispatchOutcome::CopyToClipboard(text) => {
                                    let chars = text.chars().count();
                                    copy_selection(&mut clipboard, &text);
                                    push_remote_note(
                                        &mut remote_notes,
                                        &format!(
                                            "✓ copied on the host ({chars} chars) — tap “Copy here” below for this device"
                                        ),
                                    );
                                    // Ship the payload in the snapshot so the PHONE can copy it.
                                    remote_copy_text = Some(text);
                                }
                            }
                        } else {
                            // Uploaded text files ride this prompt as @path mentions — the
                            // explicit, message-correlated list (if this prompt carried one) is
                            // authoritative; otherwise fall back to exactly the old ambient
                            // `Attach`-then-`Prompt` behavior.
                            let text = if has_explicit_attachments {
                                prepend_attach_mentions(&mut explicit_mentions, text)
                            } else {
                                prepend_attach_mentions(&mut remote_attach_mentions, text)
                            };
                            let (hooks, hook_workspace, hook_runner, hook_sid) = {
                                let mut s = session.lock().await;
                                s.name_from_prompt(&text);
                                (
                                    s.hooks().to_vec(),
                                    s.workspace_root().to_path_buf(),
                                    s.llm_hook_runner().await,
                                    s.id().to_string(),
                                )
                            };
                            if let Ok(prompt) = forge_core::hooks_llm::with_runner(
                                hook_runner,
                                forge_core::hooks::run_prompt_hooks_for(
                                    &hooks,
                                    &text,
                                    Some(&hook_workspace),
                                    &hook_sid,
                                ),
                            )
                            .await
                            {
                                // Expand `@path` mentions exactly like the local submit path
                                // (the remote prompt used to skip this — uploads made the gap
                                // load-bearing).
                                attach_at_images(
                                    &prompt,
                                    Some(&hook_workspace),
                                    &session,
                                    &mut app,
                                )
                                .await;
                                let (mut file_blocks, included, skipped) = expand_at_files(&prompt);
                                file_blocks.extend(
                                    crate::mentions::apply(
                                        &prompt,
                                        &hook_workspace,
                                        &session,
                                        &mut app,
                                    )
                                    .await,
                                );
                                if !included.is_empty() {
                                    app.note(&format!("📎 included {}", included.join(", ")));
                                }
                                for s in &skipped {
                                    app.note(&format!("⚠ skipped {s}"));
                                }
                                turn_gen += 1;
                                turn_handle = Some(if file_blocks.is_empty() {
                                    spawn_turn(
                                        &prompt,
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    )
                                } else {
                                    spawn_turn_with(
                                        prompt.clone(),
                                        file_blocks,
                                        None,
                                        &session,
                                        &done_tx,
                                        turn_gen,
                                        &mut app,
                                        &mut busy,
                                        &mut busy_since,
                                    )
                                });
                            }
                        }
                    }
                    remote::RemoteInput::Attach { path, image } => {
                        let remote_cwd = remote_workspace
                            .read()
                            .map(|cwd| cwd.display().to_string())
                            .unwrap_or_default();
                        handle_remote_attach(
                            &session,
                            &mut app,
                            &mut remote_attach_mentions,
                            &remote_cwd,
                            path,
                            image,
                        )
                        .await;
                    }
                    remote::RemoteInput::Allow {
                        yes,
                        seq,
                        note,
                        scope,
                    } => {
                        // The seq must target the prompt pending NOW: a new prompt can be
                        // installed in the SAME loop iteration (UiMsg drain runs just above),
                        // so an un-gated Allow could approve a newer, more dangerous prompt
                        // the operator never saw.
                        if !remote::prompt_seq_current(prompt_seq, seq) {
                            push_remote_note(
                                &mut remote_notes,
                                "⚠ stale answer ignored — the prompt changed; review the current one",
                            );
                        } else if let Some((tool, reply)) = pending.take() {
                            let _ = reply.send(remote::allow_reply(
                                yes,
                                note.as_deref(),
                                scope.as_deref(),
                            ));
                            app.prompt = None;
                            if yes {
                                app.note(&format!("✓ remote allowed {tool}"));
                            } else {
                                app.note(&format!("✗ remote denied {tool}"));
                            }
                        }
                    }
                    remote::RemoteInput::Answer { text, seq } => {
                        if !remote::prompt_seq_current(prompt_seq, seq) {
                            push_remote_note(
                                &mut remote_notes,
                                "⚠ stale answer ignored — the prompt changed; review the current one",
                            );
                        } else if app.awaiting_question() {
                            match app.resolve_remote_answer(&text) {
                                forge_tui::app::RemoteAnswer::Complete(answers) => {
                                    if let Some(tx) = pending_question.take() {
                                        let _ = tx.send(answers);
                                    }
                                }
                                forge_tui::app::RemoteAnswer::Partial => {}
                                forge_tui::app::RemoteAnswer::Invalid => {
                                    app.note("⚠ remote answer was invalid — re-asking");
                                }
                            }
                        }
                    }
                    remote::RemoteInput::Interrupt => {
                        if busy {
                            if let Some(h) = turn_handle.take() {
                                h.abort();
                            }
                            ui_events::record_user_interrupt(&session, &app.session_id);
                            turn_gen += 1;
                            while rx.try_recv().is_ok() {}
                            busy = false;
                            loop_state = None;
                            abandon_goal(&mut goal_state, &mut app);
                            pending = None;
                            pending_question = None;
                            app.prompt = None;
                            app.clear_question();
                            // Match the local interrupt path: the task that would have emitted
                            // WorkflowFinished was just aborted, so close the active workflow
                            // before a queued replacement turn starts.
                            finish_interrupted_presenter(&mut app);
                            if let Some(next) =
                                steer_tracker.interrupted(&mut queued_prompts, &steer, &mut app)
                            {
                                let (text, spawn): (String, SpawnFn) = match next {
                                    InterruptNext::Fresh(t) => (t, spawn_turn),
                                    InterruptNext::Resume(t) => (t, spawn_resume_turn),
                                };
                                last_prompt = Some(text.clone());
                                turn_gen += 1;
                                turn_handle = Some(spawn(
                                    &text,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                                app.note(
                                    "⏹ remote interrupted — continuing with the next queued prompt",
                                );
                            } else {
                                app.note(INTERRUPTED_NOTE);
                                pump_queue = !queued_prompts.is_empty();
                            }
                        }
                    }
                    remote::RemoteInput::Dequeue { index, text } => {
                        let idx = index as usize;
                        if idx < queued_prompts.len() && queued_prompts[idx] == text {
                            queued_prompts.remove(idx);
                            app.set_queued(&queued_prompts);
                            app.note(&format!(
                                "✕ remote dequeued — {} pending",
                                queued_prompts.len()
                            ));
                        } else {
                            push_remote_note(
                                &mut remote_notes,
                                "⚠ stale dequeue ignored — the queue changed; review the current list",
                            );
                        }
                    }
                    remote::RemoteInput::Key { key } => {
                        // The keystroke channel: inject through the SAME key path a local
                        // keystroke takes (queued here, drained at the head of the key loop).
                        // Two guards, both security/UX — never parity — motivated:
                        // 1. While a permission prompt / question is pending, raw keys could
                        //    resolve it WITHOUT the prompt_seq check that protects taps from
                        //    approving a newer prompt they never saw — those must go through
                        //    the seq-checked Allow/Answer inputs only.
                        // 2. Esc with nothing modal open and no turn running QUITS the host
                        //    TUI locally; remotely that's an accidental one-tap host kill.
                        if host_only_modal_open(&app) {
                            push_remote_note(
                                &mut remote_notes,
                                "⌨ that menu is host-only — use the keyboard on this machine",
                            );
                        } else if pending.is_some() || app.awaiting_question() {
                            push_remote_note(
                                &mut remote_notes,
                                "⚠ a prompt is pending — answer it with its buttons",
                            );
                        } else {
                            match remote::named_key(&key) {
                                Some(forge_tui::KeyKind::Esc)
                                    if !busy && !any_remote_modal_open(&app) =>
                                {
                                    push_remote_note(
                                        &mut remote_notes,
                                        "Esc ignored — nothing to close (use /quit to exit the host)",
                                    );
                                }
                                Some(k) => remote_keys.push_back(k),
                                None => push_remote_note(
                                    &mut remote_notes,
                                    &format!("⚠ unknown key {key:?} ignored"),
                                ),
                            }
                        }
                    }
                    remote::RemoteInput::OverlaySelect { id } => {
                        remote_keys
                            .extend(apply_overlay_input(&mut app, RemoteOverlayOp::Select(id)));
                    }
                    remote::RemoteInput::OverlayNav { delta } => {
                        remote_keys
                            .extend(apply_overlay_input(&mut app, RemoteOverlayOp::Nav(delta)));
                    }
                    remote::RemoteInput::OverlayFilter { text } => {
                        remote_keys
                            .extend(apply_overlay_input(&mut app, RemoteOverlayOp::Filter(text)));
                    }
                    remote::RemoteInput::OverlayCancel => {
                        remote_keys.extend(apply_overlay_input(&mut app, RemoteOverlayOp::Cancel));
                    }
                    remote::RemoteInput::ProjectMove { path } => {
                        if !workspace_menu::project_offer_remote(&session, &mut app, &path, true) {
                            push_remote_note(
                                &mut remote_notes,
                                "⚠ that project offer is no longer current",
                            );
                        }
                    }
                    remote::RemoteInput::ProjectDismiss { path } => {
                        if !workspace_menu::project_offer_remote(&session, &mut app, &path, false) {
                            push_remote_note(
                                &mut remote_notes,
                                "⚠ that project offer is no longer current",
                            );
                        }
                    }
                    // Normalized away above (into a queue-front insert + `continue`, or a plain
                    // `Prompt`) before this match ever sees it.
                    remote::RemoteInput::Steer { .. }
                    | remote::RemoteInput::FollowUp { .. }
                    | remote::RemoteInput::Queue { .. }
                    | remote::RemoteInput::QueueMove { .. }
                    | remote::RemoteInput::QueueSendNow { .. } => {
                        unreachable!("queue inputs are normalized above")
                    }
                }
            }
        }
        if quit {
            break;
        }

        // A queued command just ran without starting a turn (or an interrupt left one at the
        // head): carry on with the rest of the queue in typed order.
        if std::mem::take(&mut pump_queue)
            && !busy
            && turn_handle.is_none()
            && local_lines.is_empty()
        {
            match dequeue_next(&mut queued_prompts, &mut app) {
                Some(Queued::Command(line)) => local_lines.push((line, true)),
                Some(Queued::Prompt(next)) => {
                    last_prompt = Some(next.clone());
                    turn_gen += 1;
                    turn_handle = Some(spawn_turn(
                        &next,
                        &session,
                        &done_tx,
                        turn_gen,
                        &mut app,
                        &mut busy,
                        &mut busy_since,
                    ));
                }
                None => {}
            }
        }

        // Clear busy only on the *current* turn's done-signal; a stale signal from an interrupted
        // (aborted) turn carries an older generation and is ignored.
        while let Ok(g) = done_rx.try_recv() {
            if busy && g == turn_gen {
                busy = false;
                turn_handle = None;
                dirty = true;
                steer_tracker.turn_finished(&mut queued_prompts, &steer, &mut app);
                // Persist the on-screen view (activity panel, viewer, scroll) as of this completed
                // turn so a later resume restores it exactly. Skipped when there's nothing to save.
                if let Some(json) = app.view_snapshot_json() {
                    session.lock().await.save_view_snapshot(&json);
                }
                // `/duel`: a finished report is waiting in `pending_duel` — open the picker over
                // its candidates (diffstat / test badge / duration / cost) and hold the report +
                // worktree guards in `duel_state` until the user picks a winner or cancels.
                let finished_duel = pending_duel.lock().unwrap().take();
                if let Some(result) = finished_duel {
                    open_duel_picker(&mut app, &mut duel_state, result);
                }
                finish_duel_pr(&mut app, &mut duel_state, &pending_pr);
                // `/loop`: if this was a loop turn, decide whether to run another iteration —
                // sentinel/iteration-cap policy, then (only on genuine completion) quality gates,
                // then the token/wall-clock budget.
                if let Some(mut ls) = loop_state.take() {
                    if ls.gen == g {
                        let last = {
                            session
                                .lock()
                                .await
                                .last_assistant_text()
                                .map(str::to_string)
                        };
                        let tokens_this_turn = app.turn_in + app.turn_out;
                        match next_loop_decision(
                            &mut ls,
                            last.as_deref(),
                            tokens_this_turn,
                            &project_cwd,
                        )
                        .await
                        {
                            LoopDecision::Stop(reason) => app.note(&reason),
                            LoopDecision::GateFailed { prompt } => {
                                last_prompt = Some(prompt.clone());
                                turn_gen += 1;
                                ls.iter += 1;
                                ls.gen = turn_gen;
                                loop_state = Some(ls);
                                arm_run_budget(&session, loop_state.as_ref().map(|s| &s.budget));
                                turn_handle = Some(spawn_turn_with(
                                    prompt,
                                    vec![LOOP_GUIDANCE.to_string()],
                                    None,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                            LoopDecision::Retry => {
                                let prompt = dequeue_prompt(&mut queued_prompts, &mut app)
                                    .unwrap_or_else(|| "Continue toward completion.".to_string());
                                last_prompt = Some(prompt.clone());
                                turn_gen += 1;
                                ls.iter += 1;
                                ls.gen = turn_gen;
                                loop_state = Some(ls);
                                arm_run_budget(&session, loop_state.as_ref().map(|s| &s.budget));
                                turn_handle = Some(spawn_turn_with(
                                    prompt,
                                    vec![LOOP_GUIDANCE.to_string()],
                                    None,
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                        }
                    } else {
                        loop_state = Some(ls); // a different turn finished; keep waiting
                    }
                }
                // `/goal`: a finished goal turn is evaluated, and a finished evaluation decides
                // the next turn (goal_progress.rs; a session is either looping or goaling).
                if let Some(mut gs) = goal_state.take() {
                    if gs.gen == g {
                        let next = advance_goal(&mut gs, &session, &mut app, &project_cwd).await;
                        if let GoalNext::Relay(plan) = &next {
                            let started = goal_relay::switch_in_place(
                                &session,
                                Some(&mut tui),
                                &mut app,
                                plan,
                            )
                            .await;
                            if let Some(DispatchOutcome::StartGoal {
                                prompt,
                                goal,
                                gates,
                                max_tokens,
                                max_minutes,
                            }) = started
                            {
                                turn_gen += 1;
                                goal_state = Some(GoalState::begin(
                                    &mut app,
                                    turn_gen,
                                    goal,
                                    gates,
                                    max_tokens,
                                    max_minutes,
                                ));
                                arm_run_budget(&session, goal_state.as_ref().map(|s| &s.budget));
                                last_prompt = Some(prompt.clone());
                                turn_handle = Some(spawn_turn_with(
                                    prompt,
                                    vec![GOAL_GUIDANCE.to_string()],
                                    Some(forge_types::TaskTier::Complex),
                                    &session,
                                    &done_tx,
                                    turn_gen,
                                    &mut app,
                                    &mut busy,
                                    &mut busy_since,
                                ));
                            }
                        }
                        let steer =
                            |app: &mut forge_tui::App| dequeue_prompt(&mut queued_prompts, app);
                        if let Some(step) = launch_goal_step(
                            next,
                            &mut gs,
                            steer,
                            &session,
                            &done_tx,
                            turn_gen + 1,
                            &mut app,
                            &mut busy,
                            &mut busy_since,
                        ) {
                            turn_gen += 1;
                            if step.prompt.is_some() {
                                last_prompt = step.prompt;
                            }
                            turn_handle = Some(step.handle);
                            goal_state = Some(gs);
                        }
                    } else {
                        goal_state = Some(gs); // a different turn finished; keep waiting
                    }
                }
                // Drain a queued prompt (typed while this turn was running): run it as the next
                // turn, ahead of auto-compaction (the queued turn auto-compacts itself if needed).
                if turn_handle.is_none() {
                    match dequeue_next(&mut queued_prompts, &mut app) {
                        // A queued command runs through dispatch on the next iteration, ahead of
                        // heartbeats and auto-compaction (guarded on `local_lines` below).
                        Some(Queued::Command(line)) => local_lines.push((line, true)),
                        Some(Queued::Prompt(next)) => {
                            last_prompt = Some(next.clone());
                            turn_gen += 1;
                            turn_handle = Some(spawn_turn(
                                &next,
                                &session,
                                &done_tx,
                                turn_gen,
                                &mut app,
                                &mut busy,
                                &mut busy_since,
                            ));
                        }
                        None => {}
                    }
                }
                // A due heartbeat only gets to run when nothing else claimed the next turn above
                // — a typed-while-busy prompt / active /loop or /goal always wins.
                if turn_handle.is_none() && local_lines.is_empty() {
                    report_heartbeat_delivery(
                        try_deliver_due_heartbeats(
                            &session,
                            &mut queued_prompts,
                            &mut app,
                            &mut last_prompt,
                            &done_tx,
                            &mut turn_gen,
                            &mut turn_handle,
                            &mut busy,
                            &mut busy_since,
                        ),
                        &mut app,
                        &mut last_heartbeat_error,
                    );
                }
                // Auto-compact: when no new turn was spawned (not a loop iteration) and the
                // context gauge is above the session's compaction trigger, quietly run /compact so the
                // user doesn't need to do it manually (context-compaction.md).
                // Guard: only fire once per user turn — compact's own Cost event still carries
                // the old full-context size, so context_tokens won't drop until the next real
                // turn. Without the gen guard this would re-fire on every compact completion.
                if turn_handle.is_none()
                    && local_lines.is_empty()
                    && turn_gen > last_auto_compact_gen
                {
                    if let Some(lim) = app.context_limit {
                        let trigger = session.lock().await.idle_compaction_trigger(lim as u64);
                        if app.context_tokens > trigger {
                            let fill = app.context_tokens as f64 / lim as f64;
                            app.note(&format!(
                                "⚒ context {:.0}% full — auto-compacting",
                                fill * 100.0
                            ));
                            turn_gen += 1;
                            last_auto_compact_gen = turn_gen;
                            turn_handle = Some(spawn_auto_compact(
                                &session,
                                &done_tx,
                                turn_gen,
                                &mut app,
                                &mut busy,
                                &mut busy_since,
                            ));
                        }
                    }
                }
            }
        }
        if busy {
            let t = (busy_since.elapsed().as_millis() / 60) as usize;
            if t != app.tick {
                app.tick = t;
                dirty = true;
            }
        }
        // A settled turn's rail cools over a couple of seconds; redraw once per step.
        if app.tick_cooling() {
            dirty = true;
        }
        // Refresh shell-backed custom statusline widgets on their configured interval. Spawned
        // detached (not awaited, doesn't touch the session lock), so a slow or hanging user
        // command can never stall the render loop — a stuck one just keeps showing stale output.
        {
            let now = Instant::now();
            let due: Vec<String> = app
                .statusline_config
                .left
                .iter()
                .chain(app.statusline_config.center.iter())
                .chain(app.statusline_config.right.iter())
                .chain(app.statusline_config.extra_rows.iter().flatten())
                .filter_map(|widget| match widget {
                    forge_config::StatuslineWidget::Custom {
                        shell: Some(cmd),
                        refresh_secs,
                        ..
                    } if custom_widget_last_run
                        .get(cmd)
                        .map(|last| now.duration_since(*last) >= Duration::from_secs(*refresh_secs))
                        .unwrap_or(true) =>
                    {
                        Some(cmd.clone())
                    }
                    _ => None,
                })
                .collect();
            for cmd in due {
                custom_widget_last_run.insert(cmd.clone(), now);
                let tx = tx_custom.clone();
                tokio::spawn(async move {
                    const TIMEOUT: Duration = Duration::from_secs(5);
                    let (sh, sh_flag) = shell_widget_shell();
                    let Ok(child) = tokio::process::Command::new(sh)
                        .arg(sh_flag)
                        .arg(&cmd)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::null())
                        .kill_on_drop(true) // a timeout drops the future → child killed, not orphaned
                        .spawn()
                    else {
                        return;
                    };
                    if let Ok(Ok(out)) =
                        tokio::time::timeout(TIMEOUT, child.wait_with_output()).await
                    {
                        if out.status.success() {
                            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                            let _ = tx.send(UiMsg::Event(
                                forge_tui::PresenterEvent::CustomWidgetOutput { id: cmd, text },
                            ));
                        }
                    }
                });
            }
        }
        if notifier.watching() {
            let awaiting = app
                .prompt
                .as_deref()
                .or(app.question_prompt.as_deref())
                .or(app.form.as_ref().map(|_| "A question needs your answer"));
            let errors = app.errors_seen;
            match notifier.observe(busy, awaiting, errors, app.unfocused, Instant::now()) {
                Some(notify::Alert::Invite { secs }) => {
                    forge_config::mark_install_notice_seen(notify::INVITE_NOTICE);
                    app.note(&notify::Alert::invite_text(secs));
                }
                Some(alert) => notifier.deliver(&alert),
                None => {}
            }
        }
        // Claude-Code-style `[statusline] command`: debounced, detached, result delivered through
        // the same cache the custom widgets use (keyed by the command string).
        if let Some(cmd) = app.statusline_config.command.clone() {
            let cwd = std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let body = statusline_command::payload(&statusline_command::StatuslineInput {
                session_id: &app.session_id,
                model: app.routing.as_ref().map_or("forge", |r| r.model.as_str()),
                cwd: &cwd,
                cost_usd: app.cost_usd,
                duration_ms: session_started.elapsed().as_millis() as u64,
                session_in: app.session_in,
                session_out: app.session_out,
                context_tokens: app.context_tokens,
                context_limit: app.context_limit,
            });
            if let Some(in_flight) = statusline_sched.due(&body, Instant::now()) {
                let tx = tx_custom.clone();
                tokio::spawn(async move {
                    if let Some(text) = statusline_command::run_command(&cmd, &body).await {
                        let _ = tx.send(UiMsg::Event(
                            forge_tui::PresenterEvent::CustomWidgetOutput { id: cmd, text },
                        ));
                    }
                    in_flight.store(false, std::sync::atomic::Ordering::Relaxed);
                });
            }
        }
        // Animate the effort slider's rainbow/pulse at XHigh even while idle.
        if app.effort_slider {
            let t = (anim_epoch.elapsed().as_millis() / 80) as usize;
            if t != app.tick {
                app.tick = t;
                dirty = true;
            }
        }
        // Blink the input cursor only when focused AND idle: solid for the first ~600ms after the
        // last keystroke, then a calm ~600ms square wave. Typing resets `last_input_at`, so the
        // block never flickers while you write. Unfocused → static hollow, so leave it alone.
        if !app.unfocused {
            let idle = last_input_at.elapsed().as_millis();
            let phase_off = idle >= 600 && ((idle - 600) / 600) % 2 == 1;
            if phase_off != app.cursor_hidden {
                app.cursor_hidden = phase_off;
                dirty = true;
            }
        }
        // Animate the command palette's / picker's / at-path picker's ease-in reveal while open.
        if app.palette.open && app.palette.anim < 1.0 {
            app.palette.tick_anim();
            dirty = true;
        }
        if app.at_picker.open && app.at_picker.anim < 1.0 {
            app.at_picker.tick_anim();
            dirty = true;
        }
        if app.picker.open && app.picker.anim < 1.0 {
            app.picker.tick_anim();
            dirty = true;
        }
        if app.mesh_overlay.open && app.mesh_overlay.anim_tick < app.mesh_overlay.settle_tick() {
            // Animate only until the reveal settles, then stop redrawing (no infinite spinner).
            app.mesh_overlay.anim_tick += 1;
            dirty = true;
        }
        if app.workflow.open && app.workflow.anim_tick < app.workflow.settle_tick() {
            // Same settle-then-stop reveal as the mesh inspector; while the run is busy the
            // normal spinner tick keeps the row spinners animating past this point.
            app.workflow.anim_tick += 1;
            dirty = true;
        }
        if run_menu_driver.tick(&mut app) {
            dirty = true;
        }
        if workspace_menu::tick(&mut app) {
            dirty = true;
        }
        if anywhere_driver.tick(&mut app) {
            dirty = true;
        }
        if notes_driver.tick(&mut app) {
            dirty = true;
        }
        if import_driver.tick(&mut app) {
            dirty = true;
        }
        if issues_driver.tick(&mut app) {
            dirty = true;
        }
        if queue_driver.tick(&mut app) {
            dirty = true;
        }
        if ci_driver.tick(&mut app) {
            dirty = true;
        }
        if ship_driver.tick(&mut app) {
            dirty = true;
        }
        if let Some(done) = import_driver.take_switch() {
            if busy {
                app.note("⚠ a turn is running: run /continue-claude again when it finishes");
            } else {
                import_menu::switch_in_place(done, &session, &mut tui, &mut app).await;
            }
            dirty = true;
        }
        if agents_driver.tick(&mut app) {
            dirty = true;
        }
        if pane_host.tick(&mut app, &session) {
            dirty = true;
        }
        if app.usage_overlay.open {
            app.usage_overlay.anim_tick = app.usage_overlay.anim_tick.wrapping_add(1);
            dirty = true;
            // Auto-refresh data every ~3 s (180 ticks × 16 ms). `try_lock`, not a blocking
            // `.await`: this is the main render loop, and a busy turn parked in a permission/
            // question prompt holds this lock for the whole prompt — blocking here would wedge
            // the entire loop past the point where it could ever read the keystroke that answers
            // that prompt. On contention this tick's refresh is simply skipped and retried in ~3s.
            if app.usage_overlay.anim_tick % 180 == 1 {
                if let Ok(s) = session.try_lock() {
                    let (
                        (
                            month_usd,
                            by_model_5h,
                            by_model,
                            by_model_week,
                            (daily_cap, monthly_cap, weekly_cap),
                        ),
                        (session_in, session_out, session_usd),
                    ) = (
                        (
                            s.spend_this_month_usd(),
                            s.spend_by_model_5h(),
                            s.spend_by_model_today(),
                            s.spend_by_model_week(),
                            s.budget_caps(),
                        ),
                        s.session_usage_db(),
                    );
                    drop(s);
                    app.usage_overlay.month_usd = month_usd;
                    app.usage_overlay.session_usd = session_usd;
                    app.usage_overlay.session_in = session_in;
                    app.usage_overlay.session_out = session_out;
                    app.usage_overlay.by_model_5h = by_model_5h;
                    app.usage_overlay.by_model = by_model;
                    app.usage_overlay.by_model_week = by_model_week;
                    app.usage_overlay.daily_cap = daily_cap;
                    app.usage_overlay.weekly_cap = weekly_cap;
                    app.usage_overlay.monthly_cap = monthly_cap;
                    // bridge_stats scan can take seconds on large histories — fire it in the
                    // background and let the existing usage_load_rx receiver fill in the
                    // claude quota fields without stalling the event loop.
                    if usage_load_rx.is_none() {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        tokio::task::spawn_blocking(move || {
                            let _ = tx.send(bridge_stats::fetch());
                        });
                        usage_load_rx = Some(rx);
                    }
                }
            }
        }

        // Poll mesh background load (opened with loading=true; result populates when ready).
        if let Some(rx) = &mut mesh_load_rx {
            match rx.try_recv() {
                Ok(Some(overlay)) => {
                    let tick = app.mesh_overlay.anim_tick;
                    app.mesh_overlay = overlay;
                    app.mesh_overlay.anim_tick = tick;
                    mesh_load_rx = None;
                    dirty = true;
                }
                Ok(None) => {
                    app.mesh_overlay.open = false;
                    mesh_load_rx = None;
                    emit_text(
                        Some(&mut tui),
                        &mut app,
                        "mesh: auto-discovery routing is off (no model catalog) — nothing to inspect",
                    );
                    dirty = true;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    app.mesh_overlay.open = false;
                    mesh_load_rx = None;
                    dirty = true;
                }
            }
        }
        // Poll usage background load (bridge stats; session data was already populated on open).
        if let Some(rx) = &mut usage_load_rx {
            match rx.try_recv() {
                Ok(bstats) => {
                    // `try_lock`: same reasoning as the remote-snapshot publish below — this is
                    // the main render loop, and a busy turn parked in a permission/question prompt
                    // holds this lock for the whole prompt. Worst case on contention is one overlay
                    // refresh using stale (empty) fractions, not a permanently wedged loop.
                    let (fracs, pacing, claude_store_age_secs) = session
                        .try_lock()
                        .map(|s| {
                            seed_subscription_stats(&s, &bstats);
                            (
                                s.bridge_fractions(),
                                s.subscription_pacing(),
                                s.claude_quota_age_secs(),
                            )
                        })
                        .unwrap_or_default();
                    app.usage_overlay.claude_5h_in = bstats.claude_5h_in;
                    app.usage_overlay.claude_5h_out = bstats.claude_5h_out;
                    app.usage_overlay.claude_weekly_in = bstats.claude_weekly_in;
                    app.usage_overlay.claude_weekly_out = bstats.claude_weekly_out;
                    fill_subscription_pcts(
                        &mut app.usage_overlay,
                        &fracs,
                        &pacing,
                        claude_store_age_secs,
                    );
                    app.usage_overlay.loading = false;
                    usage_load_rx = None;
                    dirty = true;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    app.usage_overlay.loading = false;
                    usage_load_rx = None;
                    dirty = true;
                }
            }
        }

        // `/voice`: animate the REC blink / spinner, tick the elapsed-time counter at 1Hz (mirrors
        // `turn_elapsed_secs` above), and sample the live RMS level into the waveform ring buffer.
        // Unconditional `dirty = true` while open, same convention as the mesh/usage overlays
        // above — the animation itself is the reason to redraw, not a side effect of other state.
        if let Some(v) = app.voice.as_mut() {
            v.anim_tick = v.anim_tick.wrapping_add(1);
            dirty = true;
            if matches!(v.phase, forge_tui::VoicePhase::Recording { .. }) {
                if let Some(started) = voice_started_at {
                    v.elapsed_secs = started.elapsed().as_secs();
                }
                if let Some(handle) = &voice_handle {
                    v.push_level(*handle.levels.borrow());
                }
            }
        }
        // Auto-close the error card after its timeout (also dismissible by any keypress above).
        if let Some(until) = voice_error_until {
            if Instant::now() >= until {
                app.voice = None;
                voice_error_until = None;
                dirty = true;
            }
        }
        // Poll the whisper-model download's progress (a `watch` channel — always holds the latest
        // value, so `has_changed`/`borrow_and_update` rather than `try_recv`).
        if let Some(rx) = &mut voice_download_progress_rx {
            if rx.has_changed().unwrap_or(false) {
                let (done, total) = *rx.borrow_and_update();
                if let Some(v) = app.voice.as_mut() {
                    if let forge_tui::VoicePhase::Downloading {
                        done_mb, total_mb, ..
                    } = &mut v.phase
                    {
                        *done_mb = done as f64 / 1_048_576.0;
                        *total_mb = total.map(|t| t as f64 / 1_048_576.0);
                    }
                }
                dirty = true;
            }
        }
        // Poll the download's completion: model landed + recording started (Ok), or a download/mic
        // failure (Err) — either way the overlay moves out of the `Downloading` phase.
        if let Some(rx) = &mut voice_download_done_rx {
            match rx.try_recv() {
                Ok(Ok(handle)) => {
                    voice_handle = Some(handle);
                    voice_started_at = Some(Instant::now());
                    voice_ptt_active = tui.push_voice_ptt();
                    app.voice = Some(forge_tui::VoiceOverlay::recording(voice_ptt_active));
                    voice_download_progress_rx = None;
                    voice_download_done_rx = None;
                    dirty = true;
                }
                Ok(Err(e)) => {
                    voice_error_until = Some(show_voice_error(&mut app, &e.to_string()));
                    voice_model_path = None;
                    voice_download_progress_rx = None;
                    voice_download_done_rx = None;
                    dirty = true;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    voice_error_until = Some(show_voice_error(
                        &mut app,
                        "the model download stopped unexpectedly",
                    ));
                    voice_download_progress_rx = None;
                    voice_download_done_rx = None;
                    dirty = true;
                }
            }
        }
        // Poll the transcription result (Enter or a held-then-released push-to-talk chord):
        // insert into `app.input` at the cursor and close the overlay, or show the failure.
        if let Some(rx) = &mut voice_transcript_rx {
            match rx.try_recv() {
                Ok(Ok(text)) => {
                    voice_transcript_rx = None;
                    app.voice = None;
                    let n = forge_tui::insert_voice_transcript(
                        &mut app.input,
                        &mut app.input_cursor,
                        &text,
                    );
                    if n == 0 {
                        app.note("voice: heard nothing");
                    } else {
                        app.note(&format!("voice: inserted {n} chars"));
                    }
                    dirty = true;
                }
                Ok(Err(e)) => {
                    voice_transcript_rx = None;
                    voice_error_until = Some(show_voice_error(&mut app, &e.to_string()));
                    dirty = true;
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    voice_transcript_rx = None;
                    voice_error_until = Some(show_voice_error(
                        &mut app,
                        "transcription stopped unexpectedly",
                    ));
                    dirty = true;
                }
            }
        }

        // Push any finalized lines into native scrollback (above the pinned live region). While
        // remote control is on, also fold them into the transcript ring buffer so the phone's
        // snapshot mirrors the conversation tail, then broadcast the snapshot.
        if remote.is_some() || fleet_control.is_some() {
            if let Some(error) = remote
                .as_ref()
                .and_then(remote::RemoteControl::server_error)
            {
                if remote_server_error_seen.as_deref() != Some(error.as_str()) {
                    app.note(&format!(
                        "⚠ remote control unavailable: server stopped: {error}"
                    ));
                    remote_server_error_seen = Some(error);
                    dirty = true;
                }
            }
            let flushed = app.drain_flush_remote();
            if !flushed.is_empty() {
                tui.insert_lines(flushed);
                dirty = true;
            }
            if dirty || busy {
                let exposure = remote
                    .as_ref()
                    .map(|rc| {
                        remote::exposure_label(
                            rc.tunnel,
                            rc.url.tls_fingerprint.is_some(),
                            rc.tls_failed(),
                        )
                    })
                    .unwrap_or_default();
                // `try_lock`, NEVER a blocking `.await` here: a busy turn parked in a permission/
                // question prompt holds this exact lock for the whole prompt, and this is the main
                // render loop itself — blocking here wedges the ENTIRE loop mid-iteration, past the
                // point where it would ever poll for a new keystroke again, so even Esc/Ctrl-C (or
                // remote's own Interrupt) can never be read to unblock the turn. The id is stable
                // for a session's lifetime in practice, so a stale reuse while contended costs
                // nothing.
                if let Ok(s) = session.try_lock() {
                    cached_session_id = s.session_id().to_string();
                    cached_model_pinned = s.pinned_model().is_some();
                }
                let remote_cwd = remote_workspace
                    .read()
                    .map(|cwd| cwd.display().to_string())
                    .unwrap_or_default();
                let project = remote_project_init.get(std::path::Path::new(&remote_cwd));
                let mut snap = build_snapshot_frame(
                    &app,
                    SnapshotIdentity {
                        session_id: &cached_session_id,
                        title: "",
                        cwd: &remote_cwd,
                        worktree: None,
                        project_initialized: project.initialized,
                        project_init_hint: project.hint,
                        exposure,
                        model_pinned: cached_model_pinned,
                        worktree_setup: None,
                        worktree_base: None,
                    },
                    remote_copy_text.clone(),
                    prompt_seq,
                    remote_notes.clone(),
                    // Candidate carries the LAST revision so the equality compare below sees
                    // only real state changes; bumped just before an actual send.
                    remote_revision,
                );
                // Change-only broadcast: while busy this branch runs every 16ms, and
                // `watch::send` notifies every subscriber unconditionally — without this
                // compare each client got ~60 identical JSON frames/s for a whole turn.
                if last_remote_snap.as_ref() != Some(&snap)
                    && !remote_stream_pacer.hold(last_remote_snap.as_ref(), &snap)
                {
                    remote_stream_pacer.sent();
                    remote_revision += 1;
                    snap.revision = remote_revision;
                    last_remote_snap = Some(snap.clone());
                    for rc in [remote.as_ref(), fleet_control.as_ref()]
                        .into_iter()
                        .flatten()
                    {
                        // `broadcast` (not a bare `send`): the frame must also land in the
                        // replay log so a reconnecting page gets exactly what it missed. Both
                        // channels receive the identical frame, revision included, so their
                        // replay logs stay interchangeable.
                        rc.broadcast(snap.clone());
                    }
                }
            }
        } else {
            let flushed = app.drain_flush();
            if !flushed.is_empty() {
                tui.insert_lines(flushed);
                dirty = true;
            }
        }
        if app.expire_esc_hint() | app.expire_quit_hint() {
            dirty = true;
        }
        if let Some(started) = iter_started {
            forge_tui::perf::record(forge_tui::perf::Metric::Iter, started.elapsed());
        }
        match forge_tui::frame_wait(input_handled, dirty, busy) {
            Some(wait) => tui.wait_for_input(wait).await,
            None => tokio::task::yield_now().await,
        }
    }
    forge_tui::perf::flush();
    run_menu_driver.shutdown();
    let (resume_hint, final_session_id) = {
        let (hooks, sid, workspace, hint) = {
            let s = session.lock().await;
            // Save the final view on clean exit so resuming this session restores the screen.
            if let Some(json) = app.view_snapshot_json() {
                s.save_view_snapshot(&json);
            }
            (
                s.hooks().to_vec(),
                s.session_id().to_string(),
                s.workspace_root().to_path_buf(),
                exit_hint::exit_hint(&s),
            )
        };
        forge_core::hooks::run_session_hooks_with(
            &hooks,
            forge_config::HookEvent::SessionEnd,
            &sid,
            Some(&workspace),
            "prompt_input_exit",
        )
        .await;
        (hint, sid)
    };
    // The terminal is restored when the TUI drops; the hint goes after that so it lands in the
    // scrollback the person is left with, not on the alternate screen that vanishes.
    drop(tui);
    if restart_after_exit {
        let resume = resume_hint.is_some().then_some(final_session_id.as_str());
        if let Err(e) = update_flow::exec_new_build(resume) {
            eprintln!("could not restart Forge: {e} — start it again by hand");
        }
    }
    if let Some(line) = resume_hint {
        println!("{line}");
    }
    Ok(())
}

/// Push-to-talk hold threshold: a chord release faster than this is a "tap" (leave the overlay in
/// ordinary toggle mode — Enter/Esc/r); at or past it is a "hold" (auto-stop + transcribe on
/// release). Pure so the decision is unit-testable in isolation from any terminal/async plumbing.
pub(crate) const VOICE_PTT_HOLD_MS: u128 = 400;

/// See [`VOICE_PTT_HOLD_MS`].
mod support;
pub(crate) use support::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_an_expert_setting_that_leaves_it_unusable_says_so() {
        assert_eq!(
            saved_status_with("harness.expert.model", None),
            "✓ saved harness.expert.model"
        );
        let warned = saved_status_with(
            "harness.expert.model",
            Some("codex-oauth::gpt-5.6-sol needs a budget: set harness.expert.budget"),
        );
        assert!(warned.starts_with("⚠ saved harness.expert.model, expert still off:"));
        assert!(warned.contains("set harness.expert.budget"));
        assert_eq!(
            config_saved_status("tui.theme"),
            "✓ saved tui.theme",
            "other settings never load the expert"
        );
    }

    #[test]
    fn plan_step_status_follows_the_task_the_step_seeded() {
        let tasks = vec![
            forge_types::TodoItem {
                title: "wire the protocol".into(),
                status: forge_types::TodoStatus::Done,
                assignee: None,
            },
            forge_types::TodoItem {
                title: "mirror the types".into(),
                status: forge_types::TodoStatus::InProgress,
                assignee: None,
            },
            forge_types::TodoItem {
                title: "ship it".into(),
                status: forge_types::TodoStatus::Pending,
                assignee: None,
            },
        ];
        assert_eq!(plan_step_status(&tasks, "wire the protocol"), "done");
        assert_eq!(plan_step_status(&tasks, "mirror the types"), "in_progress");
        // A seeded-but-untouched task is "queued", not "pending" — the plan card's vocabulary.
        assert_eq!(plan_step_status(&tasks, "ship it"), "queued");
        // `activate_plan_tasks` trims the step title, so the match must trim on both sides.
        assert_eq!(plan_step_status(&tasks, "  ship it  "), "queued");
        // No task carries this step (unapproved plan, or a rewritten list): stay honest —
        // "queued", never a guess at progress.
        assert_eq!(plan_step_status(&tasks, "something else"), "queued");
        assert_eq!(plan_step_status(&[], "wire the protocol"), "queued");
    }

    #[test]
    fn history_rows_carry_a_kind_and_an_offset_from_the_session_epoch() {
        let row = |seq: i64, role: forge_types::Role, vis, at: i64| forge_store::HistoryRow {
            seq,
            role,
            content: "…".into(),
            model: None,
            created_at: at,
            visibility: vis,
            tool_name: None,
            tool_phase: None,
            nudge: false,
            stats: forge_store::RowStats::default(),
        };
        let epoch = Some(1_000);

        let user = map_history_row(
            row(
                1,
                forge_types::Role::User,
                forge_types::Visibility::Llm,
                1_000,
            ),
            epoch,
        );
        assert_eq!(user.kind, "user");
        assert_eq!(user.elapsed_ms, Some(0), "the first row IS the zero point");

        let assistant = map_history_row(
            row(
                2,
                forge_types::Role::Assistant,
                forge_types::Visibility::Llm,
                1_012,
            ),
            epoch,
        );
        assert_eq!(assistant.kind, "assistant");
        assert_eq!(assistant.elapsed_ms, Some(12_000));

        // A published answer is a `ui` row with role='assistant': it is Forge's reply, so it
        // must not read as a system line (replay labelled every final answer "sys").
        let answer = map_history_row(
            row(
                3,
                forge_types::Role::Assistant,
                forge_types::Visibility::UiOnly,
                1_020,
            ),
            epoch,
        );
        assert_eq!(answer.kind, "assistant");
        assert_eq!(
            answer.visibility, "ui",
            "the raw visibility still rides the wire"
        );

        let note = map_history_row(
            row(
                3,
                forge_types::Role::System,
                forge_types::Visibility::UiOnly,
                1_020,
            ),
            epoch,
        );
        assert_eq!(note.kind, "system");

        // A harness-injected continuation nudge is stored `role='user'` (see
        // `Store::add_nudge_message`) but must read as its own kind, not "user" — a client must
        // never claim the person typed it.
        let nudge = map_history_row(
            forge_store::HistoryRow {
                seq: 7,
                role: forge_types::Role::User,
                content: "You have not modified any files. Implement the fix now.".into(),
                model: None,
                created_at: 1_040,
                visibility: forge_types::Visibility::Llm,
                tool_name: None,
                tool_phase: None,
                nudge: true,
                stats: forge_store::RowStats::default(),
            },
            epoch,
        );
        assert_eq!(nudge.kind, "nudge");
        assert_eq!(
            nudge.role, "user",
            "the raw role stays 'user' — the model still needs a legal user turn"
        );

        // No epoch (a session with nothing visible yet) means no offset — not a fake zero.
        assert_eq!(
            map_history_row(
                row(4, forge_types::Role::User, forge_types::Visibility::Llm, 9),
                None
            )
            .elapsed_ms,
            None
        );

        // A tool row (only reachable on an `include_tools` page) maps to the `"tool"` kind and
        // carries whatever name the store recovered — and nothing when it recovered none.
        let tool = map_history_row(
            forge_store::HistoryRow {
                seq: 5,
                role: forge_types::Role::Tool,
                content: "read 40 lines".into(),
                model: None,
                created_at: 1_030,
                visibility: forge_types::Visibility::Llm,
                tool_name: Some("read_file".into()),
                tool_phase: Some(forge_store::ToolPhase::Result),
                nudge: false,
                stats: forge_store::RowStats::default(),
            },
            epoch,
        );
        assert_eq!(tool.kind, "tool");
        assert_eq!(tool.tool.as_deref(), Some("read_file"));
        assert_eq!(tool.elapsed_ms, Some(30_000));
        assert_eq!(tool.tool_phase.as_deref(), Some("result"));

        // The synthesized call row that precedes it: same kind and name, distinguished only by
        // the phase — without it a client would render the arguments as if they were output.
        let call = map_history_row(
            forge_store::HistoryRow {
                seq: 5,
                role: forge_types::Role::Tool,
                content: r#"{"path":"a.rs"}"#.into(),
                model: None,
                created_at: 1_030,
                visibility: forge_types::Visibility::Llm,
                tool_name: Some("read_file".into()),
                tool_phase: Some(forge_store::ToolPhase::Call),
                nudge: false,
                stats: forge_store::RowStats::default(),
            },
            epoch,
        );
        assert_eq!(call.kind, "tool");
        assert_eq!(call.tool_phase.as_deref(), Some("call"));

        // A `ui` note reads as a system line, so a phase on it would be a claim about a row that
        // isn't tool activity at all.
        let note_with_phase = map_history_row(
            forge_store::HistoryRow {
                seq: 6,
                role: forge_types::Role::Tool,
                content: "⚠ note".into(),
                model: None,
                created_at: 1_030,
                visibility: forge_types::Visibility::UiOnly,
                tool_name: None,
                tool_phase: Some(forge_store::ToolPhase::Result),
                nudge: false,
                stats: forge_store::RowStats::default(),
            },
            epoch,
        );
        assert_eq!(note_with_phase.kind, "system");
        assert_eq!(note_with_phase.tool_phase, None);
        assert_eq!(
            map_history_row(
                row(
                    6,
                    forge_types::Role::Tool,
                    forge_types::Visibility::Llm,
                    1_030
                ),
                epoch
            )
            .tool,
            None,
            "an unrecoverable tool name stays absent rather than guessed"
        );
    }

    /// A snapshot frame built over `app` with placeholder identity — the tasks projection is the
    /// only thing under test here.
    fn frame_of(app: &forge_tui::App) -> remote::Snapshot {
        build_snapshot_frame(
            app,
            SnapshotIdentity {
                session_id: "sess-test",
                title: "",
                cwd: "/tmp",
                worktree: None,
                project_initialized: true,
                project_init_hint: None,
                exposure: "loopback".into(),
                model_pinned: false,
                worktree_setup: None,
                worktree_base: None,
            },
            None,
            0,
            Vec::new(),
            1,
        )
    }

    #[test]
    fn turn_outcome_reaches_the_wire_so_a_no_op_turn_is_visible_remotely() {
        // The load-bearing half of the fix: a remote client (the phone, an orchestrator polling
        // `GET /api/sessions`) must be able to tell "finished successfully" from "produced
        // nothing". Before this, `busy: false` was the entire statement about either.
        let mut app = forge_tui::App::default();
        assert_eq!(
            frame_of(&app).last_turn_outcome,
            None,
            "no outcome is claimed before a turn has finished"
        );

        app.apply(forge_tui::PresenterEvent::Done {
            final_text: String::new(),
            stop_reason: forge_types::StopReason::NoOutput,
        });
        let snap = frame_of(&app);
        assert_eq!(snap.last_turn_outcome.as_deref(), Some("failed"));
        assert_eq!(snap.last_stop_reason.as_deref(), Some("no_output"));
        assert!(
            !snap.busy,
            "a no-op turn still ends the session's busy state"
        );

        app.apply(forge_tui::PresenterEvent::Done {
            final_text: "done".into(),
            stop_reason: forge_types::StopReason::FinalAnswer,
        });
        let snap = frame_of(&app);
        assert_eq!(snap.last_turn_outcome.as_deref(), Some("success"));
        assert_eq!(snap.last_stop_reason.as_deref(), Some("final_answer"));

        app.apply(forge_tui::PresenterEvent::Done {
            final_text: "partial".into(),
            stop_reason: forge_types::StopReason::MaxSteps,
        });
        let snap = frame_of(&app);
        assert_eq!(snap.last_turn_outcome.as_deref(), Some("failed"));
        assert_eq!(snap.last_stop_reason.as_deref(), Some("max_steps"));
    }

    #[test]
    fn task_assignee_reaches_the_wire() {
        let mut app = forge_tui::App::default();
        app.apply(forge_tui::PresenterEvent::Tasks(vec![
            forge_types::TodoItem {
                title: "port the store layer".into(),
                status: forge_types::TodoStatus::InProgress,
                assignee: Some("builder-a3".into()),
            },
        ]));
        let snap = frame_of(&app);
        assert_eq!(
            snap.tasks[0].assignee.as_deref(),
            Some("builder-a3"),
            "the owner the model named must survive to the snapshot"
        );
        assert_eq!(snap.tasks[0].status, "in_progress");
    }

    #[test]
    fn task_assignee_is_optional_and_never_invented() {
        // `assignee` is opt-in: a task written the old way (title + status) projects as
        // unassigned, exactly as every pre-v9 task did.
        let mut app = forge_tui::App::default();
        app.apply(forge_tui::PresenterEvent::Tasks(forge_core::parse_tasks(
            &serde_json::json!({
                "tasks": [
                    {"title": "run the tests", "status": "pending"},
                    // An explicitly blank owner is not an owner either.
                    {"title": "write the report", "status": "pending", "assignee": "  "},
                ]
            }),
        )));
        let snap = frame_of(&app);
        assert!(
            snap.tasks.iter().all(|t| t.assignee.is_none()),
            "no owner is invented for undelegated work: {:?}",
            snap.tasks
        );
    }

    fn picker_rows(ids: &[&str]) -> Vec<forge_tui::PickerRow> {
        ids.iter()
            .map(|id| forge_tui::PickerRow {
                id: id.to_string(),
                title: id.to_string(),
                subtitle: String::new(),
            })
            .collect()
    }

    #[test]
    fn voice_ptt_tap_vs_hold_threshold() {
        // Faster than the threshold: a tap — leave the overlay in ordinary toggle mode.
        assert!(!voice_is_hold(0));
        assert!(!voice_is_hold(VOICE_PTT_HOLD_MS - 1));
        // At or past the threshold: a hold — auto-stop + transcribe on release.
        assert!(voice_is_hold(VOICE_PTT_HOLD_MS));
        assert!(voice_is_hold(VOICE_PTT_HOLD_MS + 1));
        assert!(voice_is_hold(5_000));
    }

    #[test]
    fn one_shot_slash_passthrough_and_escape() {
        // A plain prompt is untouched.
        let (p, g, t) = expand_one_shot_slash("fix the bug").unwrap();
        assert_eq!(p, "fix the bug");
        assert!(g.is_empty());
        assert!(t.is_none());
        // `//foo` escapes to a literal `/foo` prompt (mirrors chat).
        let (p, _, _) = expand_one_shot_slash("//rust is neat").unwrap();
        assert_eq!(p, "/rust is neat");
        // An absolute path is NOT treated as a command — it must pass through verbatim.
        let (p, g, _) = expand_one_shot_slash("/no/such/command-path explain this").unwrap();
        assert_eq!(p, "/no/such/command-path explain this");
        assert!(g.is_empty());
    }

    #[test]
    fn overlay_ops_are_noops_when_nothing_modal_is_open() {
        let mut app = forge_tui::App::default();
        // Cancel/Nav/Select must NEVER synthesize keys into an overlay-free session — a stray
        // Esc would interrupt a busy turn or quit an idle host.
        assert!(apply_overlay_input(&mut app, RemoteOverlayOp::Cancel).is_empty());
        assert!(apply_overlay_input(&mut app, RemoteOverlayOp::Nav(3)).is_empty());
        assert!(apply_overlay_input(&mut app, RemoteOverlayOp::Select("x".into())).is_empty());
    }

    #[test]
    fn overlay_nav_and_cancel_map_to_arrow_and_esc_keys() {
        use forge_tui::KeyKind as K;
        let mut app = forge_tui::App::default();
        app.picker.open_with(
            forge_tui::PickerKind::Sessions,
            "resume",
            picker_rows(&["a", "b", "c"]),
        );
        assert_eq!(
            apply_overlay_input(&mut app, RemoteOverlayOp::Nav(2)),
            vec![K::Down, K::Down]
        );
        assert_eq!(
            apply_overlay_input(&mut app, RemoteOverlayOp::Nav(-1)),
            vec![K::Up]
        );
        assert_eq!(
            apply_overlay_input(&mut app, RemoteOverlayOp::Nav(0)),
            Vec::<K>::new()
        );
        // Bounded against a hostile delta.
        assert_eq!(
            apply_overlay_input(&mut app, RemoteOverlayOp::Nav(i32::MIN)).len(),
            100
        );
        assert_eq!(
            apply_overlay_input(&mut app, RemoteOverlayOp::Cancel),
            vec![K::Esc]
        );
    }

    #[test]
    fn overlay_select_moves_the_picker_cursor_then_commits_with_enter() {
        use forge_tui::KeyKind as K;
        let mut app = forge_tui::App::default();
        app.picker.open_with(
            forge_tui::PickerKind::Tempers,
            "switch operating mode",
            picker_rows(&["Survey", "Guarded", "Smith"]),
        );
        let keys = apply_overlay_input(&mut app, RemoteOverlayOp::Select("Smith".into()));
        assert_eq!(keys, vec![K::Enter], "select = cursor move + Enter");
        assert_eq!(app.picker.selected_row().unwrap().id, "Smith");
        // An id that isn't in the (filtered) rows commits nothing.
        assert!(apply_overlay_input(&mut app, RemoteOverlayOp::Select("nope".into())).is_empty());
    }

    #[test]
    fn overlay_filter_narrows_the_picker_and_select_respects_it() {
        let mut app = forge_tui::App::default();
        app.picker.open_with(
            forge_tui::PickerKind::Sessions,
            "resume",
            picker_rows(&["alpha", "beta"]),
        );
        assert!(apply_overlay_input(&mut app, RemoteOverlayOp::Filter("bet".into())).is_empty());
        assert_eq!(app.picker.query, "bet");
        assert_eq!(app.picker.matches().len(), 1);
        // "alpha" is filtered out → selecting it is a no-op, not a mis-commit of "beta".
        assert!(apply_overlay_input(&mut app, RemoteOverlayOp::Select("alpha".into())).is_empty());
    }

    #[test]
    fn overlay_select_on_the_palette_materializes_the_command_line() {
        use forge_tui::KeyKind as K;
        let mut app = forge_tui::App::default();
        app.palette.open_with("");
        let keys = apply_overlay_input(&mut app, RemoteOverlayOp::Select("model".into()));
        assert_eq!(keys, vec![K::Enter]);
        // The palette's Enter dispatches `app.input` when it starts with '/' — the select must
        // have staged exactly what a local user would have typed.
        assert_eq!(app.input, "/model");
        assert_eq!(app.input_cursor, app.input.len());
    }

    #[test]
    fn overlay_filter_writes_the_config_edit_buffer_while_editing() {
        let mut app = forge_tui::App::default();
        app.config_editor.open_with(vec![forge_tui::SettingRow {
            path: "tui.fullscreen".into(),
            label: "Full-screen".into(),
            group: "tui".into(),
            value: "true".into(),
            ..Default::default()
        }]);
        // Not editing: filter narrows the row list.
        apply_overlay_input(&mut app, RemoteOverlayOp::Filter("full".into()));
        assert_eq!(app.config_editor.filter, "full");
        // Editing: the same verb replaces the pending VALUE (the page's free-text box), which
        // the synthesized Enter then commits through ConfigEditor::handle_key.
        app.config_editor.editing = Some(String::new());
        apply_overlay_input(&mut app, RemoteOverlayOp::Filter("false".into()));
        assert_eq!(app.config_editor.editing.as_deref(), Some("false"));
        assert_eq!(app.config_editor.filter, "full", "filter untouched");
    }

    #[test]
    fn overlay_select_on_informational_overlays_moves_the_cursor_only() {
        let mut app = forge_tui::App::default();
        app.mesh_overlay.open = true;
        app.mesh_overlay.candidates = vec![
            forge_tui::MeshCandRow {
                model: "a".into(),
                ..Default::default()
            },
            forge_tui::MeshCandRow {
                model: "b".into(),
                ..Default::default()
            },
        ];
        let keys = apply_overlay_input(&mut app, RemoteOverlayOp::Select("b".into()));
        assert!(
            keys.is_empty(),
            "mesh rows are a browsing highlight, no Enter"
        );
        assert_eq!(app.mesh_overlay.cursor, 1);
    }

    /// The e2e-style drive of the parity mechanism: a remote client opens the `/model` picker,
    /// navigates, and selects — and the session's model pin actually changes. Uses the REAL
    /// pieces of the path: `apply_overlay_input` for the wire verbs, the picker's own
    /// `move_up`/`move_down` (exactly what the key loop calls for ↑/↓), and `picker_accept`
    /// (exactly what the key loop calls on Enter for `ModelPin`).
    #[tokio::test]
    async fn remote_drive_of_the_model_pin_picker_changes_the_pin() {
        use forge_tui::KeyKind as K;
        let config = forge_config::Config::default();
        let session = Arc::new(tokio::sync::Mutex::new(
            Session::start(
                Arc::new(forge_store::Store::open_in_memory().unwrap()),
                Arc::new(forge_provider::MockProvider),
                Arc::new(forge_mesh::HeuristicRouter::new(config.clone())),
                ToolRegistry::with_core_tools(),
                Box::new(forge_tui::HeadlessPresenter::new(false)),
                config,
                ".",
            )
            .unwrap(),
        ));
        assert_eq!(session.lock().await.pinned_model(), None);

        let mut app = forge_tui::App::default();
        app.picker.open_with(
            forge_tui::PickerKind::ModelPin,
            "⊕ pin model",
            picker_rows(&["mesh", "groq::llama-3.3-70b", "groq::qwen3-32b"]),
        );
        // The phone shows the projected overlay…
        let overlay = app.remote_overlay().expect("picker projects");
        assert_eq!(overlay.kind, "picker:model_pin");
        assert_eq!(overlay.rows.len(), 3);

        // …navigates down twice (OverlayNav{delta:2} → two Down keys through the key path)…
        for key in apply_overlay_input(&mut app, RemoteOverlayOp::Nav(2)) {
            match key {
                K::Down => app.picker.move_down(),
                K::Up => app.picker.move_up(),
                other => panic!("nav synthesizes only arrows, got {other:?}"),
            }
        }
        assert_eq!(app.picker.selected_row().unwrap().id, "groq::qwen3-32b");

        // …then taps the llama row (OverlaySelect → cursor move + synthesized Enter).
        let keys = apply_overlay_input(
            &mut app,
            RemoteOverlayOp::Select("groq::llama-3.3-70b".into()),
        );
        assert_eq!(keys, vec![K::Enter]);
        let row = app.picker.selected_row().cloned().expect("row selected");
        let kind = app.picker.kind.expect("picker kind");
        app.picker.close();
        picker_accept(kind, &row, &session, None, &mut app)
            .await
            .unwrap();
        assert_eq!(
            session.lock().await.pinned_model(),
            Some(&["groq::llama-3.3-70b".to_string()][..]),
            "the remote pick pinned the model"
        );

        // And picking "mesh" the same way clears the pin again.
        app.picker.open_with(
            forge_tui::PickerKind::ModelPin,
            "⊕ pin model",
            picker_rows(&["mesh", "groq::llama-3.3-70b"]),
        );
        let keys = apply_overlay_input(&mut app, RemoteOverlayOp::Select("mesh".into()));
        assert_eq!(keys, vec![K::Enter]);
        let row = app.picker.selected_row().cloned().unwrap();
        let kind = app.picker.kind.unwrap();
        app.picker.close();
        picker_accept(kind, &row, &session, None, &mut app)
            .await
            .unwrap();
        assert_eq!(session.lock().await.pinned_model(), None, "pin cleared");
    }

    /// The actual race being fixed: an `Attach` for an unrelated image lands first (ambient
    /// `pending_images`, e.g. from an adjacent message's upload), then a `Prompt` arrives with
    /// its OWN explicit `attachments` list — the resulting turn must carry ONLY what that list
    /// specified, never the stale ambient one.
    #[tokio::test]
    async fn explicit_prompt_attachments_discard_stale_ambient_pending_images() {
        let dir = std::env::temp_dir().join(format!(
            "forge-prompt-attach-race-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let uploads = dir.join(".forge").join("uploads");
        std::fs::create_dir_all(&uploads).unwrap();
        let cwd = dir.display().to_string();

        let config = forge_config::Config::default();
        let session = Arc::new(tokio::sync::Mutex::new(
            Session::start(
                Arc::new(forge_store::Store::open_in_memory().unwrap()),
                Arc::new(forge_provider::MockProvider),
                Arc::new(forge_mesh::HeuristicRouter::new(config.clone())),
                ToolRegistry::with_core_tools(),
                Box::new(forge_tui::HeadlessPresenter::new(false)),
                config,
                ".",
            )
            .unwrap(),
        ));

        // Simulate the stale ambient `Attach`: an image meant for a DIFFERENT, adjacent
        // message, already sitting in the session's pending-images queue.
        session
            .lock()
            .await
            .attach_images(vec![forge_types::ImageAttachment {
                media_type: "image/jpeg".into(),
                data_base64: "stale-unrelated-image".into(),
            }]);

        let mut app = forge_tui::App::default();
        let mut remote_notes = Vec::new();

        // This message's OWN correlated attachment: a real image inside the upload area.
        let real_path = uploads.join("real.png");
        std::fs::write(&real_path, crate::image_input::test_png()).unwrap();
        let attachments = vec![remote::PromptAttachment {
            path: real_path.display().to_string(),
            image: true,
        }];

        let mentions = resolve_prompt_attachments(
            &session,
            &mut app,
            &mut remote_notes,
            &cwd,
            Some(attachments),
        )
        .await;
        assert_eq!(
            mentions,
            vec![real_path.display().to_string()],
            "the image's upload path is recorded as a mention so the stored user row keeps it"
        );

        let images = session.lock().await.take_pending_images();
        assert_eq!(
            images.len(),
            1,
            "only the explicit list's image rides this turn"
        );
        assert_eq!(images[0].media_type, "image/png");
        assert_ne!(
            images[0].data_base64, "stale-unrelated-image",
            "the stale ambient image from the unrelated Attach must not leak in"
        );

        // An absent list (older client / TUI) must leave ambient state untouched — it's a
        // no-op, not a second discard.
        session
            .lock()
            .await
            .attach_images(vec![forge_types::ImageAttachment {
                media_type: "image/gif".into(),
                data_base64: "still-ambient".into(),
            }]);
        let mentions =
            resolve_prompt_attachments(&session, &mut app, &mut remote_notes, &cwd, None).await;
        assert!(mentions.is_empty());
        let images = session.lock().await.take_pending_images();
        assert_eq!(
            images.len(),
            1,
            "absent list leaves ambient pending_images alone"
        );
        assert_eq!(images[0].data_base64, "still-ambient");

        // An EMPTY list is authoritative: a tray item the user removed (already uploaded, so
        // ambient on the host) must not ride this prompt.
        session
            .lock()
            .await
            .attach_images(vec![forge_types::ImageAttachment {
                media_type: "image/gif".into(),
                data_base64: "removed-from-tray".into(),
            }]);
        let mentions = resolve_prompt_attachments(
            &session,
            &mut app,
            &mut remote_notes,
            &cwd,
            Some(Vec::new()),
        )
        .await;
        assert!(mentions.is_empty());
        assert!(
            session.lock().await.take_pending_images().is_empty(),
            "empty explicit list discards the ambient image"
        );

        // Loading for a busy (queued) prompt returns the image instead of attaching it, so it
        // can travel with the queue entry.
        let loaded = load_prompt_attachments(
            &mut app,
            &mut remote_notes,
            &cwd,
            vec![remote::PromptAttachment {
                path: real_path.display().to_string(),
                image: true,
            }],
        );
        assert_eq!(loaded.images.len(), 1);
        assert_eq!(loaded.mentions, vec![real_path.display().to_string()]);
        assert!(
            session.lock().await.take_pending_images().is_empty(),
            "the session's ambient images stay untouched"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A path outside `.forge/uploads/` in an explicit attachments list is refused with a note,
    /// exactly like the ambient `Attach` confinement check — a WS client can't use the new
    /// correlated path to read an arbitrary host file either.
    #[tokio::test]
    async fn explicit_prompt_attachments_confines_paths_to_the_upload_area() {
        let dir = std::env::temp_dir().join(format!(
            "forge-prompt-attach-confine-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join(".forge").join("uploads")).unwrap();
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"not an upload").unwrap();
        let cwd = dir.display().to_string();

        let config = forge_config::Config::default();
        let session = Arc::new(tokio::sync::Mutex::new(
            Session::start(
                Arc::new(forge_store::Store::open_in_memory().unwrap()),
                Arc::new(forge_provider::MockProvider),
                Arc::new(forge_mesh::HeuristicRouter::new(config.clone())),
                ToolRegistry::with_core_tools(),
                Box::new(forge_tui::HeadlessPresenter::new(false)),
                config,
                ".",
            )
            .unwrap(),
        ));
        let mut app = forge_tui::App::default();
        let mut remote_notes = Vec::new();

        let mentions = resolve_prompt_attachments(
            &session,
            &mut app,
            &mut remote_notes,
            &cwd,
            Some(vec![remote::PromptAttachment {
                path: outside.display().to_string(),
                image: false,
            }]),
        )
        .await;
        assert!(mentions.is_empty(), "refused path never becomes a mention");
        assert!(remote_notes
            .iter()
            .any(|n| n.contains("not a file from this session's upload area")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn goal_completion_marker_must_be_a_standalone_reply() {
        assert!(is_goal_complete_marker(Some("GOAL COMPLETE")));
        assert!(is_goal_complete_marker(Some("\n  GOAL COMPLETE\n")));
        assert!(!is_goal_complete_marker(Some("Goal complete — fixed it.")));
        assert!(!is_goal_complete_marker(Some(
            "I will reply GOAL COMPLETE when done."
        )));
        assert!(!is_goal_complete_marker(None));
    }

    #[test]
    fn goal_stop_reason_stops_when_model_says_complete() {
        assert_eq!(
            goal_stop_reason(true, 1, 3, 2, 0),
            Some(GOAL_COMPLETE_REASON)
        );
    }

    #[test]
    fn goal_stop_reason_stops_when_all_tasks_done() {
        assert_eq!(
            goal_stop_reason(false, 3, 3, 2, 0),
            Some("🎯 goal complete — all tasks done")
        );
    }

    #[test]
    fn goal_stop_reason_stops_at_iteration_ceiling() {
        assert_eq!(
            goal_stop_reason(false, 1, 3, GOAL_MAX_ITERS, 0),
            Some("🎯 goal stopped — iteration ceiling")
        );
    }

    #[test]
    fn goal_stop_reason_stops_when_wedged() {
        assert_eq!(
            goal_stop_reason(false, 1, 3, 2, GOAL_NO_PROGRESS_MAX),
            Some("🎯 goal stalled — no task progress, stopping")
        );
    }

    #[test]
    fn goal_stop_reason_continues_with_open_tasks_and_progress() {
        assert_eq!(goal_stop_reason(false, 1, 3, 2, 0), None);
    }

    #[test]
    fn dequeue_prompt_drains_fifo() {
        let mut queue = vec!["  first correction  ".to_string(), "second".to_string()];
        let mut app = forge_tui::App::default();
        assert_eq!(
            dequeue_prompt(&mut queue, &mut app).as_deref(),
            Some("  first correction  ")
        );
        assert_eq!(queue, vec!["second"]);
    }

    #[test]
    fn interrupted_presenter_closes_an_active_workflow_before_reprompt() {
        let mut app = forge_tui::App::default();
        app.apply(forge_tui::PresenterEvent::WorkflowStarted {
            name: Some("stress".to_string()),
        });
        assert!(app.workflow.active);

        finish_interrupted_presenter(&mut app);

        assert!(!app.workflow.active);
        assert!(!app.workflow.open);
        assert_eq!(
            app.workflow
                .finished
                .as_ref()
                .map(|(ok, reason)| (*ok, reason.as_str())),
            Some((false, "interrupted by user"))
        );
    }

    #[test]
    fn model_skip_rebinds_autonomous_state_without_consuming_queued_work() {
        let mut loop_state = Some(LoopState::new(7, Vec::new(), None, None));
        if let Some(ls) = loop_state.as_mut() {
            ls.iter = 3;
        }
        let mut goal_state = Some(GoalState::new(
            7,
            "finish".to_string(),
            Vec::new(),
            None,
            None,
        ));
        if let Some(gs) = goal_state.as_mut() {
            gs.iter = 4;
            gs.prev_done = 2;
            gs.no_progress = 1;
        }
        let queue = vec!["apply correction".to_string(), "then verify".to_string()];

        rebind_autonomous_generation(&mut loop_state, &mut goal_state, 9);

        assert!(matches!(
            loop_state,
            Some(LoopState {
                gen: 9,
                iter: 3,
                ..
            })
        ));
        assert!(matches!(
            goal_state,
            Some(GoalState {
                gen: 9,
                iter: 4,
                ..
            })
        ));
        assert_eq!(queue, vec!["apply correction", "then verify"]);
    }
}
