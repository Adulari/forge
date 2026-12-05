//! Command-line grammar for `forge import <source>`.

use super::Scope;
use clap::{Subcommand, ValueEnum};

/// Which agent's conversations `forge import scan` / `forge import sessions` look at.
#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ImportAgent {
    Claude,
    Codex,
}

/// `forge import <source>` pulls commands/skills FROM ANOTHER AI CLI (Claude Code, Codex, Cursor,
/// Aider) into Forge. For loading a Forge-native bundle made by `forge skill export`, use
/// `forge skill import` / `forge skill load` instead.
#[derive(Subcommand)]
pub(crate) enum ImportSource {
    /// Copy `~/.claude/commands/*.md`, `~/.claude/skills/*/` and agents into Forge (user scope by
    /// default), plus hooks (`--hooks`), auto-memory, permission rules and settings; `--dry-run`
    /// shows the plan. Existing definitions are kept; malformed files are skipped.
    Claude {
        /// Where to import: `user` (default), `project`, or `local` (`./.forge`).
        #[arg(long, value_enum)]
        scope: Option<Scope>,
        /// Legacy alias for `--scope project` (hidden; kept for back-compat).
        #[arg(long, hide = true, conflicts_with = "scope")]
        project: bool,
        /// Also import `settings.json` hooks (written to Forge's CC-compatible `settings.json`,
        /// replacing any `hooks` already there). Off by default: hook scripts are executable code
        /// written against Claude Code's behaviour, so they are opt-in.
        #[arg(long)]
        hooks: bool,
        /// Print what would be imported, what is already in Forge and what is skipped (and why),
        /// without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Replace Forge entries that differ from Claude Code's (hooks, memories, the default
        /// temper). Without it an existing entry is never changed.
        #[arg(long)]
        force: bool,
    },
    /// Move a Claude Code session into Forge with its full history, to keep going on the
    /// claude-cli bridge. Prints the new Forge session id on stdout (the report goes to stderr),
    /// so `forge chat --resume "$(forge import claude-session <id> --quiet)"` opens it. The
    /// model context is what Claude Code would send next: its latest compact summary plus
    /// everything after it; earlier turns stay in history and replay but are not sent.
    ClaudeSession {
        /// A Claude Code session id (looked up under `~/.claude/projects`) or the path to its
        /// `.jsonl` transcript.
        session: String,
        /// Model to pin the session to (`claude-cli::<model>`, or a bare model id). Defaults to
        /// the model of the transcript's last assistant message.
        #[arg(long)]
        model: Option<String>,
        /// Session title. Defaults to Claude Code's own name for the session, else the first prompt.
        #[arg(long)]
        title: Option<String>,
        /// Workspace for the new session. Defaults to the transcript's working directory.
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
        /// Print only the session id (no report on stderr).
        #[arg(long)]
        quiet: bool,
    },
    /// Move a Codex CLI session (a `rollout-*.jsonl` under `~/.codex/sessions`) into Forge with
    /// its full history. Prints the new Forge session id on stdout (the report goes to stderr).
    CodexSession {
        /// A Codex session id (looked up under `~/.codex/sessions`) or the path to its rollout.
        session: String,
        /// Session title. Defaults to the first prompt.
        #[arg(long)]
        title: Option<String>,
        /// Workspace for the new session. Defaults to the rollout's working directory.
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
        /// Print only the session id (no report on stderr).
        #[arg(long)]
        quiet: bool,
    },
    /// List the Claude Code and Codex conversations on this computer that can be imported, newest
    /// first, marking the ones already in Forge. Reads transcripts; never modifies them.
    Scan {
        /// Only this agent's conversations.
        #[arg(long, value_enum)]
        agent: Option<ImportAgent>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Import several Claude Code / Codex conversations at once (ids from `forge import scan`),
    /// or every one not yet in Forge with `--all`. A conversation whose directory no longer exists
    /// here is opened in `--cwd` (default: the home directory).
    Sessions {
        /// Session ids to import.
        #[arg(required_unless_present = "all")]
        ids: Vec<String>,
        /// Import everything not yet imported.
        #[arg(long, conflicts_with = "ids")]
        all: bool,
        /// Only this agent's conversations (disambiguates an id, narrows `--all`).
        #[arg(long, value_enum)]
        agent: Option<ImportAgent>,
        /// Workspace for conversations whose own directory is missing.
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
    },
    /// Copy Codex CLI custom prompts (`~/.codex/prompts/*.md`) into Forge as commands (user
    /// scope by default). Existing definitions are kept; malformed files are skipped.
    Codex {
        /// Where to import: `user` (default), `project`, or `local` (`./.forge`).
        #[arg(long, value_enum)]
        scope: Option<Scope>,
        /// Legacy alias for `--scope project` (hidden; kept for back-compat).
        #[arg(long, hide = true, conflicts_with = "scope")]
        project: bool,
    },
    /// Import Cursor AI rules (`~/.cursor/rules/*.mdc`) into Forge as commands. Each `.mdc`
    /// rule becomes one command; `globs`/`alwaysApply` fields are dropped — only `description`
    /// and the rule body are kept. Existing commands are not overwritten.
    Cursor {
        /// Where to import: `user` (default), `project`, or `local` (`./.forge`).
        #[arg(long, value_enum)]
        scope: Option<Scope>,
        /// Legacy alias for `--scope project` (hidden; kept for back-compat).
        #[arg(long, hide = true, conflicts_with = "scope")]
        project: bool,
    },
    /// Import Aider AI convention files into Forge as commands. Looks for
    /// `CONVENTIONS.md` / `.aider.md` / `.aider.conventions.md` in `~` and then `$PWD`.
    /// Each file becomes one command named after the file. Existing commands are not overwritten.
    Aider {
        /// Where to import: `user` (default), `project`, or `local` (`./.forge`).
        #[arg(long, value_enum)]
        scope: Option<Scope>,
        /// Legacy alias for `--scope project` (hidden; kept for back-compat).
        #[arg(long, hide = true, conflicts_with = "scope")]
        project: bool,
    },
}
