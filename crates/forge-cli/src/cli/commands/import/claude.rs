//! Claude permission-rule and MCP import policy.

use anyhow::{Context, Result};

/// Outcome of a permission import: rules written by this run vs. skipped because an equivalent
/// rule already sits in the config outside the importer's own block.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PermissionImport {
    pub written: usize,
    pub already_present: usize,
}

/// `(tool, decision, pattern)` for every `[[permissions.rules]]` entry in `config_text`. Compared
/// semantically, so key order, comments and the `reason` text are irrelevant.
pub(super) fn existing_rule_keys(
    config_text: &str,
) -> std::collections::HashSet<(String, String, String)> {
    let mut keys = std::collections::HashSet::new();
    let Ok(root) = toml::from_str::<toml::Value>(config_text) else {
        return keys;
    };
    let Some(rules) = root
        .get("permissions")
        .and_then(|p| p.get("rules"))
        .and_then(|r| r.as_array())
    else {
        return keys;
    };
    for rule in rules {
        let Some(tool) = rule.get("tool").and_then(|t| t.as_str()) else {
            continue;
        };
        for decision in ["deny", "ask", "allow"] {
            if let Some(pat) = rule.get(decision).and_then(|p| p.as_str()) {
                keys.insert((tool.to_string(), decision.to_string(), pat.to_string()));
            }
        }
    }
    keys
}

/// `(tool, decision, pattern)` for every `permissions.{deny,ask,allow}` entry across `values`,
/// Claude Code tool names mapped to Forge's (an unknown name, such as an MCP tool, passes through).
pub(super) fn wanted_rules(values: &[serde_json::Value]) -> Vec<(String, String, String)> {
    let mut wanted: Vec<(String, String, String)> = Vec::new();
    for v in values {
        let Some(perms) = v.get("permissions").and_then(|p| p.as_object()) else {
            continue;
        };
        for (kind, decision) in [("deny", "deny"), ("ask", "ask"), ("allow", "allow")] {
            let Some(arr) = perms.get(kind).and_then(|a| a.as_array()) else {
                continue;
            };
            for item in arr {
                let Some(s) = item.as_str() else { continue };
                let (cc_tool, pattern) = parse_cc_permission(s);
                let tools = forge_config::forge_tools_from_cc(&cc_tool);
                let tools = if tools.is_empty() {
                    vec![cc_tool.as_str()]
                } else {
                    tools
                };
                let pat = pattern.unwrap_or_else(|| "*".to_string());
                for tool in tools {
                    let key = (tool.to_string(), decision.to_string(), pat.clone());
                    if !wanted.contains(&key) {
                        wanted.push(key);
                    }
                }
            }
        }
    }
    wanted
}

/// Translate CC `permissions.{allow,ask,deny}` entries into Forge `[[permissions.rules]]` blocks,
/// kept in one importer-owned block of the target `config.toml`. A rule that an equivalent entry
/// outside that block already provides is skipped (the block can be lost when something
/// re-serializes the config and drops its comments, which used to make every re-import append a
/// full second copy). The file is left untouched when nothing would change.
pub(super) fn transfer_permissions(
    values: &[serde_json::Value],
    config_dst: &std::path::Path,
) -> Result<PermissionImport> {
    let wanted = wanted_rules(values);
    if let Some(parent) = config_dst.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    const START: &str = "# BEGIN Forge import: Claude Code permissions\n";
    const END: &str = "# END Forge import: Claude Code permissions\n";
    let file_existed = config_dst.exists();
    let existing = if file_existed {
        std::fs::read_to_string(config_dst)
            .with_context(|| format!("reading {}", config_dst.display()))?
    } else {
        "# Forge config\n".to_string()
    };
    let starts: Vec<_> = existing
        .match_indices(START)
        .map(|(index, _)| index)
        .collect();
    let ends: Vec<_> = existing
        .match_indices(END)
        .map(|(index, _)| index)
        .collect();
    let stripped = match (starts.as_slice(), ends.as_slice()) {
        ([start], [end]) if end >= start => {
            let mut text = existing[..*start].to_string();
            text.push_str(&existing[*end + END.len()..]);
            text
        }
        ([], []) => existing.clone(),
        _ => anyhow::bail!(
            "malformed or duplicate imported permission block in {}",
            config_dst.display()
        ),
    };
    let present = existing_rule_keys(&stripped);
    let mut blocks = String::new();
    let mut report = PermissionImport::default();
    for key in &wanted {
        if present.contains(key) {
            report.already_present += 1;
            continue;
        }
        let (tool, decision, pat) = key;
        blocks.push_str(&format!(
            "\n[[permissions.rules]]\ntool = {}\n{decision} = {}\nreason = \"imported from Claude Code settings.json\"\n",
            toml_str(tool),
            toml_str(pat),
        ));
        report.written += 1;
    }
    let content = if blocks.is_empty() {
        stripped
    } else {
        format!("{stripped}{START}{blocks}{END}")
    };
    if (file_existed || !blocks.is_empty()) && content != existing {
        std::fs::write(config_dst, content)
            .with_context(|| format!("writing {}", config_dst.display()))?;
    }
    Ok(report)
}

