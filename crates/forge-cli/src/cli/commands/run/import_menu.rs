//! The TUI side of `/import`: scans in the background when the picker opens and performs the
//! imports it asks for. The picker itself is pure (`forge_tui::import_menu`); every read of the
//! machine and every write to the store happens here, off the render loop.

use anyhow::Result;
use forge_tui::import_menu::{ImportAction, ImportRow};
use forge_tui::{App, KeyKind};
use tokio::sync::mpsc;

use crate::cli::commands::continue_claude::{continue_claude_session, Continued};
use crate::cli::commands::import::cc_migrate::{self, Ctx, Status};
use crate::cli::commands::import_sessions::{self, Agent, Selection};

enum Msg {
    Scanned(Result<Vec<ImportRow>, String>),
    Imported(Result<(usize, usize, usize), String>),
    ConfigImported(Result<(usize, usize), String>),
    Continued(Result<ContinueDone, String>),
}

/// A Claude Code conversation made ready in Forge: the session to switch into and what was done.
pub(crate) struct ContinueDone {
    session_id: String,
    note: String,
}

pub(crate) struct ImportMenuDriver {
    tx: mpsc::UnboundedSender<Msg>,
    rx: mpsc::UnboundedReceiver<Msg>,
    switch: Option<ContinueDone>,
}

fn rows(found: Vec<import_sessions::Candidate>) -> Vec<ImportRow> {
    found
        .into_iter()
        .map(|c| ImportRow {
            agent: c.agent.label().to_string(),
            id: c.id,
            title: c.title,
            cwd: c.cwd,
            cwd_exists: c.cwd_exists,
            modified: c.modified,
            imported: c.imported_session_id.is_some(),
            linked: c.linked_session_id.is_some(),
            note: None,
            state: None,
        })
        .collect()
}

/// Hooks, memories, permission rules and settings Claude Code has on this machine, as picker rows;
/// only the ones that would be written are selectable.
fn config_rows(store: &forge_store::Store) -> Vec<ImportRow> {
    let project = std::env::current_dir().ok();
    let Some(ctx) = Ctx::live(Some(store), project, false) else {
        return Vec::new();
    };
    cc_migrate::build_plan(&ctx)
        .into_iter()
        .map(|item| ImportRow {
            agent: forge_tui::import_menu::CONFIG_AGENT.to_string(),
            title: format!("{:?}: {}", item.kind, item.title).to_lowercase(),
            id: item.id,
            cwd: None,
            cwd_exists: true,
            modified: 0,
            imported: item.status != Status::New,
            linked: false,
            note: item.detail,
            state: Some(item.status.label().to_string()),
        })
        .collect()
}

/// What the chat says once `/continue-claude` has made a session ready: what was done, and the
/// warning `forge switch` would have printed when the hop was not a clean one.
fn continue_note(c: &Continued) -> String {
    if let (true, Some(warning)) = (c.diverged, &c.warning) {
        return warning.clone();
    }
    let note = if c.imported {
        "imported from Claude Code".to_string()
    } else if c.appended == 0 {
        "already up to date with Claude Code".to_string()
    } else {
        format!("synced {} new turns from Claude Code", c.appended)
    };
    match &c.warning {
        Some(w) => format!("{note} (warning: {w})"),
        None => note,
    }
}

/// The folder a conversation with no folder of its own opens in: where this chat was started.
pub(crate) fn fallback_dir() -> String {
    std::env::current_dir()
        .ok()
        .or_else(forge_config::home_dir)
        .map_or_else(|| "/".into(), |d| d.display().to_string())
}

/// `/continue-claude [query]`: open the Claude Code session picker, filtered by `query`.
pub(crate) fn cont_claude(app: &mut forge_tui::App, query: String) {
    app.import_menu.open_claude(fallback_dir());
    app.import_menu.query = query;
}

