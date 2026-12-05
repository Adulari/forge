//! Claude Code plugins for `forge plugin install|list|remove`. A plugin is a directory with
//! `.claude-plugin/plugin.json` and optional `skills/`, `commands/`, `agents/`, `hooks/hooks.json`
//! and `.mcp.json`. Skills, commands and agents go through the same copy code as `forge import
//! claude`; hooks go through the `cc_migrate` hook planner and are written only with `--hooks`;
//! MCP servers are listed with the `forge mcp add` command and never added. Every install is
//! recorded in `cc-plugins.json` so `remove` undoes exactly what the install wrote.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::import::cc_migrate::{self, Kind, Status};
use super::import::{copy_catalog_assets, copy_dir, count_copy_md_files, safe_relative};

mod record;
#[cfg(test)]
mod tests;

pub(crate) use record::{print_installed, remove};

const MANIFEST: &str = ".claude-plugin/plugin.json";
const ROOT_VAR: &str = "${CLAUDE_PLUGIN_ROOT}";

pub(crate) struct Plugin {
    pub(crate) name: String,
    pub(crate) version: Option<String>,
    root: PathBuf,
    skills: Vec<PathBuf>,
    commands: Vec<PathBuf>,
    agents: Vec<PathBuf>,
    hooks: serde_json::Map<String, Value>,
    pub(crate) mcp: Vec<(String, Value)>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct HookRecord {
    pub(crate) event: String,
    pub(crate) matcher: Option<String>,
    pub(crate) entry: Value,
    pub(crate) dst: PathBuf,
}

/// A manifest path is untrusted: relative, no `..`, and (once it exists) inside the plugin root.
fn component_path(root: &Path, raw: &str) -> Result<PathBuf> {
    let rel = Path::new(raw);
    if rel.as_os_str().is_empty()
        || !rel
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        bail!("plugin manifest path '{raw}' must be relative with no '..' components");
    }
    let path = root.join(rel);
    if let (Ok(real), Ok(base)) = (path.canonicalize(), root.canonicalize()) {
        if !real.starts_with(&base) {
            bail!("plugin manifest path '{raw}' resolves outside the plugin");
        }
    }
    Ok(path)
}

