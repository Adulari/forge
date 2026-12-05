use anyhow::{Context, Result};
use std::io::IsTerminal;

use crate::*;

/// `forge mcp [tools <server> | import [path]]` — connect to the configured MCP servers and show
/// their status, list one server's tools, or import servers from your installed AI CLIs.
pub(crate) async fn mcp_cmd(cmd: Option<McpCmd>) -> Result<()> {
    // Most variants need no MCP connection. Resolve to the listing path otherwise.
    let tools_server = match cmd {
        Some(McpCmd::Agent { session, cwd }) => {
            return crate::mcp_agent::run(session, cwd).await;
        }
        Some(McpCmd::Control { action }) => {
            return match action {
                None => crate::mcp_control::serve().await,
                Some(ControlCmd::List) => {
                    crate::mcp_control::list();
                    Ok(())
                }
                Some(ControlCmd::Enable { tool }) => crate::mcp_control::set(&tool, true),
                Some(ControlCmd::Disable { tool }) => crate::mcp_control::set(&tool, false),
                Some(ControlCmd::Log { limit }) => {
                    crate::mcp_control::log(limit);
                    Ok(())
                }
            };
        }
        Some(McpCmd::Import { path }) => return mcp_import(path),
        Some(McpCmd::Login {
            server,
            device,
            paste,
        }) => return mcp_login(&server, device, paste).await,
        Some(McpCmd::Logout { server, account }) => return mcp_logout(&server, account.as_deref()),
        Some(McpCmd::Add {
            name,
            transport,
            scope,
            env,
            header,
            url,
            bearer_token_env_var,
            command,
        }) => {
            return add::mcp_add(add::AddRequest {
                name,
                transport,
                scope,
                env,
                headers: header,
                url,
                bearer_token_env_var,
                command,
            })
        }
        Some(McpCmd::AddJson { name, json, scope }) => {
            return add::mcp_add_json(&name, &json, scope)
        }
        Some(McpCmd::Remove { name, scope }) => return mcp_remove(name, scope),
        Some(McpCmd::Get { name }) => return mcp_get(name),
        Some(McpCmd::Sync { to, dry_run }) => return sync::mcp_sync(&to, dry_run),
        Some(McpCmd::Tools { server }) => Some(server),
        Some(McpCmd::List) | None => None,
    };

    forge_config::inject_provider_keys();
    let config = super::load_config()?;
    if let Err(e) = config.mcp.validate() {
        anyhow::bail!("{e}");
    }
    if config.mcp.active_servers().next().is_none() {
        if !config.mcp.servers.is_empty() {
            println!(
                "{} MCP server(s) declared, but none is enabled and allowed (check `enabled` and [mcp.allow] servers).",
                config.mcp.servers.len()
            );
            return Ok(());
        }
        println!("no MCP servers configured. Declare them in .forge/mcp.toml, or run `forge mcp import`.");
        return Ok(());
    }

    let manager = forge_mcp::McpManager::connect_all(&config.mcp).await;
    match tools_server {
        Some(server) => {
            let tools = manager.tool_lines(&server);
            if tools.is_empty() {
                println!("no tools for server '{server}' (not connected, or it exposes none)");
            } else {
                println!("{} tool(s) on '{server}':", tools.len());
                for (name, desc) in tools {
                    println!("  {name} — {desc}");
                }
            }
        }
        None => {
            let lines = manager.status_lines();
            println!("MCP servers ({} configured)", lines.len());
            for s in &lines {
                let detail = s
                    .detail
                    .as_deref()
                    .map(|d| format!("  {d}"))
                    .unwrap_or_default();
                println!(
                    "  {:<12} {:<13} {:<6} {} tools · {} resources · {} prompts{detail}",
                    s.name, s.status, s.transport, s.tools, s.resources, s.prompts
                );
            }
            println!(
                "\ntools load on demand — `forge mcp tools <server>` to see a server's full list."
            );
        }
    }
    manager.shutdown().await;
    Ok(())
}