impl ImportMenuDriver {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx,
            rx,
            switch: None,
        }
    }

    fn spawn_scan(&self) {
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let found = crate::open_store()
                .map(|store| {
                    let mut all = rows(import_sessions::scan(Some(&store)));
                    all.extend(config_rows(&store));
                    all
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Scanned(found));
        });
    }

    /// Apply the chosen settings rows off the render loop.
    fn spawn_config_import(&self, ids: std::collections::HashSet<String>) {
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let done = crate::open_store()
                .map_err(|e| format!("{e:#}"))
                .and_then(|store| {
                    let ctx = Ctx::live(Some(&store), std::env::current_dir().ok(), false)
                        .ok_or_else(|| "no home or config directory".to_string())?;
                    let plan = cc_migrate::build_plan(&ctx);
                    let out = cc_migrate::apply(&ctx, &plan, Some(&ids));
                    let failed = out.iter().filter(|o| o.result == "failed").count();
                    let imported = out.iter().filter(|o| o.result == "imported").count();
                    Ok((imported, failed))
                });
            let _ = tx.send(Msg::ConfigImported(done));
        });
    }

    /// Import or sync one Claude Code conversation off the render loop.
    pub(crate) fn spawn_continue(&self, cc_id: String, fallback: String) {
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let done = crate::open_store()
                .map_err(|e| format!("{e:#}"))
                .and_then(|store| {
                    continue_claude_session(
                        &store,
                        &cc_id,
                        Some(std::path::Path::new(&fallback)),
                        &import_sessions::default_mode(),
                    )
                    .map_err(|e| format!("{e:#}"))
                })
                .map(|c| ContinueDone {
                    note: continue_note(&c),
                    session_id: c.session_id,
                });
            let _ = tx.send(Msg::Continued(done));
        });
    }

    /// Start a scan when the picker just opened and apply finished work. True when the screen
    /// needs a redraw.
    pub(crate) fn tick(&mut self, app: &mut App) -> bool {
        if !app.import_menu.open {
            while self.rx.try_recv().is_ok() {}
            return false;
        }
        if app.import_menu.take_rescan() {
            self.spawn_scan();
        }
        let mut dirty = false;
        while let Ok(msg) = self.rx.try_recv() {
            dirty = true;
            match msg {
                Msg::Scanned(result) => app.import_menu.apply_scan(result),
                Msg::Imported(Ok((imported, skipped, failed))) => {
                    app.import_menu.finish_import(imported, skipped, failed)
                }
                Msg::Imported(Err(error)) => app.import_menu.fail_import(error),
                Msg::ConfigImported(Ok((imported, failed))) => {
                    app.import_menu.finish_config(imported, failed)
                }
                Msg::ConfigImported(Err(error)) => app.import_menu.fail_import(error),
                Msg::Continued(Ok(done)) => {
                    app.import_menu.finish_continue();
                    self.switch = Some(done);
                }
                Msg::Continued(Err(error)) => app.import_menu.fail_import(error),
            }
        }
        if app.import_menu.importing
            || matches!(app.import_menu.load, forge_tui::import_menu::Load::Scanning)
        {
            app.import_menu.tick = app.import_menu.tick.wrapping_add(1);
            dirty = true;
        }
        dirty
    }

    /// The session `/continue-claude` finished preparing, once; see [`switch_in_place`].
    pub(crate) fn take_switch(&mut self) -> Option<ContinueDone> {
        self.switch.take()
    }

    pub(crate) fn key(&mut self, app: &mut App, key: KeyKind) {
        let action = app.import_menu.key(key);
        if let ImportAction::Continue(cc_id) = &action {
            self.spawn_continue(cc_id.clone(), app.import_menu.fallback.clone());
        }
        if let ImportAction::Import(picks) = action {
            let (config, picks): (Vec<_>, Vec<_>) = picks
                .into_iter()
                .partition(|(agent, _)| agent == forge_tui::import_menu::CONFIG_AGENT);
            if !config.is_empty() {
                let ids = config.into_iter().map(|(_, id)| id).collect();
                self.spawn_config_import(ids);
            }
            if picks.is_empty() {
                return;
            }
            let picks: Vec<Selection> = picks
                .into_iter()
                .filter_map(|(agent, id)| {
                    let agent = match agent.as_str() {
                        "claude" => Agent::Claude,
                        "codex" => Agent::Codex,
                        _ => return None,
                    };
                    Some(Selection { agent, id })
                })
                .collect();
            let fallback = std::path::PathBuf::from(&app.import_menu.fallback);
            let tx = self.tx.clone();
            tokio::task::spawn_blocking(move || {
                let done = crate::open_store()
                    .map_err(|e| format!("{e:#}"))
                    .map(|store| {
                        import_sessions::import_selected(
                            &store,
                            &picks,
                            Some(&fallback),
                            &import_sessions::default_mode(),
                        )
                    })
                    .map(|results| {
                        let failed = results.iter().filter(|r| r.error.is_some()).count();
                        let skipped = results.iter().filter(|r| r.skipped).count();
                        (results.len() - failed - skipped, skipped, failed)
                    });
                let _ = tx.send(Msg::Imported(done));
            });
        }
    }
}

/// Switch the running chat into the session a continue just prepared, through the same path
/// `/resume` and `/fork` use, then say what happened.
pub(crate) async fn switch_in_place(
    done: ContinueDone,
    session: &std::sync::Arc<tokio::sync::Mutex<forge_core::Session>>,
    tui: &mut forge_tui::Tui,
    app: &mut App,
) {
    let row = forge_tui::PickerRow {
        id: done.session_id.clone(),
        title: String::new(),
        subtitle: String::new(),
    };
    match super::pickers::picker_accept(
        forge_tui::PickerKind::Sessions,
        &row,
        session,
        Some(tui),
        app,
    )
    .await
    {
        Ok(_) => app.note(&format!("● {}", done.note)),
        Err(error) => app.note(&format!("⚠ {error:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn continued(
        imported: bool,
        appended: usize,
        warning: Option<&str>,
        diverged: bool,
    ) -> Continued {
        Continued {
            session_id: "s".into(),
            imported,
            appended,
            warning: warning.map(String::from),
            diverged,
        }
    }

    #[test]
    fn the_continue_note_carries_the_hop_warning_through() {
        assert_eq!(
            continue_note(&continued(false, 2, None, false)),
            "synced 2 new turns from Claude Code"
        );
        assert_eq!(
            continue_note(&continued(true, 0, Some("Claude Code rewound this session; imported it as a new Forge session"), false)),
            "imported from Claude Code (warning: Claude Code rewound this session; imported it as a new Forge session)"
        );
        assert_eq!(
            continue_note(&continued(
                true,
                0,
                Some("both sides had new turns; opened a new Forge session"),
                true
            )),
            "both sides had new turns; opened a new Forge session"
        );
    }
}