fn manifest_paths(root: &Path, manifest: &Value, key: &str, default: &str) -> Result<Vec<PathBuf>> {
    let mut out = vec![component_path(root, default)?];
    let custom: Vec<&str> = match manifest.get(key) {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    for raw in custom {
        out.push(component_path(root, raw)?);
    }
    out.retain(|p| p.is_dir());
    Ok(out)
}

fn json_of(root: &Path, manifest: &Value, key: &str, default: &str) -> Result<Vec<Value>> {
    let mut docs = Vec::new();
    let mut files = vec![component_path(root, default)?];
    match manifest.get(key) {
        Some(Value::String(s)) => files.push(component_path(root, s)?),
        Some(Value::Array(a)) => {
            for s in a.iter().filter_map(Value::as_str) {
                files.push(component_path(root, s)?);
            }
        }
        Some(inline @ Value::Object(_)) => docs.push(inline.clone()),
        _ => {}
    }
    for file in files.into_iter().filter(|f| f.is_file()) {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        docs.push(
            serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?,
        );
    }
    Ok(docs)
}

impl Plugin {
    pub(crate) fn load(root: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(root.join(MANIFEST))
            .with_context(|| format!("reading {MANIFEST} in {}", root.display()))?;
        let manifest: Value = serde_json::from_str(&text).context("parsing plugin.json")?;
        let name = manifest
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !super::marketplace::is_plain_name(&name) {
            bail!("plugin.json needs a plain `name` (no path separators), got '{name}'");
        }
        let mut hooks = serde_json::Map::new();
        for doc in json_of(root, &manifest, "hooks", "hooks/hooks.json")? {
            let map = doc.get("hooks").unwrap_or(&doc);
            for (event, groups) in map.as_object().into_iter().flatten() {
                if let Some(groups) = groups.as_array() {
                    let slot = hooks
                        .entry(event.clone())
                        .or_insert_with(|| Value::Array(vec![]));
                    slot.as_array_mut()
                        .expect("array")
                        .extend(groups.iter().cloned());
                }
            }
        }
        let mut mcp = Vec::new();
        for doc in json_of(root, &manifest, "mcpServers", ".mcp.json")? {
            let map = doc.get("mcpServers").unwrap_or(&doc);
            for (server, cfg) in map.as_object().into_iter().flatten() {
                if cfg.is_object() && !mcp.iter().any(|(n, _)| n == server) {
                    mcp.push((server.clone(), cfg.clone()));
                }
            }
        }
        Ok(Self {
            version: manifest
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string),
            skills: manifest_paths(root, &manifest, "skills", "skills")?,
            commands: manifest_paths(root, &manifest, "commands", "commands")?,
            agents: manifest_paths(root, &manifest, "agents", "agents")?,
            root: root.to_path_buf(),
            name,
            hooks,
            mcp,
        })
    }

    fn catalog(&self) -> forge_skills::Catalog {
        let scoped = |dirs: &[PathBuf]| {
            dirs.iter()
                .map(|p| forge_skills::ScopedDir {
                    scope: forge_skills::Scope::User,
                    path: p.clone(),
                })
                .collect()
        };
        forge_skills::Catalog::load(&forge_skills::Sources {
            commands: scoped(&self.commands),
            skills: scoped(&self.skills),
        })
    }

    /// Skill names, command file paths (`git:commit` -> `git/commit.md`) and agent file names.
    fn assets(&self) -> (Vec<String>, Vec<String>, Vec<String>) {
        let cat = self.catalog();
        let real = |s: forge_skills::Scope| !matches!(s, forge_skills::Scope::Builtin);
        let mut skills: Vec<String> = cat
            .all_skills()
            .iter()
            .filter(|s| real(s.scope) && safe_relative(&s.name) && !s.name.contains(['/', '\\']))
            .map(|s| s.name.clone())
            .collect();
        let mut commands: Vec<String> = cat
            .all_commands()
            .iter()
            .filter(|c| real(c.scope))
            .map(|c| format!("{}.md", c.name.replace(':', std::path::MAIN_SEPARATOR_STR)))
            .filter(|rel| safe_relative(rel))
            .collect();
        let mut agents = Vec::new();
        for dir in &self.agents {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_file = entry.file_type().is_ok_and(|t| t.is_file());
                if is_file && name.ends_with(".md") && !agents.contains(&name) {
                    agents.push(name);
                }
            }
        }
        skills.sort();
        commands.sort();
        agents.sort();
        (skills, commands, agents)
    }
}

fn expand_root(value: &mut Value, root: &Path) {
    match value {
        Value::String(s) => *s = s.replace(ROOT_VAR, &root.to_string_lossy()),
        Value::Array(a) => a.iter_mut().for_each(|v| expand_root(v, root)),
        Value::Object(o) => o.values_mut().for_each(|v| expand_root(v, root)),
        _ => {}
    }
}

fn redact(text: &str) -> String {
    forge_core::redact::Redactor::from_environment()
        .redact(text)
        .into_owned()
}

fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,".contains(c))
    {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// The `forge mcp add` line for one server. Env values and headers are never printed.
pub(crate) fn mcp_add_command(name: &str, cfg: &Value, root: &Path) -> String {
    let mut cfg = cfg.clone();
    expand_root(&mut cfg, root);
    let text = |k: &str| cfg.get(k).and_then(Value::as_str);
    let mut line = format!("forge mcp add -s user {}", shell_word(name));
    if let Some(url) = text("url") {
        line.push_str(&format!(" -t http {}", shell_word(url)));
    } else if let Some(cmd) = text("command") {
        for key in cfg
            .get("env")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|e| e.keys())
        {
            line.push_str(&format!(" -e {}=<value>", shell_word(key)));
        }
        line.push_str(&format!(" -- {}", shell_word(cmd)));
        for arg in cfg
            .get("args")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            line.push_str(&format!(
                " {}",
                shell_word(arg.as_str().unwrap_or_default())
            ));
        }
    }
    redact(&line)
}

