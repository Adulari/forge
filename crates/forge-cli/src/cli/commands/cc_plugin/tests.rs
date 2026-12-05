use std::path::Path;

use serde_json::json;

use super::*;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn fixture(root: &Path) {
    write(
        &root.join(".claude-plugin/plugin.json"),
        r#"{"name":"demo","version":"1.2.0"}"#,
    );
    write(
        &root.join("skills/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: Alpha skill\n---\nbody\n",
    );
    write(
        &root.join("commands/hello.md"),
        "---\ndescription: hi\n---\nsay hi\n",
    );
    write(
        &root.join("agents/helper.md"),
        "---\nname: helper\ndescription: h\n---\nhelp\n",
    );
    write(
        &root.join("hooks/hooks.json"),
        &json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
            {"type": "command", "command": "${CLAUDE_PLUGIN_ROOT}/check.sh"}]}]}})
        .to_string(),
    );
    write(
        &root.join(".mcp.json"),
        r#"{"mcpServers":{"srv":{"command":"npx","args":["-y","pkg"],"env":{"API_KEY":"sekret-value"}}}}"#,
    );
}

struct Fx {
    _tmp: tempfile::TempDir,
    src: PathBuf,
    config: PathBuf,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("plugin-src");
    let config = tmp.path().join("config");
    fixture(&src);
    std::fs::create_dir_all(&config).unwrap();
    Fx {
        _tmp: tmp,
        src,
        config,
    }
}

fn run(fx: &Fx, hooks: bool, dry_run: bool, force: bool) -> Result<()> {
    let plugin = Plugin::load(&fx.src)?;
    install_from(
        &plugin,
        "local",
        false,
        &fx.config,
        &Options {
            hooks,
            dry_run,
            force,
        },
    )
}

#[test]
fn plan_lists_components_without_writing() {
    let f = fx();
    let plugin = Plugin::load(&f.src).unwrap();
    let (skills, commands, agents) = plugin.assets();
    assert_eq!(
        (skills, commands, agents),
        (
            vec!["alpha".into()],
            vec!["hello.md".into()],
            vec!["helper.md".into()]
        )
    );
    let plan = plan_hooks(&plugin, &f.config.join("cc-plugins/demo"), &f.config).unwrap();
    assert_eq!(plan.items.len(), 1);
    let cmd = mcp_add_command("srv", &plugin.mcp[0].1, Path::new("/x"));
    assert_eq!(
        cmd,
        "forge mcp add -s user srv -e API_KEY=<value> -- npx -y pkg"
    );
    run(&f, true, true, false).unwrap();
    assert_eq!(std::fs::read_dir(&f.config).unwrap().count(), 0);
}

#[test]
fn hooks_need_the_flag_and_expand_the_plugin_root() {
    let f = fx();
    run(&f, false, false, false).unwrap();
    assert!(f.config.join("skills/alpha/SKILL.md").is_file());
    assert!(f.config.join("commands/hello.md").is_file());
    assert!(f.config.join("agents/helper.md").is_file());
    assert!(!f.config.join("settings.json").exists());
    assert!(record::load(&f.config).unwrap().plugins["demo"]
        .hooks
        .is_empty());
    assert!(remove(&f.config, "demo").unwrap());

    run(&f, true, false, false).unwrap();
    let settings = std::fs::read_to_string(f.config.join("settings.json")).unwrap();
    assert!(!settings.contains("CLAUDE_PLUGIN_ROOT"));
    let expected = f.config.join("cc-plugins/demo/check.sh");
    assert!(settings.contains(&expected.to_string_lossy().replace('\\', "\\\\")));
    assert_eq!(
        record::load(&f.config).unwrap().plugins["demo"].hooks.len(),
        1
    );
}

#[test]
fn remove_undoes_exactly_the_install() {
    let f = fx();
    let original = json!({"model": "x", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mine"}]}]}});
    write(&f.config.join("settings.json"), &original.to_string());
    write(
        &f.config.join("skills/other/SKILL.md"),
        "---\nname: other\ndescription: o\n---\n",
    );
    run(&f, true, false, false).unwrap();
    assert!(remove(&f.config, "demo").unwrap());
    let after: Value =
        serde_json::from_str(&std::fs::read_to_string(f.config.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(after, original);
    assert!(f.config.join("skills/other/SKILL.md").is_file());
    for gone in [
        "skills/alpha",
        "commands/hello.md",
        "agents/helper.md",
        "cc-plugins/demo",
    ] {
        assert!(!f.config.join(gone).exists(), "{gone}");
    }
    assert!(!remove(&f.config, "demo").unwrap());
}

#[test]
fn manifest_paths_that_escape_are_refused() {
    for bad in [
        json!("../outside"),
        json!(["./ok", "a/../../x"]),
        json!("/etc"),
    ] {
        let f = fx();
        write(
            &f.src.join(".claude-plugin/plugin.json"),
            &json!({"name": "demo", "skills": bad}).to_string(),
        );
        let err = Plugin::load(&f.src).err().expect("refused").to_string();
        assert!(err.contains("manifest path"), "{err}");
        assert!(run(&f, false, false, false).is_err());
        assert!(!f.config.join("skills").exists());
    }
}

#[test]
fn colliding_skill_is_kept_unless_forced() {
    let f = fx();
    write(
        &f.config.join("skills/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: mine\n---\nmine\n",
    );
    run(&f, false, false, false).unwrap();
    let kept = std::fs::read_to_string(f.config.join("skills/alpha/SKILL.md")).unwrap();
    assert!(kept.contains("mine"));
    assert!(record::load(&f.config).unwrap().plugins["demo"]
        .skills
        .is_empty());
    assert!(remove(&f.config, "demo").unwrap());
    assert!(f.config.join("skills/alpha/SKILL.md").is_file());

    run(&f, false, false, true).unwrap();
    let replaced = std::fs::read_to_string(f.config.join("skills/alpha/SKILL.md")).unwrap();
    assert!(replaced.contains("Alpha skill"));
}

#[test]
fn installed_plugins_are_discovered_with_an_install_command() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("plugins/cache/market/demo/1.0.0");
    fixture(&dir);
    let lines = discover_installed(tmp.path());
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("market/demo: 1 skill(s)"));
    assert!(lines[0].contains(&format!("forge plugin install {}", dir.display())));
}
