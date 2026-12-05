pub(crate) use super::dispatch_types::*;
use super::*;

/// [`dispatch_command`] for the interactive chat loop. A command that fails says so in the
/// transcript and the chat carries on: the loop used to propagate the error with `?`, which ended
/// the whole chat — and the terminal session with it — over, for example, `/resume` finding the
/// store newer than this binary after an upgrade.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_chat_command(
    line: &str,
    session: &Arc<tokio::sync::Mutex<Session>>,
    tui: Option<&mut forge_tui::Tui>,
    app: &mut forge_tui::App,
    catalog: &forge_skills::Catalog,
    armed: &mut std::collections::HashSet<String>,
    trust_project: bool,
    busy: bool,
    assay_lenses: &mut Vec<forge_types::FindingCategory>,
    assay_scope: &mut forge_types::AssayScope,
) -> Result<DispatchOutcome> {
    match dispatch_command(
        line,
        session,
        tui,
        app,
        catalog,
        armed,
        trust_project,
        busy,
        assay_lenses,
        assay_scope,
    )
    .await
    {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            app.note(&format!("⚠ {line}: {error:#}"));
            Ok(DispatchOutcome::Handled)
        }
    }
}

/// Execute a slash command (command-skill-system.md). Builtins are matched first; an unrecognised
/// `/name` falls through to the file-based command/skill [`forge_skills::Catalog`]. Returns
/// [`DispatchOutcome`]. Session-mutating commands (`/new`, `/resume`, `/clear`) and file
/// commands/skills are gated while a turn holds the session `Mutex`. All session access is
/// `lock().await` — no blocking on the render-loop thread (the #45 invariant).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_command(
    line: &str,
    session: &Arc<tokio::sync::Mutex<Session>>,
    mut tui: Option<&mut forge_tui::Tui>,
    app: &mut forge_tui::App,
    catalog: &forge_skills::Catalog,
    armed: &mut std::collections::HashSet<String>,
    trust_project: bool,
    busy: bool,
    assay_lenses: &mut Vec<forge_types::FindingCategory>,
    assay_scope: &mut forge_types::AssayScope,
) -> Result<DispatchOutcome> {
    use forge_tui::CommandAction;
    // The last line of defence: whichever path a host-only command took here (typed as remote
    // keys, a palette pick), a remote origin never opens its menu or confirms its action.
    if let Some(refusal) = super::support::origin_refusal(line) {
        app.note(refusal);
        return Ok(DispatchOutcome::Handled);
    }
    app.note_command_used(line);
    let action = forge_tui::parse_command(line);
    // Commands that need the session lock (held by the running turn) are queued by the input
    // surfaces before dispatch (`busy_commands::route_busy_line`); this guards direct callers.
    // File commands/skills guard themselves in `dispatch_catalog`.
    let mutates = !matches!(action, CommandAction::Unknown(_) | CommandAction::Quit)
        && busy_policy(&action) != BusyPolicy::Immediate;
    if busy && mutates {
        app.note("⚠ finish or Esc the current turn first");
        return Ok(DispatchOutcome::Handled);
    }
    match action {
        CommandAction::Help | CommandAction::Keys => match tui.as_mut() {
            Some(tui) => {
                let tab = if matches!(action, CommandAction::Help) {
                    forge_tui::HelpTab::Commands
                } else {
                    forge_tui::HelpTab::Keybinds
                };
                app.open_help(tui, tab);
            }
            None => app.note("⌨ /help is host-only (a fullscreen reference viewer)"),
        },
        CommandAction::Status => super::status_cmd::run(app),
        CommandAction::Fork(message) => {
            return super::fork_cmd::fork(session, tui, app, message).await
        }
        CommandAction::Stash(op) => app.stash_command(op),
        CommandAction::Delete if tui.is_none() => app
            .note("⚠ /delete runs in a terminal chat; in the app use Delete from the session menu"),
        CommandAction::Delete => {
            let found = super::slash_commands::session_store(session, &app.session_id);
            match found {
                Some((store, id)) => super::delete_flow::open(app, &store, &id, true).await,
                None => app.note("not ready yet; try /delete again in a moment"),
            }
        }
        CommandAction::Skills => super::fork_cmd::skills(catalog, app),
        CommandAction::Quit => return Ok(DispatchOutcome::Quit),
        CommandAction::Claude => {
            // The switch itself runs after the TUI has restored the terminal (see `chat`).
            let id = session.lock().await.session_id().to_string();
            match super::super::switch::stage_claude_switch(&id, tui.is_some()) {
                Ok(()) => return Ok(DispatchOutcome::Quit),
                Err(note) => app.note(note),
            }
        }
        CommandAction::ClearScreen => {
            if let Some(tui) = tui.as_mut() {
                tui.clear_screen();
            }
            app.clear_transcript();
            app.note("— screen cleared —");
        }
        CommandAction::New => {
            let cwd = session.lock().await.workspace_scope();
            {
                let mut s = session.lock().await;
                s.reset_fresh_hooked(&cwd)
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            }
            if let Some(tui) = tui.as_mut() {
                tui.clear_screen();
            }
            app.clear_transcript();
            app.reset_session_stats();
            app.note("● new session");
        }
        // `/mode` opens the operating-mode (temper) picker — a reliable, discoverable alternative
        // to SHIFT+TAB. Enter sets the chosen temper in picker_accept.
        CommandAction::Mode => {
            let current = {
                let s = session.lock().await;
                s.temper().label()
            };
            let rows = forge_types::PermissionMode::all()
                .iter()
                .map(|m| {
                    let mark = if m.label() == current {
                        "   ● current"
                    } else {
                        ""
                    };
                    forge_tui::PickerRow {
                        id: m.label().to_string(),
                        title: m.label().to_string(),
                        subtitle: format!("{}{mark}", m.description()),
                    }
                })
                .collect();
            app.picker.open_with(
                forge_tui::PickerKind::Tempers,
                "switch operating mode",
                rows,
            );
        }
        // `/assay` enters Assay mode: pick analysis-only vs full cleanup; the crew then runs as a
        // background task (spawned in the picker-Enter handler so the spinner ticks).
        CommandAction::Assay { only, skip, scope } => {
            // Compute the lens set from --only/--skip and store for picker resolution.
            let crew = forge_types::FindingCategory::crew();
            *assay_lenses = if !only.is_empty() {
                crew.iter()
                    .filter(|l| only.iter().any(|o| o == l.as_str()))
                    .copied()
                    .collect()
            } else if !skip.is_empty() {
                crew.iter()
                    .filter(|l| !skip.iter().any(|s| s == l.as_str()))
                    .copied()
                    .collect()
            } else {
                Vec::new() // empty = use full crew (default)
            };
            // Resolve the scope string into a typed AssayScope.
            *assay_scope = if scope == "--diff" {
                forge_types::AssayScope::Diff
            } else if let Some(b) = scope.strip_prefix("--branch ") {
                forge_types::AssayScope::Branch(b.to_string())
            } else if let Some(r) = scope.strip_prefix("--since ") {
                forge_types::AssayScope::Since(r.to_string())
            } else if !scope.is_empty() {
                forge_types::AssayScope::Path(scope)
            } else {
                forge_types::AssayScope::Repo
            };
            let rows = vec![
                forge_tui::PickerRow {
                    id: "analysis".into(),
                    title: "Analysis only".into(),
                    subtitle: "review & ranked report — no edits".into(),
                },
                forge_tui::PickerRow {
                    id: "cleanup".into(),
                    title: "Full cleanup (Refine)".into(),
                    subtitle: "analyze, then auto-fix findings — permission-gated, /undo to revert"
                        .into(),
                },
            ];
            app.picker
                .open_with(forge_tui::PickerKind::AssayChoice, "⚒ assay — choose", rows);
        }
        // `/resume [prefix]` and `/sessions` both open the interactive picker; a prefix pre-fills
        // its filter. Resolving + swapping the session happens on Enter (picker_accept).
        CommandAction::Resume(prefix) => open_sessions_picker(app, &prefix)?,
        CommandAction::ListSessions => open_sessions_picker(app, "")?,
        // `/model <id>` pins a specific model for the rest of this session; `/model` opens
        // the picker. The picker includes a mesh row to clear an existing pin.
        // Works while a turn is running (pin takes effect on the NEXT turn).
        CommandAction::PinModel(Some(model_id)) => {
            // `/model <full-id>` (contains `::`) → pin immediately, no picker.
            // `/model <partial>` → open the animated ModelPin picker pre-filtered.
            if model_id.contains("::") {
                super::model_switch::pin_from_command(session, app, &model_id).await;
            } else {
                open_model_pin_picker(session, app, &model_id).await?;
            }
        }
        CommandAction::PinModel(None) => open_model_pin_picker(session, app, "").await?,
        // `/effort <level>` pins the reasoning-effort level for subsequent turns.
        // `/effort [level]` pins the ceiling (bare opens the slider); `/effort exact <level>`
        // forces the rung the provider actually runs at. Both bodies live in `run/effort.rs`: this
        // file sits at its CI size ratchet (see `btw.rs` / `subagents.rs` for the same split).
        CommandAction::SetEffort(level) => {
            super::effort::set_effort_ceiling(session, app, level).await;
        }
        CommandAction::SetExactEffort(level) => {
            super::effort::set_exact_effort(session, app, level).await;
        }
        // `/subagents [free|pinned]` — whether children may route off this session's model pin.
        // The body lives in `run/subagents.rs`: this file sits at its CI size ratchet (see
        // `btw.rs` for the same split).
        CommandAction::Subagents(explicit) => {
            super::subagents::set_subagent_pin_release(session, app, explicit).await;
        }
        CommandAction::Crew(choice) => super::subagents::run_crew(session, app, choice).await,
        CommandAction::Delegation(explicit) => {
            super::subagents::set_delegation(session, app, explicit).await;
        }
        CommandAction::Theme(name) => super::theme_cmd::run_theme(app, name),
        CommandAction::Agents => super::agents_cmd::list_agents(session, app).await,
        // `/models` opens the interactive model browser: a provider list (with global counts in
        // the heading) that drills into each provider's models on Enter; Esc steps back.
        CommandAction::ListModels => open_models_root(session, app).await?,
        // `/config` launches the animated setup wizard full-screen (reconfigure mode): set
        // provider + search API keys, bridge plans, permission mode, and credit conservation.
        // Keys go to the OS keyring; all other settings are written to the user config file.
        // `/config` opens the dynamic settings editor (every scalar setting, fuzzy-searchable).
        // The guided provider/plan wizard now lives at `forge setup`.
        CommandAction::Config => {
            app.config_editor.open_with(config_editor_rows());
        }
        CommandAction::ToolOutput => super::output_view::open(app, tui.as_deref_mut())?,
        // `/thinking` toggles model reasoning/thinking block display for this session.
        CommandAction::Thinking => {
            app.show_thinking = !app.show_thinking;
            let state = if app.show_thinking { "on" } else { "off" };
            app.note(&format!("thinking display: {state}"));
        }
        // `/image <path>` attaches an image file to the next prompt as an input block.
        CommandAction::Image(path) => {
            let path = path.trim();
            if path.is_empty() {
                app.note("usage: /image <path>");
            } else {
                match crate::image_input::load_image_file(path) {
                    Ok((att, label)) => app.attach_image(att, &label),
                    Err(e) => app.note(&format!("⚠ {e:#}")),
                }
            }
        }
        CommandAction::Mcp(server) => {
            let s = session.lock().await;
            match server {
                Some(srv) => {
                    let tools = s.mcp_tool_lines(&srv);
                    if tools.is_empty() {
                        app.note(&format!("no tools for MCP server '{srv}' (not connected?)"));
                    } else {
                        app.note(&format!("{} tool(s) on '{srv}':", tools.len()));
                        for (name, desc) in tools {
                            app.note(&format!("  {name} — {desc}"));
                        }
                    }
                }
                None => app.apply(forge_tui::PresenterEvent::McpStatus(s.mcp_status())),
            }
        }
        // `/undo` and `/checkpoints` both open the same interactive picker over the per-turn
        // checkpoints — pick any past message to rewind (chat + files) to. Enter acts in
        // picker_accept.
        CommandAction::Undo => open_checkpoint_picker(session, app, "rewind to a message").await?,
        CommandAction::ListCheckpoints => {
            open_checkpoint_picker(session, app, "restore a checkpoint").await?
        }
        CommandAction::Checkpoint(name) => {
            {
                let mut s = session.lock().await;
                s.checkpoint(name.as_deref())
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            }
            match name {
                Some(n) => app.note(&format!("✓ checkpoint saved: {n}")),
                None => app.note("✓ checkpoint saved"),
            }
        }
        // `/compact [focus]` makes a model call → run it as a background task so the spinner
        // ticks. The focus is armed on the session as a one-shot directive, like `/reground`'s, so
        // every surface that spawns the compaction carries it without a new parameter.
        CommandAction::Compact(focus) => {
            if let Some(focus) = focus {
                session.lock().await.set_compact_focus(&focus);
            }
            return Ok(DispatchOutcome::RunCompact);
        }
        // `/commit [hint]` — one turn that commits the session's uncommitted work. The model does
        // it through the ordinary shell tool (and its permission gate); Forge never pushes here.
        CommandAction::Commit(hint) => {
            let root = session.lock().await.workspace_root().to_path_buf();
            if let Some(why) = super::dispatch_checks::git_blocker(&root, true) {
                app.note(why);
                return Ok(DispatchOutcome::Handled);
            }
            app.note("⎇ committing this session's work…");
            return Ok(DispatchOutcome::RunTurn {
                prompt: super::commit_prompt::commit_prompt(&hint),
                guidance: Vec::new(),
                tier: Some(forge_types::TaskTier::Standard),
            });
        }
        // `/btw <question>` also makes a model call — same background-task shape as `/compact`.
        CommandAction::Btw(question) => return Ok(DispatchOutcome::RunBtw { question }),
        // `/uncompact` makes no model call (pure store + in-memory restore) → handled inline,
        // like `/undo`/`/checkpoint`, rather than spawned as a background task. On success
        // `Session::uncompact` emits its own `PresenterEvent::Warning` (mirrors `compact`'s
        // convention) — only the no-op case needs a note here, since that path returns before
        // emitting anything.
        CommandAction::Uncompact => {
            let (before, after) = {
                let mut s = session.lock().await;
                s.uncompact().map_err(|e| anyhow::anyhow!("{e}"))?
            };
            if before == after {
                app.note("● nothing to uncompact — this session was never compacted");
            }
        }
        // `/reground`: the detection + notice are synchronous; the re-summary is a compaction with
        // a one-shot directive, so it reuses the `/compact` background task on every surface.
        CommandAction::Reground => {
            let report = {
                let mut s = session.lock().await;
                s.prepare_reground().map_err(|e| anyhow::anyhow!("{e}"))?
            };
            app.note(&report);
            return Ok(DispatchOutcome::RunCompact);
        }
        // `/refine` — Continual Harness (docs/features/continual-harness.md). `status` and
        // `rollback` are pure store reads/writes handled inline, like `/memories`/`/uncompact`;
        // the actual refinement pass makes a model call, so it's handed to the render loop as a
        // background task (`RunRefine`), exactly like `/compact`.
        CommandAction::Refine(forge_tui::RefineAction::Status) => {
            refine_cmd::refine_status(session, app).await?;
        }
        CommandAction::Refine(forge_tui::RefineAction::Rollback(id_arg)) => {
            refine_cmd::refine_rollback_cmd(session, app, &id_arg).await?;
        }
        CommandAction::Refine(forge_tui::RefineAction::Run {
            instructions,
            global,
        }) => {
            return Ok(DispatchOutcome::RunRefine {
                instructions,
                global,
            })
        }
        // `/copy [N]` — resolve the Nth-latest assistant response and hand it to the loop to copy
        // (the loop owns the clipboard). N is 1-based from the most recent (1 = last response).
        CommandAction::Copy { nth } => {
            let history = { session.lock().await.history() };
            match nth_assistant_response(&history, nth) {
                Some(text) => {
                    let blocks = extract_code_blocks(&text);
                    if blocks.is_empty() {
                        // No code → copy the whole response straight away (no picker needed).
                        return Ok(DispatchOutcome::CopyToClipboard(text));
                    }
                    // Code present → offer a picker: the full response, or any individual block.
                    // Row `id` is the index into `app.copy_candidates`; 0 = full response.
                    let mut rows = vec![forge_tui::PickerRow {
                        id: "0".into(),
                        title: "Full response".into(),
                        subtitle: format!("{} chars", text.chars().count()),
                    }];
                    let mut candidates: Vec<(String, String)> = vec![(String::new(), text.clone())];
                    for (i, (lang, code)) in blocks.into_iter().enumerate() {
                        let label = if lang.is_empty() {
                            format!("Code block {}", i + 1)
                        } else {
                            format!("Code block {} · {lang}", i + 1)
                        };
                        rows.push(forge_tui::PickerRow {
                            id: (i + 1).to_string(),
                            title: label,
                            subtitle: format!("{} lines", code.lines().count()),
                        });
                        candidates.push((lang, code));
                    }
                    app.copy_candidates = candidates;
                    app.picker.open_with(
                        forge_tui::PickerKind::CopyBlocks,
                        "copy — Enter: clipboard · w: write to file · Esc: cancel",
                        rows,
                    );
                }
                None => {
                    let n = history
                        .iter()
                        .filter(|(role, _)| matches!(role, forge_types::Role::Assistant))
                        .count();
                    app.note(&format!(
                        "no assistant response #{nth} to copy (only {n} so far)"
                    ));
                }
            }
        }
        CommandAction::Lattice(symbol) => {
            if symbol.is_empty() {
                app.note("usage: /lattice <symbol>");
            } else {
                let view = { session.lock().await.lattice_view(&symbol)? };
                match view {
                    None => app.note("lattice is disabled (set [lattice] enabled = true)"),
                    Some(v) => {
                        let rows = |hits: &[forge_index::NodeHit]| {
                            hits.iter()
                                .map(|h| {
                                    (h.kind.clone(), h.name.clone(), h.rel_path.clone(), h.line)
                                })
                                .collect::<Vec<_>>()
                        };
                        let why = v.why.map(|p| (p.author, p.date, p.commit, p.subject));
                        let lines = forge_tui::lattice_view_lines(
                            &v.query,
                            &rows(&v.roots),
                            &rows(&v.dependents),
                            why,
                        );
                        emit_scrollback(tui.as_deref_mut(), app, lines);
                    }
                }
            }
        }
        // `/init` — run the same tailored, safe setup turn as the session banner and opt-in.
        CommandAction::Init => {
            app.note("⚙ Setting up Forge for this project…");
            return Ok(project_setup_outcome());
        }
        // `/plan <task>` — planning mode: switch to read-only (Plan) temper and run a turn that
        // investigates and proposes a plan without making any edits. Approved with `/execute`.
        CommandAction::Plan(task) => {
            let task = task.trim().to_string();
            if task.is_empty() {
                app.note("usage: /plan <task> — investigate read-only and propose a plan");
                return Ok(DispatchOutcome::Handled);
            }
            let label = {
                let mut s = session.lock().await;
                s.set_temper(forge_types::PermissionMode::Plan).label()
            };
            app.set_temper(label);
            app.note(
                "🗺 planning mode — read-only. I'll investigate, then present a plan to approve.",
            );
            return Ok(DispatchOutcome::RunTurn {
                prompt: format!(
                    "Investigate the codebase as needed, then produce a concrete, ordered, \
step-by-step plan to accomplish the task below. Do NOT make any edits or run state-changing \
commands — this is planning only. When the plan is ready, call the `present_plan` tool with a \
short title and the ordered steps (each a title + optional one-line detail, plus any notes) so the \
user can review and approve it interactively. Do not just describe the plan in prose — present it \
with the tool.\n\nTask: {task}"
                ),
                guidance: Vec::new(),
                tier: Some(forge_types::TaskTier::Complex),
            });
        }
        // `/execute` — approve the proposed plan: switch to Auto-edit (AcceptEdits) and carry it out.
        CommandAction::Execute => {
            let label = {
                let mut s = session.lock().await;
                if s.temper() == forge_types::PermissionMode::Plan {
                    s.set_temper(forge_types::PermissionMode::AcceptEdits)
                        .label()
                } else {
                    s.temper().label()
                }
            };
            app.set_temper(label);
            app.note(&format!("⚒ executing the plan ({label})"));
            return Ok(DispatchOutcome::RunTurn {
                prompt: "Implement the plan you just proposed, step by step — make the edits and \
run the commands needed to carry it out. If something forces a deviation from the plan, say so \
and keep going."
                    .to_string(),
                guidance: Vec::new(),
                tier: Some(forge_types::TaskTier::Complex),
            });
        }
        // `/goal <objective>` — pin a persisted north-star, then run a turn that decomposes it
        // into a tracked task plan (update_tasks).
        CommandAction::Goal {
            objective,
            gates,
            max_tokens,
            max_minutes,
            budget,
            contract,
        } => {
            return gates::goal_outcome(
                session,
                app,
                objective,
                gates,
                max_tokens,
                max_minutes,
                budget,
                contract,
            )
            .await;
        }
        CommandAction::GoalControl(control) => {
            return goal_control_outcome(session, app, control).await;
        }
        // `/pr [title]` — a one-liner over the deterministic `open_pr` tool, which pushes and
        // opens the PR with generated evidence + provenance (docs/features/open-pr.md).
        CommandAction::Pr(title) => {
            let title = title.trim();
            let root = session.lock().await.workspace_root().to_path_buf();
            if let Some(why) = super::dispatch_checks::git_blocker(&root, false) {
                app.note(why);
                return Ok(DispatchOutcome::Handled);
            }
            let sid = session.lock().await.id().to_string();
            let title_line = if title.is_empty() {
                "a concise conventional-commit title".to_string()
            } else {
                format!("the title \"{title}\"")
            };
            app.note(&format!("⇪ preparing a pull request from session {sid}"));
            return Ok(DispatchOutcome::RunTurn {
                prompt: format!(
                    "Open a pull request for this session's work: commit it on a feature branch \
                     (create one if on the default branch; stage specific paths, never secrets), \
                     then call the `open_pr` tool (through tool_call if it is not listed) with \
                     {title_line} and a short what/why body. Do not run `gh pr create` yourself."
                ),
                guidance: Vec::new(),
                tier: Some(forge_types::TaskTier::Standard),
            });
        }
        // `/loop <task>` — autonomous re-run until the model signals completion.
        CommandAction::Loop {
            prompt,
            gates,
            max_tokens,
            max_minutes,
        } => {
            return Ok(gates::loop_outcome(
                app,
                prompt,
                gates,
                max_tokens,
                max_minutes,
            ));
        }
        // `/duel <task>` — model arena: race 2-3 mesh models on the same task, each in its own
        // isolated worktree, then pick a winner from a comparable picker.
        CommandAction::Duel(text) => {
            return Ok(match forge_core::duel_judge::DuelSpec::parse(&text) {
                Ok(spec) => DispatchOutcome::RunDuel { spec },
                Err(e) => {
                    app.note(&e);
                    DispatchOutcome::Handled
                }
            });
        }
        // `/voice` (also Ctrl+V) — open the recording overlay. If the configured whisper model
        // isn't on disk yet, kick off the download in the background (progress feeds the overlay)
        // and start recording once it lands; otherwise start recording immediately. Either way
        // `app.voice` is set here so the overlay is visible the instant this returns — only the
        // real system resources are handed back through `DispatchOutcome::PendingVoice`.
        CommandAction::Voice => {
            // A portable Linux release deliberately excludes CPAL/ALSA. Fail before resolving or
            // downloading a Whisper model: uploaded/file transcription still works in this build,
            // but a local recording can never start until microphone support is compiled in.
            if !forge_voice::Recorder::is_supported() {
                app.voice = Some(forge_tui::VoiceOverlay::error(
                    forge_voice::VoiceError::MicrophoneUnavailable.to_string(),
                ));
                return Ok(DispatchOutcome::PendingVoice(VoiceStart::Error));
            }
            let config = forge_config::load().unwrap_or_default();
            let kind: forge_voice::ModelKind = config
                .voice
                .model
                .parse()
                .unwrap_or(forge_voice::ModelKind::Base);
            let models_dir = match crate::voice::models_dir() {
                Ok(d) => d,
                Err(e) => {
                    app.note(&format!("voice: {e}"));
                    return Ok(DispatchOutcome::Handled);
                }
            };
            let model_path = models_dir.join(kind.file_name());
            let have_model = tokio::fs::try_exists(&model_path).await.unwrap_or(false);
            if have_model {
                match forge_voice::Recorder::start() {
                    Ok(handle) => {
                        app.voice = Some(forge_tui::VoiceOverlay::recording(false));
                        return Ok(DispatchOutcome::PendingVoice(VoiceStart::Recording {
                            handle,
                            model_path,
                        }));
                    }
                    Err(e) => {
                        app.voice = Some(forge_tui::VoiceOverlay::error(e.to_string()));
                        return Ok(DispatchOutcome::PendingVoice(VoiceStart::Error));
                    }
                }
            }
            let (progress_tx, progress_rx) = tokio::sync::watch::channel((0u64, None::<u64>));
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let result = forge_voice::ensure_model(kind, &models_dir, move |done, total| {
                    let _ = progress_tx.send((done, total));
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|_path| forge_voice::Recorder::start().map_err(|e| e.to_string()));
                let _ = done_tx.send(result);
            });
            app.voice = Some(forge_tui::VoiceOverlay::downloading(kind.as_str()));
            return Ok(DispatchOutcome::PendingVoice(VoiceStart::Downloading {
                model_path,
                progress_rx,
                done_rx,
            }));
        }
        // `/replay <id>` — show a transcript inline; `/replay <a> <b>` diffs two sessions.
        CommandAction::Replay(id_a, id_b) => {
            if id_a.is_empty() {
                app.note("usage: /replay <id>  or  /replay <id-a> <id-b>");
                return Ok(DispatchOutcome::Handled);
            }
            let text = {
                let s = session.lock().await;
                match id_b {
                    None => {
                        // resolve prefix → full id, load, render
                        let ids = s
                            .matching_session_ids(&id_a)
                            .map_err(|e| anyhow::anyhow!("{e}"))?;
                        match ids.first() {
                            None => format!("no session matching '{id_a}'"),
                            Some(full) => {
                                let entries =
                                    s.load_replay(full).map_err(|e| anyhow::anyhow!("{e}"))?;
                                crate::replay::render_transcript(
                                    &full[..full.len().min(8)],
                                    &entries,
                                )
                            }
                        }
                    }
                    Some(id_b) => {
                        let ids_a = s
                            .matching_session_ids(&id_a)
                            .map_err(|e| anyhow::anyhow!("{e}"))?;
                        let ids_b = s
                            .matching_session_ids(&id_b)
                            .map_err(|e| anyhow::anyhow!("{e}"))?;
                        match (ids_a.first(), ids_b.first()) {
                            (Some(fa), Some(fb)) => {
                                let ea = s.load_replay(fa).map_err(|e| anyhow::anyhow!("{e}"))?;
                                let eb = s.load_replay(fb).map_err(|e| anyhow::anyhow!("{e}"))?;
                                let d = crate::replay::diff(&ea, &eb);
                                let fa8 = &fa[..fa.len().min(8)];
                                let fb8 = &fb[..fb.len().min(8)];
                                let mut out = crate::replay::render_diff(fa8, fb8, &d);
                                out.push('\n');
                                out.push_str(&crate::replay::render_turn_diff(fa8, fb8, &ea, &eb));
                                out
                            }
                            (None, _) => format!("no session matching '{id_a}'"),
                            (_, None) => format!("no session matching '{id_b}'"),
                        }
                    }
                }
            };
            emit_text(tui, app, &text);
        }
        // `/export [path]` — render THIS session's transcript to one self-contained HTML file.
        CommandAction::Export(path_arg) => return export_cmd(session, path_arg, app).await,
        CommandAction::Stats(days) => {
            let text = match crate::open_store().and_then(|store| {
                super::super::stats_poster::run(&store, days.unwrap_or(365), None)
            }) {
                Ok(text) => text,
                Err(error) => format!("stats unavailable: {error}"),
            };
            emit_text(tui, app, &text);
        }
        CommandAction::Usage => {
            // Open immediately with fast session data; bridge stats load in background.
            let (
                (
                    month_usd,
                    by_model_5h,
                    by_model,
                    by_model_week,
                    (daily_cap, monthly_cap, weekly_cap),
                    _,
                ),
                (session_in, session_out, session_usd),
            ) = {
                let s = session.lock().await;
                (
                    (
                        s.spend_this_month_usd(),
                        s.spend_by_model_5h(),
                        s.spend_by_model_today(),
                        s.spend_by_model_week(),
                        s.budget_caps(),
                        s.bridge_fractions(),
                    ),
                    s.session_usage_db(),
                )
            };
            app.usage_overlay.open = true;
            app.usage_overlay.loading = true;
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
            // Bridge stats (subscription %s) fill in via the PendingUsage receiver.
            let (tx, rx) = tokio::sync::oneshot::channel::<bridge_stats::BridgeStats>();
            tokio::spawn(async move {
                let bstats = tokio::task::spawn_blocking(bridge_stats::fetch)
                    .await
                    .unwrap_or_default();
                let _ = tx.send(bstats);
            });
            // Claude quota refresh is fire-and-forget; tick-based auto-refresh picks it up.
            if claude_quota_is_stale(session, 300).await {
                let s = session.clone();
                tokio::spawn(async move { refresh_claude_quota(&s).await });
            }
            return Ok(DispatchOutcome::PendingUsage(rx));
        }
        CommandAction::Mesh(arg) => {
            let prompt = arg.unwrap_or_default();
            let to_explain = if prompt.trim().is_empty() {
                "design and prove correct a concurrent lock-free algorithm".to_string()
            } else {
                prompt.clone()
            };
            // Open immediately with loading spinner; bridge stats + routing compute in background.
            app.mesh_overlay = forge_tui::MeshOverlay {
                open: true,
                loading: true,
                prompt: prompt.trim().to_string(),
                ..Default::default()
            };
            let (tx, rx) = tokio::sync::oneshot::channel::<Option<forge_tui::MeshOverlay>>();
            let session_c = session.clone();
            let prompt_str = prompt.trim().to_string();
            tokio::spawn(async move {
                // `/mesh` must use the same fresh shared Codex snapshot as `forge mesh` and a
                // real route. Do this before taking the session lock: the OAuth probe is bounded
                // but network-backed, while explain_routing itself is synchronous.
                let store = { session_c.lock().await.store.clone() };
                crate::cli::commands::models::refresh_codex_quota(&store).await;
                crate::cli::commands::models::refresh_polled_quotas(&store).await;
                let bstats = tokio::task::spawn_blocking(bridge_stats::fetch)
                    .await
                    .unwrap_or_default();
                if claude_quota_is_stale(&session_c, 300).await {
                    let sc = session_c.clone();
                    tokio::spawn(async move { refresh_claude_quota(&sc).await });
                }
                let inspector = {
                    let s = session_c.lock().await;
                    seed_subscription_stats(&s, &bstats);
                    s.routing_inspector()
                };
                let exp = match inspector {
                    Some(inspector) => Some(inspector.explain(&to_explain).await),
                    None => None,
                };
                let _ = tx.send(exp.map(|e| mesh_overlay::build_mesh_overlay(e, &prompt_str)));
            });
            return Ok(DispatchOutcome::PendingMesh(rx));
        }
        // `/remote` toggles remote control. The render loop owns the `RemoteControl` handle (it
        // needs the presenter channel + App state to broadcast snapshots + drain inputs), so the
        // command just signals the desired bind mode; the loop starts/stops the server there.
        CommandAction::Remote { mode } => {
            let exposure = match mode {
                forge_tui::RemoteMode::Lan => remote::Exposure::Lan,
                forge_tui::RemoteMode::Local => remote::Exposure::Local,
                forge_tui::RemoteMode::Anywhere => remote::Exposure::Anywhere,
            };
            return Ok(DispatchOutcome::ToggleRemote { exposure });
        }
        CommandAction::Notes if tui.is_some() => {
            let project = session
                .lock()
                .await
                .workspace_root()
                .to_string_lossy()
                .into_owned();
            app.notes_overlay.open();
            app.notes_overlay.data.project = forge_store::project_key(&project);
        }
        CommandAction::Notes => {
            app.note("/notes opens in the interactive TUI. From a shell, use: forge notes")
        }
        CommandAction::Run if tui.is_some() => app.run_menu.open(),
        CommandAction::Run => {
            app.note("/run needs the interactive TUI; define actions under [[actions]] in .forge/config.toml");
        }
        CommandAction::Control => super::control_menu::open(app, None),
        CommandAction::Access => super::access_menu::open(app, None),
        CommandAction::Turns => {
            match super::slash_commands::session_store(session, &app.session_id) {
                Some((store, id)) => super::turns_menu::open(app, &store, &id),
                None => app.note("/turns is not ready for this turn yet; try again in a moment"),
            }
        }
        CommandAction::Contract => super::contract_menu::open(app),
        CommandAction::AgentClis => agents_menu::open_or_explain(app, tui.is_some()),
        CommandAction::Anywhere if tui.is_some() => app.anywhere_menu.open(),
        CommandAction::Import if tui.is_some() => app.import_menu.open(super::import_menu::fallback_dir()),
        CommandAction::Issues if tui.is_some() => app.issues_menu.open(),
        CommandAction::Issues => app.note("/issues opens in a terminal chat; run `forge issues` instead"),
        CommandAction::Queue if tui.is_some() => app.queue_menu.open(),
        CommandAction::Queue => app.note("/queue opens in a terminal chat; run `forge prs queue` instead"),
        CommandAction::Ci => app.ci_menu.open(),
        CommandAction::Ship if tui.is_some() => app.ship_menu.open(),
        CommandAction::Ship => app.note("/ship opens in a terminal chat; run `forge ship <session>` instead"),
        CommandAction::ContinueClaude(q) if tui.is_some() => super::import_menu::cont_claude(app, q),
        CommandAction::ContinueClaude(_) => app.note("/continue-claude needs a terminal chat; run `forge switch --to forge` instead"),
        CommandAction::Import => app.note("/import opens in a terminal chat; run `forge import scan` and `forge import sessions` instead"),
        CommandAction::Worktree(arg) => {
            super::workspace_menu::worktree_command(&arg, session, app, tui.is_some())
        }
        CommandAction::Project if tui.is_some() => {
            super::workspace_menu::open(app, forge_tui::workspace_menu::Kind::Projects)
        }
        CommandAction::Project => app.note("/project opens an overlay in the chat TUI"),
        CommandAction::Clone(url) => super::workspace_menu::clone_command(&url, app, tui.is_some()),
        CommandAction::Home => super::workspace_menu::home_command(session, app).await,
        CommandAction::Strip(arg) => super::panes::toggle(app, "strip", &arg),
        CommandAction::Sidebar(arg) => super::panes::toggle(app, "sidebar", &arg),
        CommandAction::Ide if tui.is_some() => app.ide_requested = true,
        CommandAction::Ide => app.note("/ide needs the interactive chat; run `forge ide`"),
        CommandAction::Jobs if tui.is_some() => app.jobs_overlay.open(),
        CommandAction::Jobs => app.note("/jobs needs the interactive chat"),
        CommandAction::History(query) if tui.is_some() => app.history_overlay.open(&query),
        CommandAction::History(_) => app.note("/history needs the interactive chat"),
        CommandAction::Diff(path) if tui.is_some() && app.fullscreen && path.trim().is_empty() => {
            app.open_diff_overlay()
        }
        CommandAction::Anywhere => super::anywhere_menu::status_and_open_page(app),
        // `/remember <text>` — save a durable memory for this project.
        CommandAction::Remember(text) => {
            let text = text.trim().to_string();
            if text.is_empty() {
                app.note("usage: /remember <text>");
            } else {
                let scope = session.lock().await.workspace_scope();
                let session_id = {
                    let s = session.lock().await;
                    s.id().to_string()
                };
                let s = session.lock().await;
                match s.store.add_memory(&scope, "fact", &text, &session_id) {
                    Ok(_) => app.note(&format!("💭 remembered: {text}")),
                    Err(e) => app.note(&format!("⚠ failed to remember: {e}")),
                }
            }
        }
        // `/board` — the project board drives the whole fleet from its own full-screen client, so
        // this session can only point at it.
        CommandAction::Board => {
            app.note("the project board is its own screen — run `forge board` in another terminal or pane");
        }
        // `/dispatch <request>` — the daemon runs the coordinator and its sessions; this session
        // only starts it (bounded, so the render loop never waits long) and points at the board.
        CommandAction::Dispatch(prompt) => {
            let cwd = session.lock().await.workspace_root().to_path_buf();
            app.note(&crate::cli::commands::dispatch::chat_dispatch_note(&prompt, &cwd).await);
        }
        // `/host` — machines added with `forge host add`.
        CommandAction::Host(arg) => super::host_menu::show(app, &arg),
        // `/memories` — list this project's memories.
        CommandAction::Memories => {
            let scope = session.lock().await.workspace_scope();
            let s = session.lock().await;
            match s.store.list_memories(&scope) {
                Ok(mems) if mems.is_empty() => app.note("no memories yet"),
                Ok(mems) => {
                    app.note(&format!("{} memories:", mems.len()));
                    for m in mems {
                        app.note(&format!(
                            "  {}  [{}] {}",
                            &m.id[..m.id.len().min(8)],
                            m.kind,
                            m.text
                        ));
                    }
                }
                Err(e) => app.note(&format!("⚠ failed to list memories: {e}")),
            }
        }
        // `/self-mcp [enable|disable]` — toggle or set the self-MCP sub-agent live.
        CommandAction::SelfMcp(explicit) => {
            let current = forge_config::load().map(|c| c.self_mcp).unwrap_or(false);
            let enable = explicit.unwrap_or(!current);
            match forge_config::write_self_mcp(enable) {
                Err(e) => app.note(&format!("⚠ self-mcp: failed to write config: {e}")),
                Ok(_) => {
                    if enable {
                        let exe = forge_types::self_exe::forge_executable();
                        let server = forge_config::McpServerConfig {
                            disabled_tools: Vec::new(),
                            name: "forge".to_string(),
                            transport: forge_config::McpTransport::Stdio {
                                command: exe.to_string_lossy().into_owned(),
                                args: vec!["mcp".to_string(), "agent".to_string()],
                                env: std::collections::HashMap::new(),
                            },
                            auth: None,
                            secret_env: vec![],
                            enabled: true,
                            shared: None,
                        };
                        let mut s = session.lock().await;
                        match s.add_mcp_server(server).await {
                            Ok(()) => app.note(
                                "self-MCP enabled — forge_chat / forge_assay now available \
                                 as tools in this session",
                            ),
                            Err(e) => app.note(&format!(
                                "self-MCP enabled in config but live connect failed: {e}"
                            )),
                        }
                    } else {
                        session.lock().await.remove_mcp_server("forge");
                        app.note("self-MCP disabled — sub-Forge MCP server disconnected");
                    }
                }
            }
        }
        CommandAction::Statusline(action) => {
            use forge_tui::StatuslineAction;
            let widget_name = |w: &forge_config::StatuslineWidget| -> String {
                match w {
                    forge_config::StatuslineWidget::Model => "model".into(),
                    forge_config::StatuslineWidget::Tier => "tier".into(),
                    forge_config::StatuslineWidget::SessionCost => "session_cost".into(),
                    forge_config::StatuslineWidget::Effort => "effort".into(),
                    forge_config::StatuslineWidget::Mode => "mode".into(),
                    forge_config::StatuslineWidget::TurnElapsed => "turn_elapsed".into(),
                    forge_config::StatuslineWidget::TokensIn => "tokens_in".into(),
                    forge_config::StatuslineWidget::TokensOut => "tokens_out".into(),
                    forge_config::StatuslineWidget::SessionTokens => "session_tokens".into(),
                    forge_config::StatuslineWidget::Throughput => "throughput".into(),
                    forge_config::StatuslineWidget::GitBranch => "git_branch".into(),
                    forge_config::StatuslineWidget::RepoName => "repo_name".into(),
                    forge_config::StatuslineWidget::QuotaClaude => "quota_claude".into(),
                    forge_config::StatuslineWidget::QuotaCodex => "quota_codex".into(),
                    forge_config::StatuslineWidget::QuotaOpencodeGo => "quota_opencode_go".into(),
                    forge_config::StatuslineWidget::QuotaPace => "quota_pace".into(),
                    forge_config::StatuslineWidget::McpStatus => "mcp_status".into(),
                    forge_config::StatuslineWidget::AnywhereSync => "anywhere_sync".into(),
                    forge_config::StatuslineWidget::Custom {
                        text,
                        shell: Some(cmd),
                        refresh_secs,
                    } => format!(
                        "custom(shell=\"{cmd}\", every {refresh_secs}s, fallback=\"{text}\")"
                    ),
                    forge_config::StatuslineWidget::Custom { text, .. } => {
                        format!("custom(\"{text}\")")
                    }
                }
            };
            match action {
                StatuslineAction::Layout => {
                    let cfg = &app.statusline_config;
                    let left: Vec<_> = cfg.left.iter().map(&widget_name).collect();
                    let center: Vec<_> = cfg.center.iter().map(&widget_name).collect();
                    let right: Vec<_> = cfg.right.iter().map(&widget_name).collect();
                    app.note("statusline layout:");
                    app.note(&format!("  left:   [{}]", left.join(", ")));
                    if !center.is_empty() {
                        app.note(&format!("  center: [{}]", center.join(", ")));
                    }
                    app.note(&format!("  right:  [{}]", right.join(", ")));
                    app.note("  /statusline toggle <widget>  to add/remove from right segment");
                    app.note("  /statusline reset  to restore defaults");
                    app.note("  /statusline edit   to open config file in $EDITOR");
                }
                StatuslineAction::Toggle(widget_name_str) => {
                    let widget = match widget_name_str.as_str() {
                        "model" => forge_config::StatuslineWidget::Model,
                        "tier" => forge_config::StatuslineWidget::Tier,
                        "session_cost" | "cost" => forge_config::StatuslineWidget::SessionCost,
                        "effort" => forge_config::StatuslineWidget::Effort,
                        "mode" | "temper" => forge_config::StatuslineWidget::Mode,
                        "turn_elapsed" | "elapsed" => forge_config::StatuslineWidget::TurnElapsed,
                        "tokens_in" => forge_config::StatuslineWidget::TokensIn,
                        "tokens_out" => forge_config::StatuslineWidget::TokensOut,
                        "session_tokens" => forge_config::StatuslineWidget::SessionTokens,
                        "git_branch" | "branch" => forge_config::StatuslineWidget::GitBranch,
                        "repo_name" | "repo" => forge_config::StatuslineWidget::RepoName,
                        "quota_claude" | "claude" => forge_config::StatuslineWidget::QuotaClaude,
                        "quota_codex" | "codex" => forge_config::StatuslineWidget::QuotaCodex,
                        "quota_opencode_go" | "opencode_go" | "go" => {
                            forge_config::StatuslineWidget::QuotaOpencodeGo
                        }
                        "quota_pace" | "pace" => forge_config::StatuslineWidget::QuotaPace,
                        "mcp_status" | "mcp" => forge_config::StatuslineWidget::McpStatus,
                        "anywhere_sync" | "sync" => forge_config::StatuslineWidget::AnywhereSync,
                        other => {
                            app.note(&format!(
                                "⚠ unknown widget '{other}' — use: model, tier, session_cost, \
                                 effort, mode, turn_elapsed, tokens_in, tokens_out, \
                                 session_tokens, git_branch, repo_name, quota_claude, \
                                 quota_codex, quota_opencode_go, quota_pace, mcp_status, anywhere_sync \
                                 (custom/shell widgets are \
                                 edited directly in the config file — see `/statusline edit`)"
                            ));
                            return Ok(DispatchOutcome::Handled);
                        }
                    };
                    let cfg = &mut app.statusline_config;
                    if widget == forge_config::StatuslineWidget::AnywhereSync && !cfg.lists(&widget)
                    {
                        cfg.hide_sync_badge = !cfg.hide_sync_badge;
                        let hidden = cfg.hide_sync_badge;
                        app.note(&format!(
                            "statusline: sync badge {}",
                            if hidden {
                                "hidden"
                            } else {
                                "shown while sync is on"
                            }
                        ));
                        match forge_config::write_statusline_config(&app.statusline_config.clone())
                        {
                            Ok(path) => app.note(&format!("  saved → {}", path.display())),
                            Err(e) => app.note(&format!("  ⚠ could not save config: {e}")),
                        }
                        return Ok(DispatchOutcome::Handled);
                    }
                    let note = match cfg.toggle_widget(widget) {
                        forge_config::WidgetToggle::RemovedRight => {
                            format!("statusline: removed '{widget_name_str}' from right")
                        }
                        forge_config::WidgetToggle::RemovedLeft => {
                            format!("statusline: removed '{widget_name_str}' from left")
                        }
                        forge_config::WidgetToggle::AddedRight => {
                            format!("statusline: added '{widget_name_str}' to right")
                        }
                    };
                    app.note(&note);
                    match forge_config::write_statusline_config(&app.statusline_config.clone()) {
                        Ok(path) => app.note(&format!("  saved → {}", path.display())),
                        Err(e) => app.note(&format!("  ⚠ could not save config: {e}")),
                    }
                }
                StatuslineAction::Reset => {
                    app.statusline_config = forge_config::StatuslineConfig {
                        command: app.statusline_config.command.take(),
                        ..Default::default()
                    };
                    match forge_config::write_statusline_config(&app.statusline_config.clone()) {
                        Ok(path) => app.note(&format!(
                            "statusline: reset to default (saved → {})",
                            path.display()
                        )),
                        Err(e) => app.note(&format!(
                            "statusline: reset in-memory (could not save: {e})"
                        )),
                    }
                }
                StatuslineAction::Edit => {
                    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".to_string());
                    if let Some(dir) = forge_config::config_dir() {
                        let path = dir.join("config.toml");
                        app.note(&format!("opening {}", path.display()));
                        let _ = std::process::Command::new(&editor).arg(&path).status();
                    } else {
                        app.note("⚠ no config directory available on this platform");
                    }
                }
            }
        }
        // `/workflow` — mesh-routed multi-agent workflow scripts (docs/rfcs/forge-workflow.md).
        CommandAction::Workflow(action) => {
            use forge_tui::WorkflowAction;
            match action {
                WorkflowAction::Run(goal) => {
                    let goal = goal.trim().to_string();
                    if goal.is_empty() {
                        app.note(
                            "usage: /workflow <goal> — authors and runs a mesh-routed multi-agent script",
                        );
                        return Ok(DispatchOutcome::Handled);
                    }
                    app.note(&format!("⚒ authoring a workflow script for: {goal}"));
                    return Ok(DispatchOutcome::RunTurn {
                        prompt: format!(
                            "Decompose this goal into a mesh-routed multi-agent workflow script \
and run it with the `run_workflow` tool. Use `phase(title)` to label logical stages, \
`pipeline(items, stage1, stage2, ...)` for \"the same steps applied to many items\" \
(independently — no barrier between items), `parallel(thunks)` for independent one-off fan-out, \
and plain `agent(prompt, opts)` for a single subtask — every one of these returns a Promise and \
must be awaited. Write real control flow (loops, conditionals, accumulation across rounds) for \
genuinely dynamic multi-step work; if the goal is just one or two independent subtasks, prefer \
`spawn_agents` instead — that's what it's for. Parse agent output defensively: agents return \
prose, so ask discovery agents for one item per line with no commentary and no code fences, \
split on newlines (never JSON.parse free-form prose), filter out empty or 'null' items before \
fanning out, and never interpolate a possibly-null value into an agent prompt. Always end the \
script with `return <final result>` so the run yields a relayable answer.\n\nGoal: {goal}"
                        ),
                        guidance: Vec::new(),
                        tier: Some(forge_types::TaskTier::Complex),
                    });
                }
                WorkflowAction::RunSaved { name, args } => {
                    if name.is_empty() {
                        app.note("usage: /workflow run <name> [args]");
                        return Ok(DispatchOutcome::Handled);
                    }
                    let args_value = if args.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(args)
                    };
                    return Ok(DispatchOutcome::RunSavedWorkflow {
                        name,
                        args: args_value,
                    });
                }
                WorkflowAction::List => {
                    let repo_root = session.lock().await.workspace_root().to_path_buf();
                    let workflows_dir = repo_root.join(".forge").join("workflows");
                    let names = forge_core::workflow::list_saved(&workflows_dir).await;
                    if names.is_empty() {
                        app.note(&format!(
                            "no saved workflows in {}",
                            workflows_dir.display()
                        ));
                    } else {
                        app.note(&format!("saved workflows ({}):", workflows_dir.display()));
                        for n in names {
                            app.note(&format!("  {n}"));
                        }
                    }
                }
            }
        }
        // `/heartbeat` — the user's OWN recurring re-entry prompt for this session (at most
        // one; a new `every` replaces it). Body lives in `heartbeat_cmd` so this file stays inside
        // its architecture-size budget.
        CommandAction::Heartbeat(action) => {
            heartbeat_cmd::dispatch_heartbeat(session, app, action).await?;
        }
        CommandAction::Context
        | CommandAction::Diff(_)
        | CommandAction::Permissions(_)
        | CommandAction::McpReconnect(_)
        | CommandAction::AddDir(_)
        | CommandAction::Doctor
        | CommandAction::Bug(_)
        | CommandAction::Rename(_)
        | CommandAction::Star
        | CommandAction::Done
        | CommandAction::Archived(_) => super::slash_commands::dispatch(action, session, app).await,
        // Not a builtin → try the file-based command/skill catalog.
        CommandAction::Unknown(_) => {
            return dispatch_catalog(line, catalog, session, app, armed, trust_project, busy).await
        }
    }
    Ok(DispatchOutcome::Handled)
}
