use super::*;

/// Format a context-window size as a human-readable badge (e.g. "128k ctx", "1M ctx").
fn fmt_ctx(w: u32) -> String {
    if w >= 1_000_000 {
        format!("{}M ctx", w / 1_000_000)
    } else {
        format!("{}k ctx", w / 1_000)
    }
}

/// Offer, on resuming a previously-compacted session, whether the MODEL should continue with the
/// compacted context (fast, fits) or re-read the full original history. Either way the user already
/// sees the full conversation in scrollback. Resolved in `picker_accept`.
pub(crate) fn open_resume_choice_picker(app: &mut forge_tui::App) {
    let rows = vec![
        forge_tui::PickerRow {
            id: "compacted".into(),
            title: "Continue with the compacted context (recommended)".into(),
            subtitle: "the model reads a summary of earlier turns — fast, fits the window".into(),
        },
        forge_tui::PickerRow {
            id: "full".into(),
            title: "Reload the FULL history into context (uncompacted)".into(),
            subtitle: "the model re-reads the entire conversation — may auto-compact again".into(),
        },
    ];
    app.picker.open_with(
        forge_tui::PickerKind::ResumeMode,
        "this session was compacted — how should the model continue?",
        rows,
    );
}

/// Archive a session, or bring it back if it is archived. The row's own state decides, not the
/// view: a row is only un-archived if it is archived.
pub(crate) fn toggle_session_archive(id: &str) -> Result<()> {
    let store = open_store()?;
    if store.session_archived(id)? {
        store.unarchive_session(id)?;
    } else {
        store.archive_session(id)?;
    }
    Ok(())
}

pub(crate) fn open_sessions_picker(app: &mut forge_tui::App, query: &str) -> Result<()> {
    let store = open_store()?;
    // Tab flips between the live list and the archived-only list; resuming from the archived
    // view brings the session back (see `picker_accept`).
    let list: Vec<_> = if app.show_archived {
        store
            .list_sessions_for_resume()
            .context("listing sessions")?
            .into_iter()
            .filter(|s| s.archived)
            .collect()
    } else {
        store.list_sessions().context("listing sessions")?
    };
    if list.is_empty() {
        if app.show_archived {
            // An empty archived view would leave the picker blank with Tab as the only way out:
            // say so and stay on the live list instead.
            app.note("no archived sessions");
            app.show_archived = false;
            return open_sessions_picker(app, query);
        }
        app.note("no past sessions yet");
        return Ok(());
    }
    let active_ids = store.active_agent_session_ids().unwrap_or_default();
    let rows = list
        .into_iter()
        .take(200)
        .map(|s| {
            let is_active = active_ids.contains(&s.id);
            let id8: String = s.id.chars().take(8).collect();
            // A saved title takes precedence over the first-prompt fallback.
            let mut title = s
                .title
                .clone()
                .unwrap_or_else(|| session_title(s.preview.as_deref()));
            if s.archived {
                title = format!("▣ {title}");
            }
            if is_active {
                title = format!("⚡ {}", title);
            }
            let archived = if s.archived { " · [ARCHIVED]" } else { "" };
            let subtitle = if is_active {
                format!(
                    "[LIVE] {id8} · {} · {} msgs · ${:.4}",
                    fmt_age(s.last_activity),
                    s.message_count,
                    s.total_cost_usd,
                )
            } else {
                format!(
                    "{id8} · {} · {} msgs · ${:.4}{archived}",
                    fmt_age(s.last_activity),
                    s.message_count,
                    s.total_cost_usd,
                )
            };
            let id = if is_active {
                format!("observe:{}", s.id)
            } else {
                s.id
            };
            forge_tui::PickerRow {
                title,
                subtitle,
                id,
            }
        })
        .collect();
    app.picker.open_with(
        forge_tui::PickerKind::Sessions,
        if app.show_archived {
            "resume a session · Tab active · Del archive/unarchive · Ctrl+W delete"
        } else {
            "resume a session · Tab archived · Del archive · Ctrl+W delete · type to search titles and messages"
        },
        rows,
    );
    app.picker.query = query.to_string();
    app.picker.clamp();
    Ok(())
}