/// `forge mcp import [path]`. With an explicit `path`, import that one JSON file. With no path,
/// auto-scan every installed AI-CLI MCP config (Claude Code/Desktop, Codex, Cursor, Windsurf,
/// VS Code) and let the user pick which servers to import. Selected servers are merged into
/// `.forge/mcp.toml`; secrets are NEVER copied (ADR-0007).
pub(crate) fn mcp_import(path: Option<String>) -> Result<()> {
    let out = std::path::Path::new(".forge/mcp.toml");

    // Explicit single-file import (back-compat / scripting).
    if let Some(src) = path {
        let parsed = forge_config::import_mcp_json(std::path::Path::new(&src))
            .with_context(|| format!("importing {src}"))?;
        return finish_import(out, parsed.servers, parsed.secrets);
    }

    // Auto-scan mode.
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let sources = forge_config::discover_import_sources(&cwd);
    if sources.is_empty() {
        println!(
            "No MCP servers found in any known AI-CLI config.\n\
             Scanned: ~/.claude.json, ~/.codex/config.toml, ~/.cursor/mcp.json (+ project), \
             Claude Desktop, Windsurf, ./.mcp.json, ./.vscode/mcp.json.\n\
             You can also import a specific file: `forge mcp import <path-to-.mcp.json>`."
        );
        return Ok(());
    }

    // Flatten + dedup by server name (first source wins), carrying the captured secret from the
    // SAME source the kept server came from.
    let mut flat: Vec<(
        String,
        forge_config::McpServerConfig,
        std::collections::HashMap<String, String>,
    )> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for s in &sources {
        for srv in &s.servers {
            if seen.insert(srv.name.clone()) {
                // Carry ALL of this server's captured secrets (keyring key → value), so a
                // multi-secret server keeps every secret from the source it came from.
                let mut srv_secrets = std::collections::HashMap::new();
                for key in srv.keyring_keys() {
                    if let Some(val) = s.secrets.get(&key) {
                        srv_secrets.insert(key, val.clone());
                    }
                }
                flat.push((s.label.clone(), srv.clone(), srv_secrets));
            }
        }
    }

    // Pick: animated TUI multi-select on a real terminal; import-all when piped/CI.
    let selection = if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        let items: Vec<forge_tui::SelectItem> = flat
            .iter()
            .map(|(label, srv, secrets)| forge_tui::SelectItem {
                label: srv.name.clone(),
                hint: format!(
                    "[{}]  {}{}",
                    srv.transport_label(),
                    label,
                    match secrets.len() {
                        0 => String::new(),
                        1 => "  · token → keyring".to_string(),
                        n => format!("  · {n} tokens → keyring"),
                    }
                ),
                preselected: true,
            })
            .collect();
        match forge_tui::select_multi("Import MCP servers", &items)
            .context("running the import picker")?
        {
            None => {
                println!("cancelled — nothing imported.");
                return Ok(());
            }
            Some(idx) => idx,
        }
    } else {
        println!(
            "Discovered {} MCP server(s); importing all (non-interactive).",
            flat.len()
        );
        (0..flat.len()).collect()
    };

    let mut servers = Vec::new();
    let mut secrets = std::collections::HashMap::new();
    for i in selection {
        let (_, srv, srv_secrets) = &flat[i];
        for (key, val) in srv_secrets {
            secrets.insert(key.clone(), val.clone());
        }
        servers.push(srv.clone());
    }
    if servers.is_empty() {
        println!("nothing selected.");
        return Ok(());
    }
    finish_import(out, servers, secrets)
}

