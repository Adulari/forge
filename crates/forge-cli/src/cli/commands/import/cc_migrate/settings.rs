//! The rest of Claude Code's configuration: standing instructions (already read natively),
//! `permissions` rules and `defaultMode`, `statusLine`, and the keys Forge has no counterpart for
//! (`model`, `env`, everything else), each reported with its reason.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::Value;

use super::{display_text, write_atomic, Ctx, Item, Kind, Payload, Status};
use crate::cli::commands::import::claude::{
    existing_rule_keys, parse_cc_permission, transfer_permissions, wanted_rules,
};
use crate::cli::commands::import::claude_statusline::{
    cc_statusline_command, write_statusline_command,
};

/// `$CLAUDE_CONFIG_DIR`, else `~/.claude`: the same place the `claude` binary reads.
pub(crate) fn claude_home() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(forge_config::claude_dir)
}

/// Keys this importer maps or reports individually; anything else is listed once, by name.
const HANDLED: &[&str] = &["hooks", "permissions", "statusLine", "model", "env"];

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub(super) fn plan(ctx: &Ctx, items: &mut Vec<Item>) {
    if ctx.user {
        instructions(
            items,
            "user",
            &ctx.claude_home.join("CLAUDE.md"),
            "~/.claude/CLAUDE.md",
        );
        let user_settings = ctx.claude_home.join("settings.json");
        if let Some(doc) = read_json(&user_settings) {
            scope_settings(
                items,
                "user",
                std::slice::from_ref(&doc),
                &ctx.config_dir.join("config.toml"),
            );
            default_mode(items, &doc, &ctx.config_dir.join("config.toml"));
        }
    }
    if let (true, Some(project)) = (ctx.project_scope, &ctx.project) {
        for name in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
            instructions(items, "project", &project.join(name), name);
        }
        let docs: Vec<Value> = ["settings.json", "settings.local.json"]
            .iter()
            .filter_map(|f| read_json(&project.join(".claude").join(f)))
            .collect();
        if !docs.is_empty() {
            scope_settings(items, "project", &docs, &project.join(".forge/config.toml"));
            if docs
                .iter()
                .any(|d| d.pointer("/permissions/defaultMode").is_some())
            {
                items.push(Item::skipped(
                    "setting:project:defaultMode".into(),
                    Kind::Setting,
                    "project",
                    "permissions.defaultMode in the project settings".into(),
                    "a repository's files do not get to choose Forge's temper; set it in your own config or with /mode",
                ));
            }
        }
    }
}

fn instructions(items: &mut Vec<Item>, scope: &'static str, path: &Path, label: &str) {
    if !path.is_file() {
        return;
    }
    items.push(Item::new(
        format!("instructions:{scope}:{label}"),
        Kind::Instructions,
        scope,
        Status::Native,
        label.to_string(),
        Some("Forge loads it on every turn, @imports included; nothing is copied (docs/features/instruction-files.md)".into()),
        Payload::None,
    ));
}