pub(crate) struct Options {
    pub(crate) hooks: bool,
    pub(crate) dry_run: bool,
    pub(crate) force: bool,
}

struct HookPlan {
    items: Vec<cc_migrate::Item>,
    _stage: tempfile::TempDir,
    ctx_config: PathBuf,
    stage_home: PathBuf,
}

impl HookPlan {
    fn ctx(&self) -> cc_migrate::Ctx<'static> {
        cc_migrate::Ctx {
            claude_home: self.stage_home.clone(),
            config_dir: self.ctx_config.clone(),
            project: None,
            user: true,
            project_scope: false,
            store: None,
            force: false,
        }
    }
}

fn plan_hooks(plugin: &Plugin, installed: &Path, config_dir: &Path) -> Result<HookPlan> {
    let stage = tempfile::tempdir().context("creating scratch dir")?;
    let mut hooks = Value::Object(plugin.hooks.clone());
    expand_root(&mut hooks, installed);
    let doc = serde_json::json!({ "hooks": hooks });
    std::fs::write(
        stage.path().join("settings.json"),
        serde_json::to_string(&doc)?,
    )?;
    let mut plan = HookPlan {
        items: Vec::new(),
        stage_home: stage.path().to_path_buf(),
        ctx_config: config_dir.to_path_buf(),
        _stage: stage,
    };
    plan.items = cc_migrate::build_plan(&plan.ctx())
        .into_iter()
        .filter(|i| i.kind == Kind::Hook)
        .collect();
    Ok(plan)
}

fn stage_copy(src: &Path) -> Result<tempfile::TempDir> {
    let stage = tempfile::tempdir().context("creating scratch dir")?;
    copy_dir(src, stage.path()).with_context(|| format!("copying {}", src.display()))?;
    let _ = std::fs::remove_dir_all(stage.path().join(".git"));
    Ok(stage)
}

fn is_url(source: &str) -> bool {
    source.contains("://") || source.starts_with("git@")
}

/// Whether `source` is a local directory holding a Claude Code plugin manifest.
pub(crate) fn is_local_plugin(source: &str) -> bool {
    Path::new(source).join(MANIFEST).is_file()
}

/// `forge plugin install` for a Claude Code plugin. Returns `false` (nothing done) when `source`
/// is not one, so the caller falls back to the skill-pack installer.
pub(crate) async fn install_cmd(source: &str, opts: &Options) -> Result<bool> {
    let config_dir = forge_config::config_dir().context("no user config directory")?;
    let (stage, from_url) = if is_local_plugin(source) {
        (stage_copy(Path::new(source))?, false)
    } else if is_url(source) {
        let clone = super::marketplace::clone_for_plugin(source).await?;
        if !clone.path().join(MANIFEST).is_file() {
            return Ok(false);
        }
        (stage_copy(clone.path())?, true)
    } else {
        return Ok(false);
    };
    let plugin = Plugin::load(stage.path())?;
    install_from(&plugin, source, from_url, &config_dir, opts)?;
    Ok(true)
}