/// Store each captured token in the OS keyring, merge the servers into `.forge/mcp.toml`, and
/// report. Forge does the secret-handling itself (ADR-0007): the token goes to the keyring, the
/// config only references it — the user is never asked to move anything by hand.
pub(crate) fn finish_import(
    out: &std::path::Path,
    servers: Vec<forge_config::McpServerConfig>,
    secrets: std::collections::HashMap<String, String>,
) -> Result<()> {
    let mut stored: Vec<String> = Vec::new();
    let mut stored_tokens = 0usize;
    let mut store_failed = Vec::new();
    for srv in &servers {
        // A server may reference several keyring slots (multi-secret stdio). Store every one whose
        // value was captured during import.
        for key in srv.keyring_keys() {
            let Some(value) = secrets.get(&key) else {
                continue;
            };
            match forge_config::store_secret(&key, value) {
                Ok(()) => {
                    stored_tokens += 1;
                    if !stored.contains(&srv.name) {
                        stored.push(srv.name.clone());
                    }
                }
                Err(e) => store_failed.push((srv.name.clone(), e.to_string())),
            }
        }
    }

    let mut config = forge_config::load_mcp_toml(out);
    let existing: std::collections::HashSet<String> =
        config.servers.iter().map(|s| s.name.clone()).collect();
    let (mut added, mut skipped) = (Vec::new(), Vec::new());
    for srv in servers {
        if existing.contains(&srv.name) {
            skipped.push(srv.name);
        } else {
            added.push(srv.name.clone());
            config.servers.push(srv);
        }
    }
    forge_config::write_mcp_toml(out, &config).context("writing .forge/mcp.toml")?;

    if added.is_empty() {
        println!(
            "nothing new imported (all selected servers already in {}).",
            out.display()
        );
    } else {
        println!(
            "✓ imported {} server(s) → {}: {}",
            added.len(),
            out.display(),
            added.join(", ")
        );
    }
    if !skipped.is_empty() {
        println!("  • skipped (already present): {}", skipped.join(", "));
    }
    if !stored.is_empty() {
        println!(
            "  🔐 stored {} token(s) in the OS keyring for {} server(s): {}",
            stored_tokens,
            stored.len(),
            stored.join(", ")
        );
    }
    for (name, err) in &store_failed {
        println!(
            "  ⚠ couldn't store '{name}' token in the keyring ({err}) — export it via the server's \
             token_env, or run `forge auth`. The server is imported but won't authenticate yet."
        );
    }
    Ok(())
}

/// Remove a server's stored OAuth tokens (`forge mcp logout <server>`). Bare removes every
/// account; `account` (when set) removes just that one.
pub(crate) fn mcp_logout(server: &str, account: Option<&str>) -> Result<()> {
    match account {
        Some(id) => match forge_config::remove_oauth_account(server, id) {
            Ok(true) => println!("✓ OAuth account '{id}' for '{server}' removed from the keyring."),
            Ok(false) => println!("no stored OAuth account '{id}' found for '{server}'."),
            Err(e) => anyhow::bail!("secret store error: {e}"),
        },
        None => match forge_config::clear_oauth_tokens(server) {
            Ok(true) => println!("✓ OAuth tokens for '{server}' removed from the keyring."),
            Ok(false) => println!("no stored OAuth tokens found for '{server}'."),
            Err(e) => anyhow::bail!("keyring error: {e}"),
        },
    }
    if account.is_none() {
        forge_mcp::oauth::clear_registered_client(server).map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

/// Interactive OAuth 2.0 login for an OAuth-protected MCP server (`forge mcp login <server>`).
/// Opens the authorization URL in the user's browser, starts a loopback listener for the
/// redirect, exchanges the code for tokens, and stores them in the OS keyring (ADR-0007).
mod login;
pub(crate) use login::mcp_login;

mod add;
mod sync;

pub(crate) async fn read_callback_params(
    stream: &mut tokio::net::TcpStream,
) -> Result<(String, String)> {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 4096];
    let n = stream
        .read(&mut buf)
        .await
        .context("reading callback request")?;
    let request = std::str::from_utf8(&buf[..n]).unwrap_or_default();
    // First line: `GET /callback?code=XYZ&state=ABC HTTP/1.1`
    let path = request
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or_default();
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or_default();
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "code" => code = Some(url_decode(v)),
            "state" => state = Some(url_decode(v)),
            _ => {}
        }
    }
    let code = code.ok_or_else(|| anyhow::anyhow!("no `code` in OAuth callback URL"))?;
    let state = state.ok_or_else(|| anyhow::anyhow!("no `state` in OAuth callback URL"))?;
    Ok((code, state))
}

/// Minimal percent-decode (ASCII only, handles `%XX` and `+` → space).
pub(crate) fn url_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b as char);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(' ');
            i += 1;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// forge mcp add / remove / get
// ---------------------------------------------------------------------------

/// Resolve the mcp.toml path for a given scope.
fn mcp_scope_path(scope: &Scope) -> Result<std::path::PathBuf> {
    if scope.is_project() {
        Ok(std::path::PathBuf::from(".forge/mcp.toml"))
    } else {
        let dir = forge_config::config_dir()
            .ok_or_else(|| anyhow::anyhow!("cannot resolve user config directory"))?;
        Ok(dir.join("mcp.toml"))
    }
}

