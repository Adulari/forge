use std::collections::HashSet;
use std::path::Path;

use serde_json::json;

use super::*;
use crate::cli::commands::switch::cc_fs;

const SECRET: &str = "sk-live-abcdef0123456789abcdef0123456789";

struct Fx {
    _tmp: tempfile::TempDir,
    claude: PathBuf,
    config: PathBuf,
    project: PathBuf,
    other: PathBuf,
    store: forge_store::Store,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let claude = root.join("home/.claude");
        let project = root.join("work/app");
        let other = root.join("work/lib");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        write(
            &claude.join("settings.json"),
            &json!({
                "model": "opus",
                "env": {"ANTHROPIC_API_KEY": SECRET, "FOO": "bar"},
                "statusLine": {"type": "command", "command": "~/.claude/status.sh"},
                "includeCoAuthoredBy": false,
                "permissions": {
                    "allow": ["Bash(npm run test:*)", "Read"],
                    "deny": ["Bash(rm -rf *)"],
                    "defaultMode": "acceptEdits"
                },
                "hooks": {
                    "PreToolUse": [{"matcher": "Bash|Edit", "hooks": [
                        {"type": "command", "command": format!("audit.sh --token {SECRET}")}]}],
                    "Stop": [{"hooks": [{"type": "command", "command": "notify.sh"}]}],
                    "TeammateIdle": [{"hooks": [{"type": "command", "command": "idle.sh"}]}],
                    "PostToolUse": [{"matcher": "Write", "hooks": [
                        {"type": "mcp_tool", "tool": "x"},
                        {"type": "command"}]}]
                }
            })
            .to_string(),
        );
        write(&claude.join("CLAUDE.md"), "be terse\n");
        write(
            &project.join(".claude/settings.json"),
            &json!({
                "permissions": {"allow": ["WebFetch(domain:docs.rs)"], "defaultMode": "bypassPermissions"},
                "hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": "ctx.sh"}]}]}
            })
            .to_string(),
        );
        write(&project.join("CLAUDE.md"), "project rules\n");
        let mem = |slug_of: &Path| {
            claude
                .join("projects")
                .join(cc_fs::slug(&slug_of.display().to_string()))
                .join("memory")
        };
        write(
            &mem(&project).join("prefs.md"),
            "---\nname: Terse answers\ndescription: keep replies short\ntype: feedback\n---\nNo trailing summaries.\n",
        );
        write(
            &mem(&project).join("stack.md"),
            "---\nname: Stack\ndescription: Rust workspace\ntype: project\n---\nUses cargo.\n",
        );
        write(
            &mem(&project).join("loose.md"),
            "just a note about deploys\n",
        );
        write(&mem(&project).join("MEMORY.md"), "- [prefs](prefs.md)\n");
        write(
            &mem(&other).join("ref.md"),
            "---\nname: Docs\ndescription: where the docs live\ntype: reference\n---\nhttps://example.test/docs\n",
        );
        write(
            &claude
                .join("projects")
                .join(cc_fs::slug(&other.display().to_string()))
                .join("s1.jsonl"),
            &format!(
                "{}\n",
                json!({"type": "user", "cwd": other.display().to_string()})
            ),
        );
        write(
            &claude.join("projects/-gone-away/memory/old.md"),
            "---\nname: Old\ndescription: x\ntype: user\n---\nbody\n",
        );
        Self {
            claude,
            config: root.join("config/forge"),
            project,
            other,
            store: forge_store::Store::open_in_memory().unwrap(),
            _tmp: tmp,
        }
    }

    fn ctx(&self, user: bool, project_scope: bool, force: bool) -> Ctx<'_> {
        Ctx {
            claude_home: self.claude.clone(),
            config_dir: self.config.clone(),
            project: Some(self.project.clone()),
            user,
            project_scope,
            store: Some(&self.store),
            force,
        }
    }
}

fn find<'a>(plan: &'a [Item], id_part: &str) -> &'a Item {
    plan.iter()
        .find(|i| i.id.contains(id_part))
        .unwrap_or_else(|| {
            panic!(
                "no item {id_part} in {:#?}",
                plan.iter().map(|i| &i.id).collect::<Vec<_>>()
            )
        })
}

#[test]
fn hooks_are_planned_with_reasons_for_everything_skipped() {
    let fx = Fx::new();
    let plan = build_plan(&fx.ctx(true, false, false));
    let pre = find(&plan, "hook:user:settings.json:PreToolUse");
    assert_eq!(pre.status, Status::New);
    let note = pre.detail.as_deref().unwrap();
    assert!(
        note.contains("shell") && note.contains("edit_file/apply_patch"),
        "{note}"
    );
    assert_eq!(find(&plan, ":Stop:").status, Status::New);
    let idle = find(&plan, "TeammateIdle");
    assert_eq!(idle.status, Status::Skipped);
    assert!(idle
        .detail
        .as_deref()
        .unwrap()
        .contains("no `TeammateIdle` event"));
    let kinds: Vec<_> = plan
        .iter()
        .filter(|i| i.id.contains("PostToolUse"))
        .map(|i| (i.status, i.detail.clone().unwrap()))
        .collect();
    assert_eq!(kinds.len(), 2);
    assert!(kinds
        .iter()
        .any(|(_, d)| d.contains("`mcp_tool` is not supported")));
    assert!(kinds
        .iter()
        .any(|(_, d)| d.contains("without its required field")));
    assert!(kinds.iter().all(|(s, _)| *s == Status::Skipped));
}