fn scope_settings(items: &mut Vec<Item>, scope: &'static str, docs: &[Value], cfg: &Path) {
    let wanted = wanted_rules(docs);
    if !wanted.is_empty() {
        let have = existing_rule_keys(&std::fs::read_to_string(cfg).unwrap_or_default());
        let fresh = wanted.iter().filter(|k| !have.contains(*k)).count();
        let rules: Vec<String> = docs
            .iter()
            .flat_map(|d| {
                ["deny", "ask", "allow"].into_iter().flat_map(move |kind| {
                    d.pointer(&format!("/permissions/{kind}"))
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(|r| parse_cc_permission(r).0)
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let tools: std::collections::BTreeSet<String> = rules
            .iter()
            .flat_map(|t| match forge_config::forge_tools_from_cc(t).as_slice() {
                [] => vec![t.clone()],
                mapped => mapped.iter().map(|m| (*m).to_string()).collect(),
            })
            .collect();
        items.push(Item::new(
            format!("permissions:{scope}"),
            Kind::Permissions,
            scope,
            if fresh == 0 {
                Status::Present
            } else {
                Status::New
            },
            format!("{} permission rule(s), {fresh} new", wanted.len()),
            Some(format!(
                "allow/ask/deny rules for {}",
                tools.into_iter().collect::<Vec<_>>().join(", ")
            )),
            Payload::Permissions {
                sources: docs.to_vec(),
                dst: cfg.to_path_buf(),
            },
        ));
    }
    if let Some(command) = cc_statusline_command(docs) {
        let configured = std::fs::read_to_string(cfg)
            .ok()
            .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
            .is_some_and(|t| t.contains_key("statusline"));
        items.push(Item::new(
            format!("setting:{scope}:statusLine"),
            Kind::Setting,
            scope,
            if configured {
                Status::Present
            } else {
                Status::New
            },
            format!("statusLine command {}", display_text(&command, 50)),
            Some(if configured {
                "Forge already has a [statusline] table; it is left as is".into()
            } else {
                "becomes [statusline] command".into()
            }),
            Payload::Statusline {
                command,
                dst: cfg.to_path_buf(),
            },
        ));
    }
    if let Some(model) = docs
        .iter()
        .rev()
        .find_map(|d| d.get("model").and_then(Value::as_str))
    {
        items.push(Item::skipped(
            format!("setting:{scope}:model"),
            Kind::Setting,
            scope,
            format!("model {}", display_text(model, 40)),
            "Forge routes each task to a model by tier; pin one with /model or [mesh.models] if you want it fixed",
        ));
    }
    let mut env_names: Vec<&str> = docs
        .iter()
        .filter_map(|d| d.get("env").and_then(Value::as_object))
        .flat_map(|e| e.keys().map(String::as_str))
        .collect();
    env_names.sort_unstable();
    env_names.dedup();
    if !env_names.is_empty() {
        items.push(Item::skipped(
            format!("setting:{scope}:env"),
            Kind::Setting,
            scope,
            format!("env: {}", display_text(&env_names.join(", "), 80)),
            "Forge has no persistent environment setting, and values are never copied; export them in your shell profile",
        ));
    }
    let mut other: Vec<&str> = docs
        .iter()
        .filter_map(Value::as_object)
        .flat_map(|o| o.keys().map(String::as_str))
        .filter(|k| !HANDLED.contains(k))
        .collect();
    other.sort_unstable();
    other.dedup();
    if !other.is_empty() {
        items.push(Item::skipped(
            format!("setting:{scope}:other"),
            Kind::Setting,
            scope,
            format!("other settings: {}", display_text(&other.join(", "), 80)),
            "no Forge counterpart",
        ));
    }
}

fn default_mode(items: &mut Vec<Item>, doc: &Value, cfg: &Path) {
    let Some(mode) = doc
        .pointer("/permissions/defaultMode")
        .and_then(Value::as_str)
    else {
        return;
    };
    let title = format!("permissions.defaultMode {mode}");
    let id = "setting:user:defaultMode".to_string();
    let mapped = match mode {
        "default" => "default",
        "acceptEdits" => "accept-edits",
        "plan" => "plan",
        "auto" => "auto",
        "bypassPermissions" => {
            items.push(Item::skipped(
                id,
                Kind::Setting,
                "user",
                title,
                "Forge's Full temper turns every permission guard off; set permission_mode = \"bypass\" yourself if you mean it",
            ));
            return;
        }
        other => {
            items.push(Item::skipped(
                id,
                Kind::Setting,
                "user",
                title,
                format!("no Forge temper matches `{}`", display_text(other, 30)),
            ));
            return;
        }
    };
    let current = std::fs::read_to_string(cfg)
        .ok()
        .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
        .and_then(|t| {
            t.get("permission_mode")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
    let (status, detail) = match current.as_deref() {
        Some(c) if c == mapped => (
            Status::Present,
            format!("permission_mode is already {mapped}"),
        ),
        Some(c) => (
            Status::Conflict,
            format!("permission_mode is {c}; Claude Code's mode maps to {mapped}"),
        ),
        None => (Status::New, format!("becomes permission_mode = {mapped}")),
    };
    items.push(Item::new(
        id,
        Kind::Setting,
        "user",
        status,
        title,
        Some(detail),
        Payload::Mode {
            mode: mapped,
            dst: cfg.to_path_buf(),
        },
    ));
}

pub(super) fn apply(payload: &Payload) -> anyhow::Result<&'static str> {
    match payload {
        Payload::Permissions { sources, dst } => {
            let report = transfer_permissions(sources, dst)?;
            Ok(if report.written > 0 {
                "imported"
            } else {
                "present"
            })
        }
        Payload::Statusline { command, dst } => {
            use crate::cli::commands::import::claude_statusline::Outcome;
            Ok(match write_statusline_command(command, dst)? {
                Outcome::Written => "imported",
                Outcome::KeptExisting => "present",
            })
        }
        Payload::Mode { mode, dst } => {
            let existing = std::fs::read_to_string(dst).unwrap_or_default();
            let body = forge_config::set_top_level_permission_mode(&existing, mode);
            write_atomic(dst, &body).context("writing the default temper")?;
            Ok("imported")
        }
        _ => anyhow::bail!("nothing to write for this item"),
    }
}