fn validate_server_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        anyhow::bail!("server name must not be empty");
    }
    if name.contains("__") || name.chars().any(char::is_whitespace) {
        anyhow::bail!(
            "server name '{name}' must not contain whitespace or '__' (it prefixes tool names as <name>__<tool>)"
        );
    }
    Ok(())
}

/// `forge mcp remove <name> [--scope local|user|project]`
pub(crate) fn mcp_remove(name: String, scope: Scope) -> Result<()> {
    let path = mcp_scope_path(&scope)?;
    let mut config = forge_config::load_mcp_toml(&path);
    let before = config.servers.len();
    config.servers.retain(|s| s.name != name);
    if config.servers.len() == before {
        anyhow::bail!("no server '{name}' found in {}", path.display());
    }
    forge_config::write_mcp_toml(&path, &config)
        .with_context(|| format!("writing {}", path.display()))?;
    println!("✓ removed server '{name}' from {}", path.display());
    if let Err(e) = forge_mcp::oauth::clear_registered_client(&name) {
        eprintln!("warning: {e}");
    }
    Ok(())
}

/// `forge mcp get <name>` — prints the JSON config entry for a server found in any scope.
pub(crate) fn mcp_get(name: String) -> Result<()> {
    let mut paths = vec![std::path::PathBuf::from(".forge/mcp.toml")];
    if let Some(dir) = forge_config::config_dir() {
        paths.push(dir.join("mcp.toml"));
    }

    for path in &paths {
        let config = forge_config::load_mcp_toml(path);
        if let Some(server) = config.servers.iter().find(|s| s.name == name) {
            let json = serde_json::to_string_pretty(server)
                .unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"));
            println!("{json}");
            return Ok(());
        }
    }
    anyhow::bail!("no server '{name}' found in local or user scope");
}

// ---------------------------------------------------------------------------
// forge plugin
// ---------------------------------------------------------------------------

/// `forge plugin <install|list|remove|update|marketplace>` — real plugin/skill-pack management
pub(crate) async fn plugin_cmd(cmd: PluginCmd) -> Result<()> {
    use crate::cli::commands::marketplace;
    match cmd {
        PluginCmd::Install {
            plugin,
            marketplace: mkt,
            hooks,
            dry_run,
            force,
        } => {
            if mkt.is_none() {
                let opts = crate::cli::commands::cc_plugin::Options {
                    hooks,
                    dry_run,
                    force,
                };
                if crate::cli::commands::cc_plugin::install_cmd(&plugin, &opts).await? {
                    return Ok(());
                }
            }
            if dry_run {
                anyhow::bail!("--dry-run only applies to Claude Code plugins");
            }
            return marketplace::install_plugin(&plugin, mkt).await;
        }
        PluginCmd::Update { plugin } => {
            return marketplace::update_installed(plugin.as_deref()).await
        }
        PluginCmd::List { available } => return marketplace::list_plugins(available),
        PluginCmd::Marketplace { cmd } => {
            return match cmd {
                PluginMarketplaceCmd::Add { name, source, ref_ } => {
                    marketplace::marketplace_add(&name, &source, ref_)
                }
                PluginMarketplaceCmd::List => marketplace::marketplace_list(),
                PluginMarketplaceCmd::Remove { name } => marketplace::marketplace_remove(&name),
            }
        }
        PluginCmd::Remove { plugin } => {
            let cc_removed = match forge_config::config_dir() {
                Some(dir) => crate::cli::commands::cc_plugin::remove(&dir, &plugin)?,
                None => false,
            };
            if cc_removed || marketplace::remove_plugin(&plugin)? {
                println!("✓ removed plugin '{plugin}'");
            } else {
                anyhow::bail!(
                    "plugin '{plugin}' not found. Use `forge plugin list` to see installed plugins."
                );
            }
        }
    }
    Ok(())
}

/// Open `url` in the default system browser (cross-platform best-effort).
pub(crate) fn open_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", url])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        // Linux / BSD: try xdg-open, then sensible-browser, then wslview.
        let browsers = ["xdg-open", "sensible-browser", "wslview"];
        let mut launched = false;
        for b in browsers {
            if std::process::Command::new(b)
                .arg(url)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .is_ok()
            {
                launched = true;
                break;
            }
        }
        if !launched {
            return Err(
                "no browser launcher found (tried xdg-open, sensible-browser, wslview)".into(),
            );
        }
    }
    Ok(())
}