#[test]
fn no_secret_value_reaches_any_item() {
    let fx = Fx::new();
    let plan = build_plan(&fx.ctx(true, true, false));
    let text = serde_json::to_string(&plan).unwrap() + &render(&plan, None, false);
    assert!(!text.contains(SECRET), "{text}");
    assert!(
        text.contains("ANTHROPIC_API_KEY"),
        "env is reported by name"
    );
    assert!(!text.contains("\"bar\""), "env values are never listed");
    assert_eq!(find(&plan, "user:env").status, Status::Skipped);
}

#[test]
fn memory_files_map_to_typed_project_memories() {
    let fx = Fx::new();
    let plan = build_plan(&fx.ctx(true, false, false));
    let prefs = find(&plan, "/prefs");
    let Payload::Memory {
        kind, text, scope, ..
    } = &prefs.payload
    else {
        panic!("not a memory item")
    };
    assert_eq!(*kind, "preference");
    assert!(text.starts_with("Terse answers: keep replies short"));
    assert_eq!(scope, &fx.project.display().to_string());
    let kind_of = |part: &str| match &find(&plan, part).payload {
        Payload::Memory { kind, .. } => *kind,
        _ => panic!(),
    };
    assert_eq!(kind_of("/stack"), "fact");
    assert_eq!(kind_of("/loose"), "fact");
    assert_eq!(kind_of("/ref"), "reference");
    assert!(plan.iter().all(|i| !i.id.ends_with("/MEMORY")));
    let gone = find(&plan, "memory:-gone-away");
    assert_eq!(gone.status, Status::Skipped);
    assert!(gone
        .detail
        .as_deref()
        .unwrap()
        .contains("not on this machine"));
}

#[test]
fn project_scope_reads_only_the_current_project() {
    let fx = Fx::new();
    let plan = build_plan(&fx.ctx(false, true, false));
    assert!(plan.iter().all(|i| i.scope == "project"), "{plan:#?}");
    assert!(plan.iter().any(|i| i.id.contains("/prefs")));
    assert!(plan.iter().all(|i| !i.id.contains("/ref")));
    assert_eq!(find(&plan, "UserPromptSubmit").status, Status::New);
    assert_eq!(find(&plan, "project:defaultMode").status, Status::Skipped);
}

#[test]
fn instructions_are_reported_as_read_natively() {
    let fx = Fx::new();
    let plan = build_plan(&fx.ctx(true, true, false));
    let natives: Vec<_> = plan
        .iter()
        .filter(|i| i.kind == Kind::Instructions)
        .collect();
    assert_eq!(natives.len(), 2);
    assert!(natives.iter().all(|i| i.status == Status::Native));
}

#[test]
fn settings_without_a_forge_counterpart_are_skipped_with_a_reason() {
    let fx = Fx::new();
    let plan = build_plan(&fx.ctx(true, false, false));
    assert!(find(&plan, "user:model")
        .detail
        .as_deref()
        .unwrap()
        .contains("by tier"));
    let other = find(&plan, "user:other");
    assert!(other.title.contains("includeCoAuthoredBy"));
    let mode = find(&plan, "defaultMode");
    assert_eq!(mode.status, Status::New);
    assert!(mode.detail.as_deref().unwrap().contains("accept-edits"));
    let bypass = Fx::new();
    write(
        &bypass.claude.join("settings.json"),
        r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
    );
    let plan = build_plan(&bypass.ctx(true, false, false));
    assert!(find(&plan, "defaultMode")
        .detail
        .as_deref()
        .unwrap()
        .contains("Full"));
}

#[test]
fn planning_writes_nothing() {
    let fx = Fx::new();
    let _ = build_plan(&fx.ctx(true, true, false));
    assert!(!fx.config.exists());
    assert!(!fx.project.join(".forge").exists());
    assert!(fx
        .store
        .list_memories(&fx.project.display().to_string())
        .unwrap()
        .is_empty());
}