pub(crate) fn install_from(
    plugin: &Plugin,
    source: &str,
    from_url: bool,
    config_dir: &Path,
    opts: &Options,
) -> Result<()> {
    let installed = config_dir.join("cc-plugins").join(&plugin.name);
    if !opts.dry_run
        && record::load(config_dir)?
            .plugins
            .get(&plugin.name)
            .is_some_and(|r| r.incomplete)
    {
        record::remove(config_dir, &plugin.name)?;
    }
    let (skills, commands, agents) = plugin.assets();
    let (skill_dst, cmd_dst, agent_dst) = (
        config_dir.join("skills"),
        config_dir.join("commands"),
        config_dir.join("agents"),
    );
    let collides = |dir: &Path, rel: &String| dir.join(rel).exists();
    let colliding: Vec<String> = skills
        .iter()
        .filter(|n| collides(&skill_dst, n))
        .map(|n| format!("skill {n}"))
        .chain(
            commands
                .iter()
                .filter(|c| collides(&cmd_dst, c))
                .map(|c| format!("command {c}")),
        )
        .chain(
            agents
                .iter()
                .filter(|a| collides(&agent_dst, a))
                .map(|a| format!("agent {a}")),
        )
        .collect();
    let hook_plan = plan_hooks(plugin, &installed, config_dir)?;

    println!(
        "Claude Code plugin '{}'{} from {source}",
        plugin.name,
        plugin
            .version
            .as_deref()
            .map(|v| format!(" v{v}"))
            .unwrap_or_default()
    );
    println!("  skills ({}): {}", skills.len(), skills.join(", "));
    println!("  commands ({}): {}", commands.len(), commands.join(", "));
    println!("  agents ({}): {}", agents.len(), agents.join(", "));
    println!("  hooks ({}):", hook_plan.items.len());
    for item in &hook_plan.items {
        let state = match (item.status, opts.hooks) {
            (Status::New, true) => "will be installed".to_string(),
            (Status::New, false) => "not installed (needs --hooks)".to_string(),
            (Status::Present, _) => "already present".to_string(),
            _ => format!(
                "not installed ({})",
                item.detail.as_deref().unwrap_or("unsupported")
            ),
        };
        println!("    {} -- {state}", item.title);
    }
    println!(
        "  mcp servers ({}): not added; run to add each:",
        plugin.mcp.len()
    );
    for (name, cfg) in &plugin.mcp {
        println!("    {}", mcp_add_command(name, cfg, &installed));
    }
    if !colliding.is_empty() {
        let verdict = if opts.force {
            "replaced (--force)"
        } else {
            "kept, not overwritten (--force replaces)"
        };
        println!("  existing, {verdict}: {}", colliding.join(", "));
    }
    if opts.dry_run {
        println!("(dry run: nothing written)");
        return Ok(());
    }
    if from_url && !opts.hooks && !hook_plan.items.is_empty() {
        println!("  note: hooks from a URL are never installed without --hooks");
    }
    let mut registry = record::load(config_dir)?;
    if registry.plugins.contains_key(&plugin.name) || installed.exists() {
        bail!(
            "plugin '{}' is already installed; run `forge plugin remove {}` first",
            plugin.name,
            plugin.name
        );
    }
    let original = registry.clone();
    let mut aside = record::Aside::new(config_dir, &plugin.name);
    let lists = (skills, commands, agents);
    let written = match write_install(
        plugin,
        source,
        config_dir,
        opts,
        &hook_plan,
        &lists,
        &mut registry,
        &mut aside,
    ) {
        Ok(written) => written,
        Err(e) => {
            let undone = record::remove(config_dir, &plugin.name)
                .and_then(|_| aside.restore())
                .and_then(|()| record::save(config_dir, &original));
            return Err(match undone {
                Ok(()) => e.context("install failed; nothing was changed"),
                Err(u) => e.context(format!(
                    "install failed and could not be fully undone ({u:#}); run `forge plugin remove {}`",
                    plugin.name
                )),
            });
        }
    };
    aside.discard();
    println!(
        "✓ installed '{}': {} skill(s), {} command(s), {} agent(s), {} hook(s)",
        plugin.name,
        written.skills.len(),
        written.commands.len(),
        written.agents.len(),
        written.hooks.len()
    );
    println!("  remove with: forge plugin remove {}", plugin.name);
    Ok(())
}

type Lists = (Vec<String>, Vec<String>, Vec<String>);

