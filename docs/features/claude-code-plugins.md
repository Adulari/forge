# Feature: Claude Code plugins in Forge

`forge plugin install <directory-or-git-url>` installs a Claude Code plugin: a directory with
`.claude-plugin/plugin.json` and optional `skills/`, `commands/`, `agents/`, `hooks/hooks.json` and
`.mcp.json`. Anything else passed to `forge plugin install` is still a skill pack
(`owner/repo`, `pkg@marketplace`).

## What is installed

The command prints a plan first: name, version, the skills, commands and agents, each hook with its
event and command, and each MCP server. `--dry-run` stops there and writes nothing.

| Component | Behaviour |
|---|---|
| skills, commands, agents | Copied into Forge's user `skills/`, `commands/` and `agents/` by the code `forge import claude` uses. An existing entry with the same name is kept and listed; `--force` replaces it. |
| hooks | Written to Forge's `settings.json` only with `--hooks`. `${CLAUDE_PLUGIN_ROOT}` becomes the installed plugin directory (`<config>/cc-plugins/<name>`). Events or handler types Forge cannot run are listed as not installed. Never installed without the flag, whether the plugin came from a path or a URL. |
| MCP servers | Listed with the `forge mcp add -s user ...` command to run. Never added automatically; environment values and headers are not printed. |

The plugin's files are copied (symlinks and `.git` skipped) to `<config>/cc-plugins/<name>`. Manifest
paths (`skills`, `commands`, `agents`, `hooks`, `mcpServers`) must be relative with no `..` and must
resolve inside the plugin; otherwise the whole plugin is refused.

## List and remove

`forge plugin list` shows installed Claude Code plugins with their counts. Each install is recorded
in `<config>/cc-plugins.json`; `forge plugin remove <name>` deletes exactly the skills, commands,
agents, hook entries and plugin directory that install wrote. A skill that was kept because it
already existed is not in the record, so it survives removal.

## Finding plugins

`forge import claude` (and `--dry-run`) lists the plugins installed under `~/.claude/plugins/cache`
with what each contains and the `forge plugin install <dir>` command for it. It installs none.

## Not covered

`forge plugin update` re-fetches skill packs only; reinstall a Claude Code plugin after removing it.
Hook events Forge does not have, plugin `settings`/`outputStyles`/LSP servers and marketplace
resolution of Claude Code plugins are not supported.
