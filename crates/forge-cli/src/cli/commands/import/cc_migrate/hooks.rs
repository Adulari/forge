//! Claude Code `hooks` → Forge's Claude-Code-shaped `settings.json`, which Forge loads natively
//! (docs/features/hooks.md "Claude Code compatibility"). The entries are carried verbatim: Forge
//! translates the tool-name matchers at run time (`Bash` fires on `shell`, `Edit` on `edit_file`),
//! so the plan only reports the translation. An event or handler type Forge cannot run is listed as
//! skipped with the reason instead of being written where it would silently never fire.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{display_text, write_atomic, Ctx, Item, Kind, Payload, Status};

struct Source {
    scope: &'static str,
    file: &'static str,
    path: PathBuf,
    dst: PathBuf,
}

fn sources(ctx: &Ctx) -> Vec<Source> {
    let mut out = Vec::new();
    if ctx.user {
        out.push(Source {
            scope: "user",
            file: "settings.json",
            path: ctx.claude_home.join("settings.json"),
            dst: ctx.config_dir.join("settings.json"),
        });
    }
    if let (true, Some(project)) = (ctx.project_scope, &ctx.project) {
        for file in ["settings.json", "settings.local.json"] {
            out.push(Source {
                scope: "project",
                file,
                path: project.join(".claude").join(file),
                dst: project.join(".forge/settings.json"),
            });
        }
    }
    out
}

/// `Bash|Edit` → `shell, edit_file/apply_patch`; a regex matcher is left to Forge's own regex rule.
fn matcher_note(matcher: &str) -> String {
    if forge_config::is_regex_matcher(matcher) {
        return format!(
            "matcher `{matcher}` is a pattern: tested against Forge and Claude Code tool names"
        );
    }
    let parts: Vec<String> = matcher
        .split('|')
        .map(str::trim)
        .map(|m| match forge_config::forge_tools_from_cc(m).as_slice() {
            [] => m.to_string(),
            tools => tools.join("/"),
        })
        .collect();
    format!("matcher `{matcher}` fires on {}", parts.join(", "))
}

fn entry_summary(entry: &Value) -> String {
    let field = |k: &str| entry.get(k).and_then(Value::as_str).unwrap_or("");
    match entry.get("type").and_then(Value::as_str) {
        Some("command") => display_text(field("command"), 60),
        Some("http") => format!(
            "http {}",
            display_text(field("url").split('?').next().unwrap_or(""), 60)
        ),
        Some(kind) => format!("{kind} hook"),
        None => "hook".to_string(),
    }
}

/// Why Forge cannot run this entry, or `None` when it can.
fn unsupported(event: &str, entry: &Value) -> Option<String> {
    let probe = serde_json::json!({"hooks": {event: [{"hooks": [entry]}]}});
    if !forge_config::cc_hooks_from_settings(&probe).is_empty() {
        return None;
    }
    Some(match entry.get("type").and_then(Value::as_str) {
        Some(kind @ ("command" | "http" | "prompt" | "agent")) => {
            format!("a `{kind}` hook without its required field")
        }
        Some(kind) => format!("handler type `{kind}` is not supported by Forge"),
        None => "hook entry has no `type`".to_string(),
    })
}

fn existing(dst: &Path) -> Vec<(String, Option<String>, Value)> {
    let Ok(text) = std::fs::read_to_string(dst) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (event, groups) in doc
        .get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        for group in groups.as_array().into_iter().flatten() {
            let matcher = group
                .get("matcher")
                .and_then(Value::as_str)
                .map(str::to_string);
            for entry in group
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                out.push((event.clone(), matcher.clone(), entry.clone()));
            }
        }
    }
    out
}

