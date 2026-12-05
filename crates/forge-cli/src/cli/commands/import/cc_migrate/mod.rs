//! Claude Code → Forge migration beyond commands/skills/agents: hooks, auto-memory, standing
//! instructions, permissions, the default temper, `statusLine`, and the settings Forge has no
//! counterpart for. Everything is planned first ([`build_plan`]: a list of [`Item`]s, each new,
//! already present, a conflict, handled natively, or skipped with the reason) and only then applied
//! ([`apply`]). A plan reads Claude Code's files and Forge's config and store; it writes nothing.
//! Applying writes only inside Forge's config directory, a project's `.forge/` and the store, never
//! overwrites an existing Forge entry without `force`, and never puts secret values in an item.
//!
//! The hook, memory and settings halves live in sibling modules; the daemon routes
//! (`serve_import.rs`), the TUI `/import` picker and `forge import claude` all go through here.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

mod hooks;
mod memory;
mod settings;
#[cfg(test)]
mod tests;

pub(crate) use settings::claude_home;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Hook,
    Memory,
    Instructions,
    Permissions,
    Setting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    /// Would be written by an import.
    New,
    /// Forge already has it; nothing to do.
    Present,
    /// Forge has a different value; only `force` replaces it.
    Conflict,
    /// Forge reads the Claude Code file itself, so there is nothing to copy.
    Native,
    /// Has no Forge counterpart (or cannot be carried safely); `detail` says why.
    Skipped,
}

/// What applying an item writes. Never serialized: the routes name items by id.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Payload {
    None,
    Hook {
        event: String,
        matcher: Option<String>,
        entry: serde_json::Value,
        dst: PathBuf,
    },
    Memory {
        scope: String,
        kind: &'static str,
        text: String,
        marker: String,
        replace: Option<String>,
    },
    Permissions {
        sources: Vec<serde_json::Value>,
        dst: PathBuf,
    },
    Mode {
        mode: &'static str,
        dst: PathBuf,
    },
    Statusline {
        command: String,
        dst: PathBuf,
    },
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Item {
    /// Stable for the same Claude Code files, so a scan and a later import agree.
    pub(crate) id: String,
    pub(crate) kind: Kind,
    /// `user` or `project`.
    pub(crate) scope: &'static str,
    pub(crate) status: Status,
    pub(crate) title: String,
    /// Why it is skipped or conflicting, or what it maps to. Never a secret value.
    pub(crate) detail: Option<String>,
    #[serde(skip)]
    pub(crate) payload: Payload,
}

impl Item {
    pub(super) fn new(
        id: String,
        kind: Kind,
        scope: &'static str,
        status: Status,
        title: String,
        detail: Option<String>,
        payload: Payload,
    ) -> Self {
        Self {
            id,
            kind,
            scope,
            status,
            title,
            detail,
            payload,
        }
    }

    pub(super) fn skipped(
        id: String,
        kind: Kind,
        scope: &'static str,
        title: String,
        reason: impl Into<String>,
    ) -> Self {
        Self::new(
            id,
            kind,
            scope,
            Status::Skipped,
            title,
            Some(reason.into()),
            Payload::None,
        )
    }

    /// Whether an import run with `force` would write it.
    pub(crate) fn importable(&self, force: bool) -> bool {
        matches!(self.status, Status::New) || (force && matches!(self.status, Status::Conflict))
    }
}

/// Where to read from and write to; every path explicit so tests never touch the real home.
pub(crate) struct Ctx<'a> {
    pub(crate) claude_home: PathBuf,
    /// Forge's user config directory (`config.toml`, `settings.json`).
    pub(crate) config_dir: PathBuf,
    /// The project being worked in; `<project>/.claude` is read and `<project>/.forge` written.
    pub(crate) project: Option<PathBuf>,
    /// Plan the user-level files (and every Claude Code project's memory).
    pub(crate) user: bool,
    /// Plan the project-level files.
    pub(crate) project_scope: bool,
    pub(crate) store: Option<&'a forge_store::Store>,
    pub(crate) force: bool,
}

impl<'a> Ctx<'a> {
    /// Both scopes against this machine's real Claude Code home and Forge config directory, for
    /// the surfaces (terminal picker, daemon) that show everything at once.
    pub(crate) fn live(
        store: Option<&'a forge_store::Store>,
        project: Option<PathBuf>,
        force: bool,
    ) -> Option<Self> {
        let home = forge_config::home_dir();
        Some(Self {
            claude_home: settings::claude_home()?,
            config_dir: forge_config::config_dir()?,
            project_scope: project.is_some() && project != home,
            project,
            user: true,
            store,
            force,
        })
    }
}

