//! The commands, skills and agents a `forge import claude` run copies, as plan lines in the same
//! `+ would import` / `= already present` vocabulary as the hook, memory and settings items.

use std::path::Path;

use super::safe_relative;

fn line(dst: &Path, rel: &str, kind: &str) -> String {
    let mark = if dst.join(rel).exists() {
        "= already present"
    } else {
        "+ would import"
    };
    format!("  {mark}: {kind} {rel}")
}

pub(super) fn plan(
    cat: &forge_skills::Catalog,
    agent_src: Option<&Path>,
    cmd_dst: &Path,
    skill_dst: &Path,
    agent_dst: &Path,
) -> Vec<String> {
    let real = |s: forge_skills::Scope| !matches!(s, forge_skills::Scope::Builtin);
    let mut lines = Vec::new();
    for cmd in cat.all_commands().iter().filter(|c| real(c.scope)) {
        let rel = format!(
            "{}.md",
            cmd.name.replace(':', std::path::MAIN_SEPARATOR_STR)
        );
        if safe_relative(&rel) {
            lines.push(line(cmd_dst, &rel, "command"));
        }
    }
    for skill in cat.all_skills().iter().filter(|s| real(s.scope)) {
        if safe_relative(&skill.name) && !skill.name.contains(['/', '\\']) {
            lines.push(line(skill_dst, &skill.name, "skill"));
        }
    }
    let mut agents: Vec<String> = agent_src
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    agents.sort();
    lines.extend(agents.iter().map(|a| line(agent_dst, a, "agent")));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn dry_run_lists_commands_skills_and_agents_with_status() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, out) = (tmp.path().join("claude"), tmp.path().join("forge"));
        write(
            &home.join("commands/hello.md"),
            "---\ndescription: hi\n---\nhi\n",
        );
        write(
            &home.join("commands/git/commit.md"),
            "---\ndescription: c\n---\nc\n",
        );
        write(
            &home.join("skills/alpha/SKILL.md"),
            "---\nname: alpha\ndescription: A\n---\nbody\n",
        );
        write(
            &home.join("agents/helper.md"),
            "---\nname: helper\n---\nh\n",
        );
        write(&home.join("agents/old.md"), "---\nname: old\n---\nh\n");
        write(&out.join("agents/old.md"), "mine");
        let cat = forge_skills::Catalog::load(&forge_skills::Sources {
            commands: vec![forge_skills::ScopedDir {
                scope: forge_skills::Scope::User,
                path: home.join("commands"),
            }],
            skills: vec![forge_skills::ScopedDir {
                scope: forge_skills::Scope::User,
                path: home.join("skills"),
            }],
        });
        let lines = plan(
            &cat,
            Some(&home.join("agents")),
            &out.join("commands"),
            &out.join("skills"),
            &out.join("agents"),
        );
        let text = lines.join("\n");
        assert!(text.contains("+ would import: command hello.md"), "{text}");
        assert!(text.contains("command git/commit.md"), "{text}");
        assert!(text.contains("+ would import: skill alpha"), "{text}");
        assert!(text.contains("+ would import: agent helper.md"), "{text}");
        assert!(text.contains("= already present: agent old.md"), "{text}");
        assert!(!out.join("commands").exists() && !out.join("skills").exists());
    }
}