#[test]
fn apply_writes_everything_once_and_a_rerun_changes_nothing() {
    let fx = Fx::new();
    let ctx = fx.ctx(true, true, false);
    let plan = build_plan(&ctx);
    let first = apply(&ctx, &plan, None);
    assert!(first.iter().all(|o| o.result != "failed"), "{first:#?}");

    let settings = fx.config.join("settings.json");
    let hooks: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let loaded = forge_config::cc_hooks_from_settings(&hooks);
    assert_eq!(
        loaded.len(),
        2,
        "PreToolUse + Stop only; the unsupported ones are not written"
    );
    assert!(loaded
        .iter()
        .any(|h| h.matches("shell") && h.matches("edit_file")));
    let config = std::fs::read_to_string(fx.config.join("config.toml")).unwrap();
    assert!(config.contains("permission_mode = \"accept-edits\""));
    assert!(config.contains("[statusline]") || config.contains("statusline"));
    assert_eq!(config.matches("tool = \"shell\"").count(), 2);
    assert!(
        std::fs::read_to_string(fx.project.join(".forge/settings.json"))
            .unwrap()
            .contains("ctx.sh")
    );
    let mems = fx
        .store
        .list_memories(&fx.project.display().to_string())
        .unwrap();
    assert_eq!(mems.len(), 3);
    assert_eq!(
        fx.store
            .list_memories(&fx.other.display().to_string())
            .unwrap()
            .len(),
        1
    );

    let snapshot = (
        std::fs::read_to_string(&settings).unwrap(),
        config.clone(),
        mems.iter()
            .map(|m| (m.id.clone(), m.salience.to_bits()))
            .collect::<Vec<_>>(),
    );
    let plan = build_plan(&ctx);
    assert!(
        plan.iter().all(|i| i.status != Status::New),
        "{:#?}",
        plan.iter()
            .filter(|i| i.status == Status::New)
            .collect::<Vec<_>>()
    );
    apply(&ctx, &plan, None);
    assert_eq!(snapshot.0, std::fs::read_to_string(&settings).unwrap());
    assert_eq!(
        snapshot.1,
        std::fs::read_to_string(fx.config.join("config.toml")).unwrap()
    );
    let again = fx
        .store
        .list_memories(&fx.project.display().to_string())
        .unwrap();
    assert_eq!(
        snapshot.2,
        again
            .iter()
            .map(|m| (m.id.clone(), m.salience.to_bits()))
            .collect::<Vec<_>>()
    );
}

#[test]
fn existing_forge_entries_survive_without_force() {
    let fx = Fx::new();
    write(
        &fx.config.join("settings.json"),
        r#"{"theme":"x","hooks":{"Stop":[{"hooks":[{"type":"command","command":"mine.sh"}]}]}}"#,
    );
    write(
        &fx.config.join("config.toml"),
        "permission_mode = \"plan\"\n",
    );
    let ctx = fx.ctx(true, false, false);
    let plan = build_plan(&ctx);
    assert_eq!(find(&plan, "defaultMode").status, Status::Conflict);
    apply(&ctx, &plan, None);
    let hooks = std::fs::read_to_string(fx.config.join("settings.json")).unwrap();
    assert!(
        hooks.contains("mine.sh") && hooks.contains("notify.sh") && hooks.contains("\"theme\"")
    );
    let config = std::fs::read_to_string(fx.config.join("config.toml")).unwrap();
    assert!(config.contains("permission_mode = \"plan\""));

    let forced = fx.ctx(true, false, true);
    let plan = build_plan(&forced);
    apply(&forced, &plan, None);
    let config = std::fs::read_to_string(fx.config.join("config.toml")).unwrap();
    assert!(config.contains("permission_mode = \"accept-edits\""));
    let hooks = std::fs::read_to_string(fx.config.join("settings.json")).unwrap();
    assert!(
        !hooks.contains("mine.sh") && hooks.contains("\"theme\""),
        "--force replaces `hooks` only"
    );
}

#[test]
fn a_changed_memory_conflicts_and_only_force_replaces_it() {
    let fx = Fx::new();
    let ctx = fx.ctx(false, true, false);
    apply(&ctx, &build_plan(&ctx), None);
    let slug = cc_fs::slug(&fx.project.display().to_string());
    write(
        &fx.claude.join("projects").join(&slug).join("memory/prefs.md"),
        "---\nname: Terse answers\ndescription: keep replies VERY short\ntype: feedback\n---\nNo summaries.\n",
    );
    let plan = build_plan(&ctx);
    assert_eq!(find(&plan, "/prefs").status, Status::Conflict);
    apply(&ctx, &plan, None);
    let scope = fx.project.display().to_string();
    assert!(fx
        .store
        .list_memories(&scope)
        .unwrap()
        .iter()
        .all(|m| !m.text.contains("VERY")));

    let forced = fx.ctx(false, true, true);
    apply(&forced, &build_plan(&forced), None);
    let mems = fx.store.list_memories(&scope).unwrap();
    assert_eq!(mems.len(), 3, "replaced, not duplicated");
    assert!(mems.iter().any(|m| m.text.contains("VERY")));
}

#[test]
fn only_the_selected_items_are_applied() {
    let fx = Fx::new();
    let ctx = fx.ctx(true, false, false);
    let plan = build_plan(&ctx);
    let pick = find(&plan, ":Stop:").id.clone();
    let out = apply(&ctx, &plan, Some(&HashSet::from([pick.clone()])));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, pick);
    let hooks = std::fs::read_to_string(fx.config.join("settings.json")).unwrap();
    assert!(hooks.contains("notify.sh") && !hooks.contains("audit.sh"));
    assert!(!fx.config.join("config.toml").exists());
}