/// Parse a CC permission string `Tool(pattern)` → `(tool, Some(pattern))`; a bare `Tool` →
/// `(tool, None)`.
pub(super) fn parse_cc_permission(s: &str) -> (String, Option<String>) {
    let s = s.trim();
    if let Some(open) = s.find('(') {
        if s.ends_with(')') {
            let tool = s[..open].trim().to_string();
            let pat = s[open + 1..s.len() - 1].trim().to_string();
            return (tool, (!pat.is_empty()).then_some(pat));
        }
    }
    (s.to_string(), None)
}

/// Quote a string as a TOML basic string (escaping `\` and `"`).
fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// Fold the tool's MCP servers into `.forge/mcp.toml` (item: fold `forge mcp import` into
/// `forge import`). Non-interactive: imports every server discovered for this tool, storing secrets
/// in the OS keyring. `label` is `claude` or `codex`; other labels have no MCP sources here.
pub(super) fn import_tool_mcp_servers(label: &str, project: bool) -> Result<()> {
    let prefix = match label {
        "claude" => "claude",
        "codex" => "codex",
        _ => return Ok(()),
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let sources = forge_config::discover_import_sources(&cwd);
    let mut servers = Vec::new();
    let mut secrets = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for s in &sources {
        if !s.label.starts_with(prefix)
            || (project && !s.label.contains("project") && !s.label.contains(".mcp.json"))
            || (!project && (s.label.contains("project") || s.label.contains(".mcp.json")))
        {
            continue;
        }
        for srv in &s.servers {
            if let Some(reason) = unlaunchable_reason(srv, std::env::var_os("PATH").as_deref()) {
                if seen.insert(srv.name.clone()) {
                    println!("  • skipped MCP server `{}`: {reason}", srv.name);
                }
                continue;
            }
            if seen.insert(srv.name.clone()) {
                for key in srv.keyring_keys() {
                    if let Some(val) = s.secrets.get(&key) {
                        secrets.insert(key, val.clone());
                    }
                }
                servers.push(srv.clone());
            }
        }
    }
    if servers.is_empty() {
        return Ok(());
    }
    let out = if project {
        std::path::PathBuf::from(".forge/mcp.toml")
    } else {
        forge_config::config_dir()
            .context("no user config directory")?
            .join("mcp.toml")
    };
    crate::cli::commands::mcp::finish_import(&out, servers, secrets)
        .context("importing MCP servers")
}

/// Why a stdio server cannot be launched on this machine (its command is an absolute path that
/// does not exist, or a bare name that is not on `path`); `None` for launchable and for HTTP/SSE
/// servers, which have no local command.
fn unlaunchable_reason(
    srv: &forge_config::McpServerConfig,
    path: Option<&std::ffi::OsStr>,
) -> Option<String> {
    let forge_config::McpTransport::Stdio { command, .. } = &srv.transport else {
        return None;
    };
    let p = std::path::Path::new(command);
    if p.components().count() > 1 {
        return (!p.is_file()).then(|| format!("command {command} does not exist on this machine"));
    }
    let found = path.is_some_and(|paths| {
        std::env::split_paths(paths).any(|dir| {
            let cand = dir.join(command);
            cand.is_file()
                || (cfg!(windows)
                    && ["exe", "cmd", "bat"]
                        .iter()
                        .any(|e| cand.with_extension(e).is_file()))
        })
    });
    (!found).then(|| format!("command `{command}` is not on PATH"))
}

#[cfg(test)]
mod mcp_launchable_tests {
    use super::*;

    fn stdio(command: &str) -> forge_config::McpServerConfig {
        serde_json::from_value(serde_json::json!({
            "name": "s", "transport": {"type": "stdio", "command": command}
        }))
        .or_else(|_| {
            toml::from_str(&format!(
                "name = \"s\"\n[transport]\ntype = \"stdio\"\ncommand = {command:?}\n"
            ))
        })
        .expect("server config parses")
    }

    #[test]
    fn skips_missing_absolute_and_unresolvable_bare_commands() {
        let dir = std::env::temp_dir().join(format!("forge-mcp-launch-{}", forge_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("mytool");
        std::fs::write(&tool, b"x").unwrap();
        let path = std::env::join_paths([&dir]).unwrap();

        assert!(
            unlaunchable_reason(&stdio(tool.to_str().unwrap()), Some(path.as_os_str())).is_none()
        );
        assert!(unlaunchable_reason(&stdio("mytool"), Some(path.as_os_str())).is_none());
        let abs = unlaunchable_reason(
            &stdio("/home/deploy/.local/bin/uvx"),
            Some(path.as_os_str()),
        );
        assert!(abs.unwrap().contains("does not exist"));
        let bare = unlaunchable_reason(&stdio("chrome-devtools-mcp"), Some(path.as_os_str()));
        assert!(bare.unwrap().contains("not on PATH"));
        assert!(unlaunchable_reason(&stdio("mytool"), None).is_some());
        std::fs::remove_dir_all(&dir).ok();
    }
}