/// Rows per PageUp/PageDown in a picker: a screenful less the heading and the input chrome.
pub(crate) fn picker_page_rows(terminal_height: u16) -> usize {
    (terminal_height as usize).saturating_sub(6).clamp(1, 40)
}

/// `/sessions` filters its rows client-side, which only ever sees title, id and subtitle. The
/// daemon's search also reads message bodies; do the same here so a phrase that appears only in a
/// conversation finds it. Runs only for a real query the local rows barely answer, because it is a
/// full scan of the store.
pub(crate) fn augment_sessions_picker_search(app: &mut forge_tui::App) {
    if app.picker.kind != Some(forge_tui::PickerKind::Sessions) {
        return;
    }
    app.picker.reset_to_base();
    let query = app.picker.query.trim().to_string();
    if query.chars().count() < 3 || app.picker.matches().len() >= 5 {
        return;
    }
    let Ok(store) = open_store() else {
        return;
    };
    let Ok(hits) = store.search_sessions(&query, 20) else {
        return;
    };
    let known: std::collections::HashSet<String> = app
        .picker
        .matches()
        .into_iter()
        .map(|row| row.id.trim_start_matches("observe:").to_string())
        .collect();
    // A hit that is already in the opening list (it just did not match on its title) keeps that
    // row's id and title; only the subtitle changes to show where the text was found.
    let opened: std::collections::HashMap<String, (String, String)> = app
        .picker
        .base_rows()
        .iter()
        .map(|row| {
            (
                row.id.trim_start_matches("observe:").to_string(),
                (row.id.clone(), row.title.clone()),
            )
        })
        .collect();
    let extra: Vec<forge_tui::PickerRow> = hits
        .into_iter()
        .filter(|hit| !known.contains(&hit.id))
        .filter(|hit| hit.archived == app.show_archived)
        .map(|hit| {
            let id8: String = hit.id.chars().take(8).collect();
            let excerpt = hit.match_excerpt.clone().unwrap_or_default();
            let (row_id, title) = opened.get(&hit.id).cloned().unwrap_or_else(|| {
                (
                    hit.id.clone(),
                    hit.title
                        .clone()
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| format!("session {id8}")),
                )
            });
            forge_tui::PickerRow {
                title,
                subtitle: format!(
                    "{id8} · {} · {} msgs · …{}…",
                    fmt_age(hit.last_activity),
                    hit.message_count,
                    excerpt.replace('\n', " ")
                ),
                id: row_id,
            }
        })
        .collect();
    app.picker.extend_rows(extra);
    app.picker.clamp();
}

/// Read the session's checkpoints (one per turn, newest first) and open the rewind picker.
pub(crate) async fn open_checkpoint_picker(
    session: &Arc<tokio::sync::Mutex<Session>>,
    app: &mut forge_tui::App,
    heading: &str,
) -> Result<()> {
    let rows = {
        let s = session.lock().await;
        checkpoint_rows(&s.checkpoints().map_err(|e| anyhow::anyhow!("{e}"))?)
    };
    if rows.is_empty() {
        app.note("nothing to undo yet");
    } else {
        app.picker
            .open_with(forge_tui::PickerKind::Checkpoints, heading, rows);
    }
    Ok(())
}

/// One picker row per checkpoint, reading as a message list: the prompt preview is the title,
/// with the turn index + age as the subtitle.
pub(crate) fn checkpoint_rows(cps: &[forge_store::CheckpointRow]) -> Vec<forge_tui::PickerRow> {
    cps.iter()
        .map(|c| forge_tui::PickerRow {
            id: c.seq.to_string(),
            title: c
                .label
                .clone()
                .unwrap_or_else(|| format!("turn @ {}", c.seq)),
            subtitle: format!("#{} · {}", c.seq, fmt_age(c.created_at)),
        })
        .collect()
}