impl Status {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Present => "present",
            Self::Conflict => "differs",
            Self::Native => "native",
            Self::Skipped => "skipped",
        }
    }
}

pub(crate) fn build_plan(ctx: &Ctx) -> Vec<Item> {
    let mut items = Vec::new();
    hooks::plan(ctx, &mut items);
    memory::plan(ctx, &mut items);
    settings::plan(ctx, &mut items);
    items
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Outcome {
    pub(crate) id: String,
    /// `imported`, `present`, `skipped` or `failed`.
    pub(crate) result: &'static str,
    pub(crate) error: Option<String>,
}

/// Apply the importable items of `plan` (all of them, or only those in `only`).
pub(crate) fn apply(ctx: &Ctx, plan: &[Item], only: Option<&HashSet<String>>) -> Vec<Outcome> {
    let chosen: Vec<&Item> = plan
        .iter()
        .filter(|i| only.is_none_or(|ids| ids.contains(&i.id)))
        .collect();
    let mut out: Vec<Outcome> = Vec::new();
    let mut hook_items: Vec<&Item> = Vec::new();
    for item in chosen {
        if matches!(item.payload, Payload::Hook { .. })
            && (item.importable(ctx.force) || (ctx.force && item.status == Status::Present))
        {
            hook_items.push(item);
            continue;
        }
        let result = if !item.importable(ctx.force) {
            Ok(if item.status == Status::Skipped {
                "skipped"
            } else {
                "present"
            })
        } else {
            apply_one(ctx, &item.payload)
        };
        out.push(outcome(&item.id, result));
    }
    for (id, result) in hooks::apply(ctx, &hook_items) {
        out.push(outcome(&id, result));
    }
    out
}

fn outcome(id: &str, result: anyhow::Result<&'static str>) -> Outcome {
    match result {
        Ok(result) => Outcome {
            id: id.to_string(),
            result,
            error: None,
        },
        Err(e) => Outcome {
            id: id.to_string(),
            result: "failed",
            error: Some(format!("{e:#}")),
        },
    }
}

fn apply_one(ctx: &Ctx, payload: &Payload) -> anyhow::Result<&'static str> {
    match payload {
        Payload::Memory { .. } => memory::apply(ctx, payload),
        _ => settings::apply(payload),
    }
}

/// `forge import claude` output: one line per item grouped by status, with the reason for
/// everything not imported.
pub(crate) fn render(plan: &[Item], applied: Option<&[Outcome]>, hooks_opt_in: bool) -> String {
    let mut lines = Vec::new();
    for item in plan {
        let result = applied.and_then(|a| a.iter().find(|o| o.id == item.id));
        let mark = match (item.status, result.map(|o| o.result)) {
            (_, Some("imported")) => "✓ imported",
            (_, Some("failed")) => "✗ failed",
            (Status::New, _) if applied.is_some() => "• not imported",
            (Status::New, _) => "+ would import",
            (Status::Present, _) => "= already present",
            (Status::Conflict, _) => "! differs (--force replaces)",
            (Status::Native, _) => "= read natively",
            (Status::Skipped, _) => "- skipped",
        };
        let mut line = format!("  {mark}: {}", item.title);
        if let Some(error) = result.and_then(|o| o.error.as_ref()) {
            line.push_str(&format!(" ({error})"));
        } else if let Some(detail) = &item.detail {
            line.push_str(&format!(" ({detail})"));
        }
        if hooks_opt_in && item.kind == Kind::Hook && item.status == Status::New {
            line.push_str(" [needs --hooks]");
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return "  nothing found to import from Claude Code settings, hooks or memory".to_string();
    }
    lines.join("\n")
}

pub(super) fn write_atomic(path: &Path, text: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let tmp = path.with_extension("import-tmp");
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

pub(super) fn redact(text: &str) -> String {
    static REDACTOR: std::sync::OnceLock<forge_core::redact::Redactor> = std::sync::OnceLock::new();
    REDACTOR
        .get_or_init(forge_core::redact::Redactor::from_environment)
        .redact(text)
        .into_owned()
}

/// A command or value for display: secrets masked, one line, bounded.
pub(super) fn display_text(text: &str, max: usize) -> String {
    let masked = redact(text);
    let one_line = masked.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let cut: String = one_line.chars().take(max).collect();
        format!("{cut}…")
    }
}