pub(super) fn plan(ctx: &Ctx, items: &mut Vec<Item>) {
    for src in sources(ctx) {
        let Ok(text) = std::fs::read_to_string(&src.path) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<Value>(&text) else {
            items.push(Item::skipped(
                format!("hook:{}:{}", src.scope, src.file),
                Kind::Hook,
                src.scope,
                format!("hooks in {}", src.file),
                "the file is not valid JSON",
            ));
            continue;
        };
        let Some(hooks) = doc.get("hooks").and_then(Value::as_object) else {
            continue;
        };
        let have = existing(&src.dst);
        for (event, groups) in hooks {
            let known = forge_config::HookEvent::from_cc_name(event).is_some();
            for (g, group) in groups.as_array().into_iter().flatten().enumerate() {
                let matcher = group
                    .get("matcher")
                    .and_then(Value::as_str)
                    .filter(|m| !m.is_empty() && *m != "*")
                    .map(str::to_string);
                for (h, entry) in group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let id = format!("hook:{}:{}:{event}:{g}.{h}", src.scope, src.file);
                    let title = format!(
                        "{event}{} {}",
                        matcher
                            .as_deref()
                            .map(|m| format!(" [{m}]"))
                            .unwrap_or_default(),
                        entry_summary(entry)
                    );
                    if !known {
                        items.push(Item::skipped(
                            id,
                            Kind::Hook,
                            src.scope,
                            title,
                            format!("Forge has no `{event}` event yet (see Deferred in docs/features/hooks.md)"),
                        ));
                        continue;
                    }
                    if let Some(reason) = unsupported(event, entry) {
                        items.push(Item::skipped(id, Kind::Hook, src.scope, title, reason));
                        continue;
                    }
                    let present = have
                        .iter()
                        .any(|(e, m, v)| e == event && *m == matcher && v == entry);
                    let note = matcher.as_deref().map(matcher_note);
                    items.push(Item::new(
                        id,
                        Kind::Hook,
                        src.scope,
                        if present {
                            Status::Present
                        } else {
                            Status::New
                        },
                        title,
                        note,
                        Payload::Hook {
                            event: event.clone(),
                            matcher: matcher.clone(),
                            entry: entry.clone(),
                            dst: src.dst.clone(),
                        },
                    ));
                }
            }
        }
    }
}

/// Merge the hooks into each destination, once per file. Existing hooks are kept and an identical
/// one is never added twice; with `force` the destination's `hooks` key is replaced by exactly
/// the imported set (every other key stays).
pub(super) fn apply(ctx: &Ctx, items: &[&Item]) -> Vec<(String, anyhow::Result<&'static str>)> {
    let mut dsts: Vec<&Path> = Vec::new();
    for item in items {
        if let Payload::Hook { dst, .. } = &item.payload {
            if !dsts.contains(&dst.as_path()) {
                dsts.push(dst);
            }
        }
    }
    let mut results = Vec::new();
    for dst in dsts {
        let mine: Vec<&&Item> = items
            .iter()
            .filter(|i| matches!(&i.payload, Payload::Hook { dst: d, .. } if d == dst))
            .collect();
        let written = merge_into(dst, &mine, ctx.force);
        for item in mine {
            results.push((
                item.id.clone(),
                match &written {
                    Ok(()) => Ok("imported"),
                    Err(e) => Err(anyhow::anyhow!("{e:#}")),
                },
            ));
        }
    }
    results
}

fn merge_into(dst: &Path, items: &[&&Item], force: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    let mut doc = match std::fs::read_to_string(dst) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .with_context(|| format!("parsing {}", dst.display()))?,
        Err(_) => serde_json::json!({}),
    };
    let Some(root) = doc.as_object_mut() else {
        anyhow::bail!("{} is not a JSON object", dst.display());
    };
    if force {
        root.remove("hooks");
    }
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .with_context(|| format!("`hooks` in {} is not an object", dst.display()))?;
    for item in items {
        let Payload::Hook {
            event,
            matcher,
            entry,
            ..
        } = &item.payload
        else {
            continue;
        };
        let groups = hooks
            .entry(event.clone())
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .with_context(|| format!("`hooks.{event}` in {} is not a list", dst.display()))?;
        let slot = groups.iter_mut().find(|g| {
            g.get("matcher").and_then(Value::as_str) == matcher.as_deref()
                && g.get("hooks").is_some_and(Value::is_array)
        });
        match slot {
            Some(group) => {
                let list = group["hooks"].as_array_mut().expect("checked above");
                if !list.contains(entry) {
                    list.push(entry.clone());
                }
            }
            None => {
                let mut group = serde_json::json!({"hooks": [entry]});
                if let Some(m) = matcher {
                    group["matcher"] = Value::String(m.clone());
                }
                groups.push(group);
            }
        }
    }
    write_atomic(dst, &(serde_json::to_string_pretty(&doc)? + "\n"))
}