/// Build the top-level provider list for the `/models` browser, with a stats heading.
pub(crate) fn models_provider_view(
    cat: &forge_mesh::ModelCatalog,
    pricing: &forge_mesh::pricing::Pricing,
    benched: &forge_types::ModelHealth,
) -> (String, Vec<forge_tui::PickerRow>) {
    let s = cat.stats(pricing);
    let heading = format!(
        "⊞ models — {} total · {} frontier · {} free · {} subscription · {} providers",
        s.total, s.frontier, s.free, s.subscription, s.providers
    );
    let rows = cat
        .by_provider(pricing)
        .into_iter()
        .map(|g| {
            let benched_n = g
                .models
                .iter()
                .filter(|m| benched.is_benched(&m.id))
                .count();
            let mut parts = vec![format!("{} models", g.total())];
            if g.frontier() > 0 {
                parts.push(format!("{} frontier", g.frontier()));
            }
            if g.free() > 0 {
                parts.push(format!("{} free", g.free()));
            }
            if g.paid() > 0 {
                parts.push(format!("{} paid", g.paid()));
            }
            if benched_n > 0 {
                parts.push(format!("{benched_n} benched"));
            }
            forge_tui::PickerRow {
                id: g.provider.clone(),
                title: g.provider.clone(),
                subtitle: parts.join(" · "),
            }
        })
        .collect();
    (heading, rows)
}

