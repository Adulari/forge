//! Claude Code auto-memory (`<claude home>/projects/<slug>/memory/*.md`, each with `name`,
//! `description` and `type` front matter) → Forge's typed per-project memory in the store.
//!
//! The Claude Code `user` and `feedback` types are things about the person and how they want to
//! work (`preference`), `project` notes are `fact`s and `reference` stays `reference`. A memory is
//! keyed by its project's path, exactly as `forge memory` and the turn-start recall do, and each
//! imported row records `import:claude:<project dir>/<file>` as its source, so a re-run finds it
//! again instead of adding it twice.

use std::path::{Path, PathBuf};

use anyhow::Context;

use super::{display_text, Ctx, Item, Kind, Payload, Status};
use crate::cli::commands::switch::cc_fs;

/// Longest memory text carried over; the store injects memories into prompts, so a whole notes
/// file does not belong in one.
const MAX_CHARS: usize = 1500;

struct Parsed {
    name: String,
    description: String,
    kind: Option<&'static str>,
    raw_type: String,
    body: String,
}

fn parse(stem: &str, text: &str) -> Parsed {
    let mut name = String::new();
    let mut description = String::new();
    let mut raw_type = String::new();
    let mut body = text;
    if let Some(rest) = text.strip_prefix("---") {
        if let Some((front, after)) = rest.split_once("\n---") {
            for line in front.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim().trim_matches(['"', '\'']).to_string();
                match key.trim() {
                    "name" => name = value,
                    "description" => description = value,
                    "type" => raw_type = value.to_lowercase(),
                    _ => {}
                }
            }
            body = after.trim_start_matches(['-', '\n', '\r']);
        }
    }
    let kind = match raw_type.as_str() {
        "user" | "feedback" => Some("preference"),
        "project" => Some("fact"),
        "reference" => Some("reference"),
        _ => None,
    };
    Parsed {
        name: if name.is_empty() {
            stem.to_string()
        } else {
            name
        },
        description,
        kind,
        raw_type,
        body: body.trim().to_string(),
    }
}

fn compose(p: &Parsed) -> (String, bool) {
    let mut text = match (p.description.is_empty(), p.body.is_empty()) {
        (true, _) => format!("{}: {}", p.name, p.body),
        (false, true) => format!("{}: {}", p.name, p.description),
        (false, false) => format!("{}: {}\n{}", p.name, p.description, p.body),
    };
    let cut = text.chars().count() > MAX_CHARS;
    if cut {
        text = text.chars().take(MAX_CHARS).collect();
    }
    (super::redact(&text), cut)
}

/// The folder a Claude Code project directory belongs to: the current project when its slug
/// matches, else the `cwd` recorded in one of the directory's session transcripts.
fn project_path(ctx: &Ctx, projects: &Path, dir: &Path) -> Option<PathBuf> {
    if let Some(cwd) = &ctx.project {
        if cc_fs::project_dir(projects, &cwd.display().to_string())
            .ok()
            .as_deref()
            == Some(dir)
        {
            return Some(cwd.clone());
        }
    }
    let mut transcripts: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    transcripts.sort();
    for path in transcripts.into_iter().take(5) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines().take(60) {
            if let Some(cwd) = serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|v| v.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from))
            {
                return Some(cwd);
            }
        }
    }
    None
}

pub(super) fn plan(ctx: &Ctx, items: &mut Vec<Item>) {
    let projects = ctx.claude_home.join("projects");
    let Ok(read) = std::fs::read_dir(&projects) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("memory").is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        let slug = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path = project_path(ctx, &projects, &dir);
        let is_current = path.is_some() && path == ctx.project;
        if !(ctx.user || (ctx.project_scope && is_current)) {
            continue;
        }
        let scope: &'static str = if is_current { "project" } else { "user" };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("memory"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "md"))
            .filter(|p| p.file_name().is_some_and(|n| n != "MEMORY.md"))
            .collect();
        files.sort();
        if files.is_empty() {
            continue;
        }
        let Some(path) = path.filter(|p| p.is_dir()) else {
            items.push(Item::skipped(
                format!("memory:{slug}"),
                Kind::Memory,
                scope,
                format!("{} memory file(s) in project {slug}", files.len()),
                "this project's folder is not on this machine (or no transcript records it), so there is nowhere to attach them",
            ));
            continue;
        };
        let Some(store) = ctx.store else {
            items.push(Item::skipped(
                format!("memory:{slug}"),
                Kind::Memory,
                scope,
                format!("{} memory file(s) for {}", files.len(), path.display()),
                "the Forge store is not available",
            ));
            continue;
        };
        let forge_scope = path.display().to_string();
        let have = store.list_memories(&forge_scope).unwrap_or_default();
        for file in files {
            let stem = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let id = format!("memory:{slug}/{stem}");
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let parsed = parse(&stem, &text);
            let title = format!("memory `{}` for {}", parsed.name, path.display());
            if parsed.description.is_empty() && parsed.body.is_empty() {
                items.push(Item::skipped(
                    id,
                    Kind::Memory,
                    scope,
                    title,
                    "the file is empty",
                ));
                continue;
            }
            let kind = parsed.kind.unwrap_or("fact");
            let (text, cut) = compose(&parsed);
            let marker = format!("import:claude:{slug}/{stem}.md");
            let mut notes = vec![if parsed.kind.is_some() {
                format!("type {} → {kind}", parsed.raw_type)
            } else if parsed.raw_type.is_empty() {
                "no type → fact".to_string()
            } else {
                format!(
                    "unknown type `{}` → fact",
                    display_text(&parsed.raw_type, 20)
                )
            }];
            if cut {
                notes.push(format!("cut to {MAX_CHARS} characters"));
            }
            let existing = have.iter().find(|m| m.source_session == marker);
            let (status, replace) = match existing {
                Some(m) if m.text == text && m.kind == kind => (Status::Present, None),
                Some(m) => {
                    notes.push("changed in Claude Code since it was imported".to_string());
                    (Status::Conflict, Some(m.id.clone()))
                }
                None if store
                    .find_duplicate_memory(&forge_scope, &text)
                    .ok()
                    .flatten()
                    .is_some() =>
                {
                    notes.push("the same fact is already remembered".to_string());
                    (Status::Present, None)
                }
                None => (Status::New, None),
            };
            items.push(Item::new(
                id,
                Kind::Memory,
                scope,
                status,
                title,
                Some(notes.join("; ")),
                Payload::Memory {
                    scope: forge_scope.clone(),
                    kind,
                    text,
                    marker,
                    replace,
                },
            ));
        }
    }
}

pub(super) fn apply(ctx: &Ctx, payload: &Payload) -> anyhow::Result<&'static str> {
    let Payload::Memory {
        scope,
        kind,
        text,
        marker,
        replace,
    } = payload
    else {
        anyhow::bail!("not a memory item");
    };
    let store = ctx.store.context("the Forge store is not available")?;
    if let Some(id) = replace {
        store.delete_memory(id)?;
    }
    store.add_memory_outcome(scope, kind, text, marker)?;
    Ok("imported")
}
