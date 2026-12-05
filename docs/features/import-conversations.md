# Import conversations, hooks, memory and settings

Bring the Claude Code and Codex conversations already on this machine into Forge, and keep going
where they stopped. The originals are only ever read.

| Agent | Where it is read from | What comes over |
|---|---|---|
| Claude Code | `~/.claude/projects/*/<id>.jsonl` (or `$CLAUDE_CONFIG_DIR`); interactive sessions only, never Forge's own bridge runs | the active chain with its tool calls and results; history before the last compaction stays in replay but out of the model context; pinned to `claude-cli::<model>` |
| Codex | `~/.codex/sessions/YYYY/MM/DD/rollout-*-<id>.jsonl` (or `$CODEX_HOME`) | user and assistant text, tool calls with their output (reasoning is encrypted and dropped); pinned to `codex-cli::<model>` |

A scan marks what is already in Forge. Claude Code sessions are tracked by the same link `forge
switch` uses; Codex imports are remembered in `<forge.db>.codex-imports.json`. A deleted session is
importable again.

## Surfaces

- **Desktop, web and phone**: Settings > Import conversations (`/import` route, also in the command
  palette and the first-run import step). Search, agent and folder filters, select all, a
  plural-aware result toast, and a project picker for conversations whose folder is not on the host.
- **Terminal chat**: `/import` opens a picker. Type to search, Tab changes the agent, Space selects,
  Right selects all and Left clears, Enter imports the selection (or the focused row).
- **Command line**: `forge import scan [--agent claude|codex] [--json]`,
  `forge import sessions <id>... | --all [--agent A] [--cwd DIR]`,
  `forge import codex-session <id|path>`, and the existing `forge import claude-session`.
- **Daemon**: `GET /api/import/scan` and `POST /api/import` with `{items: [{agent, id}], fallback_cwd}`.
  A request names a conversation, never a path; the daemon resolves it against its own scan.

Conversations whose folder no longer exists open in the fallback project (the terminal chat's
directory, the home directory, or the one picked in the app).

Rows already in Forge show **Open** and, for Claude Code, **Sync new turns** (the scan rows carry
`linked_session_id`). Importing a single conversation opens it. "Continue a Claude Code session…" in
the palette, Home and New session picks one and opens it directly; in the terminal chat
`/continue-claude` does the same, and linked rows in `/import` are synced instead of refused. See
`session-switch.md` for the routes.

Over Forge Anywhere `GET /api/import/scan` and the continue/export routes are bridged; the bulk
`POST /api/import` is not.

## Hooks, memory and settings

`forge import claude` also carries the rest of a Claude Code setup. Everything is planned first, and
every item is **new**, **already present**, **differs** (Forge has another value), **read natively**
or **skipped with the reason**. A plan never contains a secret value: `env` is listed by variable
name only, and hook commands and memory text pass through the redactor.

| Claude Code | Becomes in Forge |
|---|---|
| `hooks` in `~/.claude/settings.json`, `<project>/.claude/settings.json` and `settings.local.json` | merged into Forge's Claude-Code-shaped `settings.json` (user: the config directory; project: `./.forge/settings.json`). Entries are kept verbatim and Forge translates matchers when it runs them (`Bash` fires on `shell`, `Edit` on `edit_file` and `apply_patch`, `Write` on `write_file`, ...). The same hook is never added twice and hooks already in Forge stay. Skipped, with the reason: events Forge has no seam for (for example `TeammateIdle`, listed under Deferred in `hooks.md`), handler types Forge cannot run (`mcp_tool`) and entries missing their command, url or prompt. Opt-in on the command line with `--hooks`. |
| `~/.claude/projects/<slug>/memory/*.md` (`name`, `description`, `type`) | typed memories of that project in the store, the same ones `forge memory` lists: `user` and `feedback` become `preference`, `project` becomes `fact`, `reference` stays. A file with no recognised type is a `fact`. `MEMORY.md` (the index) is not imported. A project whose folder is not on this machine is skipped. Each imported row records its source file, so a re-run finds it; a memory edited in Claude Code since then shows as differing and only `--force` replaces it. |
| `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md` and `@imports` | not copied: Forge reads them on every turn ([instruction-files.md](instruction-files.md)); the plan lists them as read natively. |
| `permissions.allow`, `ask`, `deny` | `[[permissions.rules]]` in the config (tool names translated, an unknown tool such as an MCP tool passes through), in a block the importer owns. |
| `permissions.defaultMode` | `permission_mode`: `default`, `acceptEdits`, `plan` and `auto` map to Ask, Auto-edit, Read-only and Auto. `bypassPermissions` is skipped on purpose (Full turns every guard off; set it yourself), as is any mode written in a project file. |
| `statusLine` command | `[statusline] command`, unless the config already has a `[statusline]` table. |
| `model`, `env`, other keys | skipped with a reason: Forge picks models by tier, has no persistent environment setting, and has no counterpart for the rest. |
| MCP servers | unchanged: the existing import into `mcp.toml` (secrets go to the keyring). |

Nothing is written outside Forge's config directory, a project's `.forge/` and the store, and an
existing Forge entry is never replaced without `--force` (which, for hooks, replaces the destination's
`hooks` key with the imported set and leaves every other key alone).

- **Command line**: `forge import claude [--scope user|project] [--hooks] [--dry-run] [--force]`;
  `--dry-run` prints the plan and writes nothing.
- **Terminal chat**: `/import` lists the same rows under the **Claude settings** filter (Tab); the
  focused row's reason is on the bottom line, and only new rows can be selected.
- **Daemon**: `GET /api/import/scan` returns the rows as `config`; `POST /api/import` takes
  `{config: [id, ...], force}` next to `items` and answers with `config_results`. Hooks and
  permission rules are written for the daemon's user, and the daemon's working directory is the
  project.
- **Desktop, web and phone**: a **Claude Code settings** section on the Import screen below the
  conversations, with the status and reason on every row.