/// The writing half of an install. The record, marked incomplete and listing everything about to
/// be written, goes to disk before the first file does.
#[allow(clippy::too_many_arguments)]
fn write_install(
    plugin: &Plugin,
    source: &str,
    config_dir: &Path,
    opts: &Options,
    hook_plan: &HookPlan,
    (skills, commands, agents): &Lists,
    registry: &mut record::Registry,
    aside: &mut record::Aside,
) -> Result<record::Record> {
    let installed = config_dir.join("cc-plugins").join(&plugin.name);
    let (skill_dst, cmd_dst, agent_dst) = (
        config_dir.join("skills"),
        config_dir.join("commands"),
        config_dir.join("agents"),
    );
    let kept = |dir: &Path, rel: &String| !opts.force && dir.join(rel).exists();
    let mut written = record::Record {
        version: plugin.version.clone(),
        source: source.to_string(),
        skills: skills
            .iter()
            .filter(|n| !kept(&skill_dst, n))
            .cloned()
            .collect(),
        commands: commands
            .iter()
            .filter(|c| !kept(&cmd_dst, c))
            .cloned()
            .collect(),
        agents: agents
            .iter()
            .filter(|a| !kept(&agent_dst, a))
            .cloned()
            .collect(),
        incomplete: true,
        ..Default::default()
    };
    if opts.hooks {
        written.hooks = hook_plan
            .items
            .iter()
            .filter(|i| i.status == Status::New)
            .filter_map(hook_record)
            .collect();
    }
    if opts.force {
        for (dir, list) in [
            (&skill_dst, &written.skills),
            (&cmd_dst, &written.commands),
            (&agent_dst, &written.agents),
        ] {
            for rel in list {
                if dir.join(rel).exists() {
                    aside.take(dir.join(rel))?;
                }
            }
        }
        for other in registry.plugins.values_mut() {
            other.skills.retain(|s| !written.skills.contains(s));
            other.commands.retain(|c| !written.commands.contains(c));
            other.agents.retain(|a| !written.agents.contains(a));
        }
    }
    registry
        .plugins
        .insert(plugin.name.clone(), written.clone());
    record::save(config_dir, registry)?;

    let cat = plugin.catalog();
    let mut counts = copy_catalog_assets(&cat, &cmd_dst, &skill_dst)?;
    for dir in &plugin.agents {
        count_copy_md_files(dir, &agent_dst, &mut counts)?;
    }
    copy_dir(&plugin.root, &installed).context("installing plugin files")?;

    if opts.hooks {
        let ctx = hook_plan.ctx();
        let ids: std::collections::HashSet<String> = hook_plan
            .items
            .iter()
            .filter(|i| i.status == Status::New)
            .map(|i| i.id.clone())
            .collect();
        let outcomes = cc_migrate::apply(&ctx, &hook_plan.items, Some(&ids));
        written.hooks = hook_plan
            .items
            .iter()
            .filter(|i| {
                outcomes
                    .iter()
                    .any(|o| o.id == i.id && o.result == "imported")
            })
            .filter_map(hook_record)
            .collect();
    }
    written.incomplete = false;
    registry
        .plugins
        .insert(plugin.name.clone(), written.clone());
    record::save(config_dir, registry)?;
    Ok(written)
}

fn hook_record(item: &cc_migrate::Item) -> Option<HookRecord> {
    match &item.payload {
        cc_migrate::Payload::Hook {
            event,
            matcher,
            entry,
            dst,
        } => Some(HookRecord {
            event: event.clone(),
            matcher: matcher.clone(),
            entry: entry.clone(),
            dst: dst.clone(),
        }),
        _ => None,
    }
}

/// Claude Code plugins installed under `<claude_home>/plugins/cache/<marketplace>/<plugin>/<version>`:
/// name, a one-line summary and the command that installs it into Forge. Read-only.
pub(crate) fn discover_installed(claude_home: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let cache = claude_home.join("plugins/cache");
    for market in sorted_dirs(&cache) {
        for plugin_dir in sorted_dirs(&market) {
            let Some(version) = sorted_dirs(&plugin_dir)
                .into_iter()
                .rev()
                .find(|v| v.join(MANIFEST).is_file())
            else {
                continue;
            };
            let label = format!("{}/{}", market_name(&market), file_name(&plugin_dir));
            match Plugin::load(&version) {
                Ok(p) => {
                    let (s, c, a) = p.assets();
                    lines.push(format!(
                        "  {label}: {} skill(s), {} command(s), {} agent(s), {} hook event(s), {} mcp server(s)\n      forge plugin install {}",
                        s.len(), c.len(), a.len(), p.hooks.len(), p.mcp.len(),
                        shell_word(&version.to_string_lossy())
                    ));
                }
                Err(e) => lines.push(format!("  {label}: not installable ({e})")),
            }
        }
    }
    lines
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn market_name(p: &Path) -> String {
    file_name(p)
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}
