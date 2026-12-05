//! `cc-plugins.json`: what each Claude Code plugin install wrote, so remove undoes exactly that.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::HookRecord;
use crate::cli::commands::import::safe_relative;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) version: Option<String>,
    pub(crate) source: String,
    pub(crate) skills: Vec<String>,
    pub(crate) commands: Vec<String>,
    pub(crate) agents: Vec<String>,
    pub(crate) hooks: Vec<HookRecord>,
    /// Written before the first file is; cleared once the install finished. `remove` undoes a
    /// partial install from the same lists.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) incomplete: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct Registry {
    pub(crate) plugins: BTreeMap<String, Record>,
}

fn path(config_dir: &Path) -> std::path::PathBuf {
    config_dir.join("cc-plugins.json")
}

pub(crate) fn load(config_dir: &Path) -> Result<Registry> {
    match std::fs::read_to_string(path(config_dir)) {
        Ok(text) => serde_json::from_str(&text).context("parsing cc-plugins.json"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(e) => Err(e).context("reading cc-plugins.json"),
    }
}

pub(crate) fn save(config_dir: &Path, registry: &Registry) -> Result<()> {
    std::fs::create_dir_all(config_dir)?;
    forge_config::write_atomic(
        path(config_dir),
        serde_json::to_string_pretty(registry)? + "\n",
    )
    .context("writing cc-plugins.json")
}

pub(crate) fn print_installed(config_dir: &Path) -> Result<()> {
    let registry = load(config_dir)?;
    if registry.plugins.is_empty() {
        return Ok(());
    }
    println!(
        "\ninstalled Claude Code plugins ({}):",
        registry.plugins.len()
    );
    for (name, r) in &registry.plugins {
        let v = r
            .version
            .as_deref()
            .map(|v| format!(" v{v}"))
            .unwrap_or_default();
        let partial = if r.incomplete {
            "  [incomplete install]"
        } else {
            ""
        };
        println!(
            "  {name}{v}  ←  {}  ({} skill(s), {} command(s), {} agent(s), {} hook(s)){partial}",
            r.source,
            r.skills.len(),
            r.commands.len(),
            r.agents.len(),
            r.hooks.len()
        );
    }
    Ok(())
}

fn remove_hook(rec: &HookRecord) -> Result<()> {
    let Ok(text) = std::fs::read_to_string(&rec.dst) else {
        return Ok(());
    };
    let mut doc: Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", rec.dst.display()))?;
    let Some(hooks) = doc.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    if let Some(groups) = hooks.get_mut(&rec.event).and_then(Value::as_array_mut) {
        for group in groups.iter_mut() {
            if group.get("matcher").and_then(Value::as_str) != rec.matcher.as_deref() {
                continue;
            }
            if let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                list.retain(|e| e != &rec.entry);
            }
        }
        groups.retain(|g| {
            g.get("hooks")
                .and_then(Value::as_array)
                .is_none_or(|l| !l.is_empty())
        });
        if groups.is_empty() {
            hooks.remove(&rec.event);
        }
    }
    if hooks.is_empty() {
        doc.as_object_mut().map(|o| o.remove("hooks"));
    }
    forge_config::write_atomic(&rec.dst, serde_json::to_string_pretty(&doc)? + "\n")
        .with_context(|| format!("writing {}", rec.dst.display()))
}

/// Existing entries an install with `--force` replaces. They are moved here first so a failed
/// install can put them back.
pub(crate) struct Aside {
    root: std::path::PathBuf,
    moved: Vec<(std::path::PathBuf, std::path::PathBuf)>,
}

impl Aside {
    pub(crate) fn new(config_dir: &Path, name: &str) -> Self {
        Self {
            root: config_dir
                .join(".cc-plugin-aside")
                .join(name)
                .join(forge_types::new_id()),
            moved: Vec::new(),
        }
    }

    pub(crate) fn take(&mut self, orig: std::path::PathBuf) -> Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let aside = self.root.join(self.moved.len().to_string());
        std::fs::rename(&orig, &aside)
            .with_context(|| format!("moving {} aside", orig.display()))?;
        self.moved.push((orig, aside));
        Ok(())
    }

    pub(crate) fn restore(self) -> Result<()> {
        for (orig, aside) in self.moved.iter().rev() {
            rm(orig)?;
            if let Some(parent) = orig.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(aside, orig)
                .with_context(|| format!("restoring {}", orig.display()))?;
        }
        self.discard();
        Ok(())
    }

    pub(crate) fn discard(self) {
        let _ = std::fs::remove_dir_all(&self.root);
        for ancestor in self.root.ancestors().skip(1).take(2) {
            let _ = std::fs::remove_dir(ancestor);
        }
    }
}

fn rm(path: &Path) -> Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Remove a Claude Code plugin and exactly what its install wrote. `false`: no such plugin.
pub(crate) fn remove(config_dir: &Path, name: &str) -> Result<bool> {
    let mut registry = load(config_dir)?;
    let Some(r) = registry.plugins.get(name).cloned() else {
        return Ok(false);
    };
    for skill in r
        .skills
        .iter()
        .filter(|s| safe_relative(s) && !s.contains(['/', '\\']))
    {
        rm(&config_dir.join("skills").join(skill))?;
    }
    for (dir, files) in [("commands", &r.commands), ("agents", &r.agents)] {
        let base = config_dir.join(dir);
        for rel in files.iter().filter(|f| safe_relative(f)) {
            let file = base.join(rel);
            rm(&file)?;
            let mut parent = file.parent();
            while let Some(p) = parent.filter(|p| *p != base && p.starts_with(&base)) {
                if std::fs::remove_dir(p).is_err() {
                    break;
                }
                parent = p.parent();
            }
        }
    }
    for hook in &r.hooks {
        remove_hook(hook)?;
    }
    if crate::cli::commands::marketplace::is_plain_name(name) {
        rm(&config_dir.join("cc-plugins").join(name))?;
    }
    registry.plugins.remove(name);
    save(config_dir, &registry)?;
    Ok(true)
}