/// Build the drill-in model list for one provider (Enter on a provider row).
pub(crate) fn models_for_provider(
    cat: &forge_mesh::ModelCatalog,
    pricing: &forge_mesh::pricing::Pricing,
    benched: &forge_types::ModelHealth,
    ctx: &std::collections::HashMap<String, u32>,
    provider: &str,
) -> (String, Vec<forge_tui::PickerRow>) {
    let rows: Vec<forge_tui::PickerRow> = cat
        .by_provider(pricing)
        .into_iter()
        .find(|g| g.provider == provider)
        .map(|g| {
            g.models
                .iter()
                .map(|m| {
                    let name = if m.name.is_empty() {
                        "(default model)".to_string()
                    } else {
                        m.name.clone()
                    };
                    let mut badges: Vec<String> = Vec::new();
                    if m.subscription {
                        badges.push("subscription".into());
                    }
                    if m.frontier {
                        badges.push("frontier".into());
                    }
                    if m.free {
                        badges.push("free".into());
                    }
                    if m.cost > f64::EPSILON {
                        badges.push(format!("paid ~${:.4}/turn", m.cost));
                    } else if m.paid {
                        badges.push("paid".into()); // metered gateway model, price unknown
                    }
                    if benched.is_benched(&m.id) {
                        badges.push("benched".into());
                    }
                    if let Some(&w) = ctx.get(&m.id) {
                        badges.push(fmt_ctx(w));
                    }
                    forge_tui::PickerRow {
                        id: m.id.clone(),
                        title: name,
                        subtitle: badges.join(" · "),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let heading = format!("⊞ {provider} — {} model(s)  ·  esc: back", rows.len());
    (heading, rows)
}

/// Open the flat ranked model pin-picker (`/model <partial>` or Ctrl+M).
/// Shows "mesh (auto)" at top, then all known models ranked by tier:
/// subscription → frontier → paid → free. Each row's subtitle encodes the tier so the
/// render loop can color-code it. An optional pre-filled `query` narrows the list.
pub(crate) async fn open_model_pin_picker(
    session: &Arc<tokio::sync::Mutex<Session>>,
    app: &mut forge_tui::App,
    query: &str,
) -> Result<()> {
    let store = open_store()?;
    let ctx = store.all_model_contexts().unwrap_or_default();
    let rows_opt: Option<Vec<forge_tui::PickerRow>> = {
        let s = session.lock().await;
        let benched = s.provider_readiness().health;
        let ceiling = s.pinned_effort();
        s.catalog().map(|cat| {
            let pricing = s.pricing();
            // Collect all models flat from all providers.
            let mut models: Vec<forge_mesh::ModelInfo> = cat
                .by_provider(pricing)
                .into_iter()
                .flat_map(|g| g.models.into_iter().filter(|m| !s.is_model_disabled(&m.id)))
                .collect();
            // Sort by tier priority: subscription first, then frontier, then paid, then free.
            // Within same tier, alphabetical by id.
            models.sort_by(|a, b| {
                tier_priority(a)
                    .cmp(&tier_priority(b))
                    .then(a.id.cmp(&b.id))
            });
            // The value rung per model, computed once over the finished list rather than per row —
            // each lookup walks the benchmark entries, so doing it inside the row loop would be
            // quadratic on a catalog this size.
            let best_rung: std::collections::HashMap<String, forge_types::EffortLevel> = models
                .iter()
                .filter_map(|m| {
                    forge_mesh::rung_cost::best_value_rung(cat, &m.id, ceiling, false)
                        .map(|level| (m.id.clone(), level))
                })
                .collect();
            let mut rows = vec![forge_tui::PickerRow {
                id: "mesh".into(),
                title: "⊞ mesh (auto-route)".into(),
                subtitle: "let forge pick the best model for each task".into(),
            }];
            for m in models {
                let display_name = if m.name.is_empty() {
                    m.id.clone()
                } else {
                    format!("{} ({})", m.name, m.provider)
                };
                let mut badges: Vec<&str> = Vec::new();
                if m.subscription {
                    badges.push("subscription");
                }
                if m.frontier {
                    badges.push("frontier");
                }
                if m.free {
                    badges.push("free");
                }
                if m.paid && !m.free {
                    badges.push("paid");
                }
                if benched.is_benched(&m.id) {
                    badges.push("benched");
                }
                let cost_str;
                let ctx_str;
                let mut sub = badges.join(" · ");
                if m.cost > 1e-9 {
                    cost_str = format!("~${:.4}/turn", m.cost);
                    if !sub.is_empty() {
                        sub.push_str(" · ");
                    }
                    sub.push_str(&cost_str);
                }
                if let Some(&w) = ctx.get(&m.id) {
                    ctx_str = fmt_ctx(w);
                    if !sub.is_empty() {
                        sub.push_str(" · ");
                    }
                    sub.push_str(&ctx_str);
                }
                // The value rung, shown before drilling in: for most models this is the whole
                // answer, and seeing it here saves opening the second step at all.
                if let Some(level) = best_rung.get(&m.id) {
                    if !sub.is_empty() {
                        sub.push_str(" · ");
                    }
                    sub.push_str(&format!(
                        "★ {} best value",
                        forge_types::effort::wire_name(*level)
                    ));
                }
                rows.push(forge_tui::PickerRow {
                    id: m.id,
                    title: display_name,
                    subtitle: sub,
                });
            }
            rows
        })
    };
    match rows_opt {
        Some(rows) if !rows.is_empty() => {
            app.picker.open_with(
                forge_tui::PickerKind::ModelPin,
                "⊕ pin model — Enter pins at best value · → choose effort · Esc cancel",
                rows,
            );
            if !query.is_empty() {
                app.picker.query = query.to_string();
                app.picker.clamp();
            }
        }
        Some(_) => {
            app.note(
                "no models discovered — set a provider key (`forge auth <provider>`) or run ollama",
            );
        }
        None => app.note("model discovery is off (mock/offline) — nothing to pick"),
    }
    Ok(())
}

/// Open step two of `/model`: the rated effort rungs of one model, best value first and marked.
///
/// Does nothing when the model has fewer than two requestable rungs — a chooser with one row would
/// just restate the pin. The caller then pins at the best value directly.
pub(crate) async fn open_model_rung_picker(
    session: &Arc<tokio::sync::Mutex<Session>>,
    app: &mut forge_tui::App,
    model_id: &str,
) -> Result<bool> {
    let choices = {
        let s = session.lock().await;
        let ceiling = s.pinned_effort();
        s.catalog()
            .map(|catalog| forge_mesh::rung_cost::rung_choices(catalog, model_id, ceiling, false))
            .unwrap_or_default()
    };
    if choices.len() < 2 {
        return Ok(false);
    }
    // Best value first: the row a user should take unless they have a reason not to.
    let mut ordered = choices.clone();
    ordered.sort_by_key(|c| (!c.best_value, c.rung));
    let best_cost = choices
        .iter()
        .find(|c| c.best_value)
        .and_then(|c| c.cost_ratio);
    let rows: Vec<forge_tui::PickerRow> = ordered
        .iter()
        .map(|c| {
            let mut sub = format!("{:.1}", c.quality);
            // Describe each alternative RELATIVE to the value pick, because "77.1" alone does not
            // tell anyone whether the extra spend is worth it — the comparison is the point.
            match (c.cost_ratio, best_cost) {
                (Some(cost), Some(best)) if !c.best_value && best > 0.0 => {
                    let best_quality = choices
                        .iter()
                        .find(|b| b.best_value)
                        .map(|b| b.quality)
                        .unwrap_or(c.quality);
                    sub.push_str(&format!(
                        "  ·  {:+.1} vs best  ·  {:.2}x cost",
                        c.quality - best_quality,
                        cost / best
                    ));
                }
                _ if c.best_value => sub.push_str("  ·  ★ best value"),
                _ => {}
            }
            forge_tui::PickerRow {
                id: format!("{model_id}@{}", forge_types::effort::wire_name(c.level)),
                title: forge_types::effort::wire_name(c.level).to_string(),
                subtitle: sub,
            }
        })
        .collect();
    app.picker.open_with(
        forge_tui::PickerKind::ModelRung,
        &format!("◎ effort for {model_id} — Enter pins · Esc back"),
        rows,
    );
    Ok(true)
}

/// Tier sort priority: lower = shown first.
fn tier_priority(m: &forge_mesh::ModelInfo) -> u8 {
    if m.subscription {
        0
    } else if m.frontier {
        1
    } else if m.paid {
        2
    } else {
        3
    } // free
}

/// Open the `/models` browser at the top-level provider list (also the Esc target from a drill-in).
pub(crate) async fn open_models_root(
    session: &Arc<tokio::sync::Mutex<Session>>,
    app: &mut forge_tui::App,
) -> Result<()> {
    let view = {
        let s = session.lock().await;
        let benched = s.provider_readiness().health;
        s.catalog()
            .map(|c| models_provider_view(c, s.pricing(), &benched))
    };
    match view {
        Some((heading, rows)) if !rows.is_empty() => {
            app.models_drilled = None;
            app.picker
                .open_with(forge_tui::PickerKind::Models, &heading, rows);
        }
        Some(_) => app.note(
            "no models discovered — set a provider key (`forge auth <provider>`) or run ollama",
        ),
        None => app.note("model discovery is off (mock/offline) — nothing to browse"),
    }
    Ok(())
}

/// Open the model picker for `/model` (bare): shows the same provider browser as `/models`,
/// but selecting a leaf model row pins it (closes the picker + shows a confirmation note).
/// Drill the `/models` browser into one provider's models.
pub(crate) async fn open_models_provider(
    session: &Arc<tokio::sync::Mutex<Session>>,
    app: &mut forge_tui::App,
    provider: &str,
) -> Result<()> {
    let store = open_store()?;
    let ctx = store.all_model_contexts().unwrap_or_default();
    let view = {
        let s = session.lock().await;
        let benched = s.provider_readiness().health;
        s.catalog()
            .map(|c| models_for_provider(c, s.pricing(), &benched, &ctx, provider))
    };
    if let Some((heading, mut rows)) = view {
        // How each model actually did for this user, from local counts (never message text).
        let report =
            crate::model_report::by_model_for_browser(store, crate::model_report::DEFAULT_DAYS)
                .await;
        for row in &mut rows {
            let line = report
                .get(&row.id)
                .and_then(crate::model_report::compact)
                .unwrap_or_else(|| format!("no calls in {}d", crate::model_report::DEFAULT_DAYS));
            row.subtitle = if row.subtitle.is_empty() {
                line
            } else {
                format!("{}  ·  {line}", row.subtitle)
            };
        }
        let heading = format!(
            "{heading}  ·  last {}d: completion, calls, failures, median latency/cost, tool errors",
            crate::model_report::DEFAULT_DAYS
        );
        app.models_drilled = Some(provider.to_string());
        app.picker
            .open_with(forge_tui::PickerKind::Models, &heading, rows);
    }
    Ok(())
}

/// Act on the picker's selected row: resume the chosen session, open the rewind actions for the
/// chosen checkpoint, apply one — then redraw the surviving transcript into scrollback. `tui` is
/// `None` only in tests (there is no real terminal there); the arms that repaint the screen skip
/// the repaint then. A "summarize from here" comes back for the loop to spawn.
pub(crate) async fn picker_accept(
    kind: forge_tui::PickerKind,
    row: &forge_tui::PickerRow,
    session: &Arc<tokio::sync::Mutex<Session>>,
    tui: Option<&mut forge_tui::Tui>,
    app: &mut forge_tui::App,
) -> Result<Option<SummarizeRequest>> {
    match kind {
        forge_tui::PickerKind::Sessions => {
            let store = open_store()?;
            // Two writers on one session otherwise: a daemon-driven session is attached to, not
            // taken over.
            if let Err(refusal) = super::super::replay::ensure_not_daemon_driven(&store, &row.id) {
                app.note(&format!("⚠ {refusal}"));
                return Ok(None);
            }
            // Resuming is the explicit "bring it back": decided by the session's own state, not
            // by which view the picker was in.
            if store.session_archived(&row.id)? {
                store
                    .unarchive_session(&row.id)
                    .context("unarchiving resumed session")?;
            }
            drop(store);
            let (items, compacted, view) = {
                let mut s = session.lock().await;
                let left_behind = s.id().to_string();
                s.reset_resumed_hooked(&row.id)
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                if left_behind != row.id {
                    let _ = open_store().map(|st| st.delete_session_if_empty(&left_behind));
                }
                (
                    s.replay_items_tail(super::REPLAY_TAIL_MESSAGES).0,
                    s.was_compacted(),
                    s.view_snapshot(),
                )
            };
            if let Some(tui) = tui {
                tui.clear_screen();
            }
            app.clear_transcript();
            app.note(&format!(
                "● resumed {}",
                row.id.chars().take(8).collect::<String>()
            ));
            app.replay_history(&items);
            // Restore the saved on-screen view (activity panel, viewer, scroll) for this session.
            if let Some(json) = view {
                app.restore_view_json(&json);
            }
            // If it was compacted, immediately offer compacted-vs-full for the model's context.
            if compacted {
                open_resume_choice_picker(app);
            }
        }
        forge_tui::PickerKind::Checkpoints => open_rewind_actions(session, app, row).await?,
        forge_tui::PickerKind::RewindAction => {
            return apply_rewind_action(row, session, tui, app).await
        }
        forge_tui::PickerKind::Tempers => {
            if let Some(mode) = forge_types::PermissionMode::from_label(&row.id) {
                let label = {
                    let mut s = session.lock().await;
                    s.set_temper(mode).label()
                };
                app.set_temper(label);
                app.note(&format!("◆ mode → {label}"));
                // Persist as the default for the next session (best-effort).
                let _ = forge_config::write_permission_mode(mode);
            }
        }
        forge_tui::PickerKind::ControlTools => super::control_menu::accept(app, row),
        forge_tui::PickerKind::Access => super::access_menu::accept(app, row),
        forge_tui::PickerKind::Turns => super::turns_menu::accept(app, row),
        forge_tui::PickerKind::Contract => super::contract_menu::accept(app, row),
        // Assay's choice is handled in the render loop (it spawns a background task), never here.
        forge_tui::PickerKind::AssayChoice => {}
        // The models browser drills/steps within the render loop; Enter never resolves here.
        forge_tui::PickerKind::Models => {}
        // The copy picker resolves in the render loop (it needs the clipboard); never here.
        forge_tui::PickerKind::CopyBlocks => {}
        // Model pin / rung pickers (bodies in `model_switch.rs`, gated by PreModelSwitch hooks).
        forge_tui::PickerKind::ModelPin => {
            super::model_switch::accept_model_pin(session, app, row).await;
        }
        forge_tui::PickerKind::ModelRung => {
            super::model_switch::accept_model_rung(session, app, row).await;
        }
        // /duel resolves in the render loop (it needs to merge a worktree branch + drop guards
        // that live only there), never here.
        forge_tui::PickerKind::Duel => {}
        forge_tui::PickerKind::ErrorReport => crate::reporting::resolve_card(app, &row.id),
        forge_tui::PickerKind::ResumeMode => {
            if row.id == "full" {
                let n = {
                    let mut s = session.lock().await;
                    s.reload_full_context()
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    s.history().len()
                };
                app.note(&format!(
                    "● reloaded the full history into context ({n} messages, uncompacted)"
                ));
            } else {
                app.note("● continuing with the compacted context");
            }
        }
    }
    Ok(None)
}
