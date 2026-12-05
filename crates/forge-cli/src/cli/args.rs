use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "forge",
    version,
    about = "Fast, model-agnostic AI coding harness.",
    after_help = AFTER_HELP
)]
pub(crate) struct Cli {
    /// Optional: bare `forge` prints a short first-run/common-commands panel instead of the
    /// full help wall (see `first_run.rs`).
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

/// Orientation block appended to `forge --help` so the (large) subcommand list reads as a few
/// logical groups instead of one flat wall. Pure documentation — changes no behavior.
const AFTER_HELP: &str = "\
COMMAND GROUPS:
  Run a task     run, chat, nl, sessions, replay, blame, switch
  Models/mesh    models, mesh, benchmarks   (three views of routing — each --help cross-refs the others)
  Skills/plugins skill, plugin, commands, import   (plugin = canonical pack installer; skill = author/distil)
  Providers      auth, provider, local, setup/init, doctor
  Integrations   mcp, memory, lattice, assay, git, migrate, voice
  Maintenance    update, self

SCOPE FLAG:
  Subcommands that read/write config (mcp, skill, import) share one --scope local|project|user.
  The legacy --project boolean still works (hidden alias for --scope project).

See `forge <command> --help` for details and cross-references.";

/// Config scope shared across every subcommand that distinguishes user-global from project-local
/// state (`forge mcp`, `forge skill`, `forge import`). ONE definition — not a per-command copy.
///
/// `local` and `project` are synonyms (both target the current project's `.forge/`); `user`
/// targets the user-global config dir (`~/.config/forge/`). Per-command defaults differ — see each
/// subcommand's `--scope` help. The older `--project` boolean is kept as a hidden alias for
/// `--scope project` so existing scripts keep working.
#[derive(Clone, Copy, ValueEnum, PartialEq, Eq, Debug)]
pub(crate) enum Scope {
    /// Current project's `.forge/` (synonym for `project`).
    Local,
    /// Current project's `.forge/`.
    Project,
    /// User-global config dir (`~/.config/forge/`).
    User,
}

impl Scope {
    /// True when this scope targets the current project (`local` or `project`).
    pub(crate) fn is_project(self) -> bool {
        matches!(self, Scope::Local | Scope::Project)
    }

    /// Canonical lowercase name, for error and help messages.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Scope::Local => "local",
            Scope::Project => "project",
            Scope::User => "user",
        }
    }

    /// Resolve the effective "target the project?" boolean from an optional `--scope` plus the
    /// legacy `--project` boolean. `--scope` wins when given; otherwise the boolean's value is used.
    pub(crate) fn to_project(scope: Option<Scope>, legacy_project: bool) -> bool {
        scope.map(Scope::is_project).unwrap_or(legacy_project)
    }
}

#[derive(Clone, Copy, ValueEnum, PartialEq, Eq)]
pub(crate) enum AssayFormat {
    Human,
    Markdown,
    Json,
    Sarif,
}

#[path = "args/bench.rs"]
pub(crate) mod bench_args;
pub(crate) use bench_args::BenchCmd;

#[derive(Subcommand)]
pub(crate) enum LocalCmd {
    /// Detect this machine's specs and print the recommended local models.
    Detect,
    /// Install a local model (pulls via Ollama, offering to install Ollama first if missing).
    /// With no KEY, installs the recommended model for this machine.
    Install {
        /// Catalog key (e.g. `gemma4-12b`); omit to use the recommended pick.
        key: Option<String>,
    },
    /// List local models already pulled.
    List,
    /// Start the local runtime (and ensure a model is available). With no KEY, uses the configured
    /// `[local] model` or the recommended pick.
    Start { key: Option<String> },
    /// Show local-runtime status: Ollama installed/serving, installed models, autostart config.
    Status,
}

#[derive(Subcommand)]
pub(crate) enum ProviderCmd {
    /// Register a custom OpenAI-compatible endpoint (LM Studio, vLLM, llama.cpp `--server`,
    /// text-generation-webui, a local/proxy server, …) so its models join discovery + routing.
    /// Writes a `[[providers.custom]]` block to your user config; active next session.
    Add {
        /// Namespace used in model ids and as the provider name (e.g. `lmstudio`). [A-Za-z0-9_-].
        #[arg(long)]
        namespace: String,
        /// Full base URL of the OpenAI-compatible server (e.g. `http://localhost:1234/v1`).
        #[arg(long)]
        base_url: String,
        /// Env var holding the API key. Omit for a keyless local server.
        #[arg(long)]
        api_key_env: Option<String>,
        /// Mark this endpoint's models as genuinely free (e.g. a local server).
        #[arg(long)]
        free: bool,
        /// Explicit model id to seed (repeatable). Omit to discover live via `/v1/models`.
        #[arg(long = "model")]
        models: Vec<String>,
        /// Human label shown in `forge provider list`.
        #[arg(long)]
        label: Option<String>,
    },
    /// Configure Azure OpenAI (`azure::<deployment>` models). Writes `[providers.azure]` to your
    /// user config; set the key via `AZURE_OPENAI_API_KEY` or `forge auth azure`. Active next session.
    Azure {
        /// Azure resource name → `https://<resource>.openai.azure.com`. Use `--endpoint` for a full
        /// custom URL (sovereign clouds, proxies). Exactly one of `--resource` / `--endpoint`.
        #[arg(
            long,
            conflicts_with = "endpoint",
            required_unless_present = "endpoint"
        )]
        resource: Option<String>,
        /// Full resource endpoint base (e.g. `https://my-resource.openai.azure.com`).
        #[arg(long, required_unless_present = "resource")]
        endpoint: Option<String>,
        /// Azure REST `api-version` (default: a recent GA version).
        #[arg(long)]
        api_version: Option<String>,
        /// Env var holding the API key (default: `AZURE_OPENAI_API_KEY`).
        #[arg(long)]
        api_key_env: Option<String>,
        /// A deployment name to expose as `azure::<deployment>` (repeatable).
        #[arg(long = "deployment")]
        deployments: Vec<String>,
        /// Human label shown in `forge provider list`.
        #[arg(long)]
        label: Option<String>,
    },
    /// List providers: built-in custom endpoints, your runtime-registered ones, Azure OpenAI (when
    /// configured), and any scaffolded-but-not-yet-wired enterprise gateways (with the reason).
    List,
    /// Remove a runtime-registered custom provider by namespace (built-ins can't be removed).
    Remove {
        /// The namespace to remove.
        namespace: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum AssayCmd {
    /// List past assay runs (newest first).
    List,
    /// Compare two assay runs by id prefix: shows new, fixed, and still-open findings.
    Compare {
        /// First run id (or prefix).
        a: String,
        /// Second run id (or prefix).
        b: String,
    },
    /// Run the Assay critic crew headlessly (CI-friendly). Exits 0 on success, 2 when
    /// findings meet the --fail-on threshold, 1 on hard error.
    Run {
        /// What to analyse: `diff` (uncommitted changes), `repo` (whole repo),
        /// `branch`, `since`, or `path` (see --branch / --since / --path).
        #[arg(long, default_value = "diff")]
        scope: String,
        /// For `--scope branch`: the base ref to diff against (e.g. `main`).
        #[arg(long)]
        branch: Option<String>,
        /// For `--scope since`: a git ref (commit / tag) to diff from.
        #[arg(long)]
        since: Option<String>,
        /// For `--scope path`: the file or directory to analyse.
        #[arg(long)]
        path: Option<String>,
        /// Output format.
        #[arg(long, default_value = "human")]
        format: AssayFormat,
        /// Exit 2 if any finding's severity is >= this threshold.
        #[arg(long)]
        fail_on: Option<FailOnSeverity>,
        /// Comma-separated subset of lenses to run (default: full crew).
        /// Valid names: dead-weight, correctness, unsafe, test-coverage,
        ///              design, architecture, documentation, over-engineering
        #[arg(long)]
        lenses: Option<String>,
        /// Override the model for all critics (bypasses mesh tier selection).
        #[arg(long)]
        model: Option<String>,
        /// Abort (exit 3) when the pre-run cost estimate exceeds this USD value.
        /// Without this flag the estimate is printed but never blocks the run.
        #[arg(long, value_name = "USD")]
        max_cost: Option<f64>,
        /// Skip the --max-cost guard and run even if the estimate exceeds the cap.
        #[arg(long)]
        yes: bool,
    },
}

#[path = "args/anywhere.rs"]
pub(crate) mod anywhere;
pub(crate) use anywhere::AnywhereCmd;
#[path = "args/claude_compat.rs"]
pub(crate) mod claude_compat;
#[path = "args/host.rs"]
pub(crate) mod host;
#[path = "args/hosts.rs"]
pub(crate) mod hosts;
pub(crate) use claude_compat::ClaudeCompat;
pub(crate) use hosts::HostCmd;
#[path = "args/severity.rs"]
pub(crate) mod severity;
pub(crate) use severity::FailOnSeverity;
#[path = "args/session_flags.rs"]
pub(crate) mod session_flags;
pub(crate) use session_flags::SessionFlags;
#[path = "args/schedule.rs"]
pub(crate) mod schedule;
pub(crate) use schedule::ScheduleCmd;
#[path = "args/ci.rs"]
pub(crate) mod ci;
#[path = "args/notes.rs"]
pub(crate) mod notes;
pub(crate) use notes::NotesCmd;
#[path = "args/stats.rs"]
pub(crate) mod stats;
pub(crate) use stats::StatsCmd;

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Run a single agent turn against your prompt.
    ///
    /// Surface: plain line output by default; add `--tui` for the interactive TUI (`--plain` is
    /// accepted too, for symmetry with `forge chat`). Session continuity mirrors `forge chat`:
    /// `--resume <id>` reattaches by id, `--continue` reattaches the most-recent session of this
    /// directory (`--all-dirs`: of any directory), and a bare `--resume` opens the interactive
    /// picker (TUI only).
    ///
    /// Permissions: a tool call the mode does not already allow is asked about on the terminal
    /// (`y`, `a` for always, or no) only when stdin is a terminal. Piped, redirected or
    /// `--permission-mode dontAsk` runs have no one to ask, so they deny the call (`--verbose`
    /// prints "denying … non-interactive session") and answer an `ask_user` question with no
    /// answer. For autonomous tool use pass `--mode accept-edits` or `--mode bypass`.
    Run {
        /// The prompt / task for the agent.
        prompt: Vec<String>,
        /// Use the offline deterministic mock provider (no API keys, no network).
        #[arg(long)]
        mock: bool,
        /// Override the permission mode for this run.
        #[arg(long, value_enum)]
        mode: Option<Mode>,
        /// Render the interactive ratatui TUI instead of plain line output.
        #[arg(long, conflicts_with = "plain")]
        tui: bool,
        /// Force plain line output (this is already the default for `run`; accepted for symmetry
        /// with `forge chat --plain`).
        #[arg(long)]
        plain: bool,
        /// Reattach the most-recent session of the current directory (cannot be combined with
        /// --resume). Same as `chat`.
        #[arg(long, conflicts_with = "resume")]
        r#continue: bool,
        /// With --continue: take the most-recent session of any directory, not just this one.
        #[arg(long, requires = "continue")]
        all_dirs: bool,
        /// Resume a session by id prefix, or open the interactive picker when no id is given
        /// (picker requires --tui). Cannot be combined with --continue.
        #[arg(long, num_args = 0..=1, value_name = "ID")]
        resume: Option<Option<String>>,
        /// Pin a specific model or a comma-separated set (e.g. `openai::gpt-4o` or
        /// `"openai::gpt-4o,groq::llama-3.3-70b"`), bypassing mesh classification. A set
        /// restricts the routing pool to those models, ranked within the set by the mesh.
        #[arg(long)]
        model: Option<String>,
        /// Output format: `text` (default, human line output), `json` (one final Claude-Code-shaped
        /// result object) or `stream-json` (NDJSON — one JSON
        /// event per line on stdout, mirroring Claude Code's stream-json so editors/tools can embed
        /// Forge). Pair with `--mode bypass`/`--mode accept-edits` for autonomous tool use.
        #[arg(long, value_enum, default_value = "text")]
        output_format: OutputFormat,
        /// Run this one-shot in the local daemon so it appears in the Anywhere fleet (phone and
        /// desktop apps). On by default; this forces it on for a run even when
        /// `[remote] publish_local_runs = false`.
        #[arg(long, conflicts_with = "no_publish_to_fleet")]
        publish_to_fleet: bool,
        /// Keep this run purely local and out of the Anywhere fleet. `[remote]
        /// publish_local_runs` is on by default, so this is how a single run opts out.
        #[arg(long = "no-publish-to-fleet", conflicts_with = "publish_to_fleet")]
        no_publish_to_fleet: bool,
        /// Wait out a provider outage (up to `[mesh] outage_wait_secs`, 8h by default) instead of
        /// failing fast with `end_reason = "provider_down"`. `[mesh] headless_outage_wait = true`
        /// makes this the default. A `/goal` run always waits.
        #[arg(long = "wait-for-outage")]
        wait_for_outage: bool,
        /// After the turn, write what the session consumed (tokens incl. cache splits, calls,
        /// cost, notional cost, wall time) as one JSON object to this path. Implies a local run.
        #[arg(long, value_name = "PATH", conflicts_with = "publish_to_fleet")]
        usage_json: Option<std::path::PathBuf>,
        #[command(flatten)]
        claude: ClaudeCompat,
        #[command(flatten)]
        session: Box<SessionFlags>,
    },
    /// Start an interactive multi-turn chat session (bare `forge` on a terminal does the same).
    ///
    /// Surface: the interactive TUI by default; add `--plain` for line output (`--tui` is accepted
    /// too, for symmetry with `forge run`). Session continuity: `--resume <id>` reattaches by id,
    /// `--continue` reattaches the most-recent session of this directory (`--all-dirs`: of any
    /// directory), and a bare `--resume` opens the picker.
    /// A trailing PROMPT is sent as the first message, like `claude "prompt"`.
    Chat {
        /// First message, sent as soon as the session is up; the chat stays open afterwards.
        #[arg(value_name = "PROMPT")]
        prompt: Vec<String>,
        /// First message as a flag (same as the trailing PROMPT, for launchers).
        #[arg(long = "prompt", value_name = "TEXT", conflicts_with = "prompt")]
        prompt_flag: Option<String>,
        /// Use the offline deterministic mock provider.
        #[arg(long)]
        mock: bool,
        /// Override the permission mode.
        #[arg(long, value_enum)]
        mode: Option<Mode>,
        /// Reattach the most-recent session of the current directory (cannot be combined with
        /// --resume).
        #[arg(long, conflicts_with = "resume")]
        r#continue: bool,
        /// With --continue: take the most-recent session of any directory, not just this one.
        #[arg(long, requires = "continue")]
        all_dirs: bool,
        /// Reattach a session by id prefix, or open an interactive picker when no id is given.
        /// Cannot be combined with --continue.
        #[arg(long, num_args = 0..=1, value_name = "ID")]
        resume: Option<Option<String>>,
        /// Force plain line output instead of the interactive TUI.
        #[arg(long)]
        plain: bool,
        /// Use the interactive TUI (the default for `chat`; accepted for symmetry with `run`).
        #[arg(long, conflicts_with = "plain")]
        tui: bool,
        /// Run the TUI inline in the terminal's scrollback; overrides `[tui] fullscreen`.
        #[arg(long, conflicts_with = "fullscreen")]
        inline: bool,
        /// Force the full-screen (alternate-screen) TUI, overriding the config (the default).
        #[arg(long)]
        fullscreen: bool,
        /// Pin a specific model or a comma-separated set (e.g. `openai::gpt-4o` or
        /// `"openai::gpt-4o,groq::llama-3.3-70b"`), bypassing mesh classification. A set
        /// restricts the routing pool to those models, ranked within the set by the mesh.
        #[arg(long)]
        model: Option<String>,
    },
    /// Run the headless multi-session daemon: any number of concurrent sessions, driveable from a
    /// phone/browser at a STABLE origin (fixed port + persisted token). Sessions keep running when
    /// every client disconnects. `pair`/`clients` manage devices; docs/features/remote-control.md.
    Serve {
        /// Bind loopback only (control from this machine, plain HTTP).
        #[arg(long, conflicts_with_all = ["tunnel", "anywhere"])]
        local: bool,
        /// Bind the LAN with self-signed HTTPS (this is the default; accepted for symmetry).
        #[arg(long, conflicts_with_all = ["local", "tunnel", "anywhere"])]
        lan: bool,
        /// Bind loopback and open a public tunnel (cloudflared/ngrok) so any network reaches it.
        #[arg(long)]
        tunnel: bool,
        /// Deprecated alias for `--tunnel`; managed Forge Anywhere uses `forge anywhere`.
        #[arg(long, hide = true, conflicts_with_all = ["local", "lan", "tunnel"])]
        anywhere: bool,
        /// Also publish the daemon on your tailnet with `tailscale serve` and put the MagicDNS
        /// HTTPS address (a trusted certificate) in the pairing QR.
        #[arg(long, conflicts_with_all = ["local", "tunnel", "anywhere"])]
        tailscale: bool,
        /// Listen port (default `[remote] port`, else 7420). Keep it stable: the PWA is bound to it.
        #[arg(long)]
        port: Option<u16>,
        /// Regenerate the persisted daemon token (revocation: every installed PWA/link dies).
        #[arg(long)]
        rotate_token: bool,
        /// New sessions use the offline deterministic mock provider (testing).
        #[arg(long)]
        mock: bool,
        #[command(subcommand)]
        cmd: Option<mcp::serve::ServeCmd>,
    },
    /// Add other machines to your fleet over SSH: install, start the service, pair.
    Host {
        #[command(subcommand)]
        cmd: HostCmd,
    },
    /// Securely reach Forge through the optional managed Anywhere companion.
    Anywhere {
        #[command(subcommand)]
        cmd: AnywhereCmd,
    },
    /// Attach a thin terminal client to a running `forge serve` daemon: watch a live session's
    /// stream (assistant output, tool activity, turn boundaries) and drive it — submit prompts and
    /// approve/deny permission prompts — from another terminal. With no id (or `--list`) it prints
    /// the running sessions to pick from. Defaults target the local daemon (loopback + the persisted
    /// daemon token); `--url` / `--token` override.
    Attach {
        /// Session id to attach to (a unique prefix is accepted). Omit to list running sessions.
        id: Option<String>,
        /// Daemon base URL (e.g. `http://127.0.0.1:7420`). Defaults to the local daemon's
        /// loopback origin on the configured `[remote] port` (7420).
        #[arg(long)]
        url: Option<String>,
        /// Daemon token. Defaults to the persisted `serve-token` in the config dir (what
        /// `forge serve` reads).
        #[arg(long)]
        token: Option<String>,
        /// Just list the running sessions and exit (don't attach).
        #[arg(long)]
        list: bool,
    },
    /// Watch every Forge session working on a project at once, on a full-screen board: Needs you ·
    /// Working · Ready · Done. Each card says which agent is doing what and what is blocking it;
    /// opening one shows the live tail, tasks, changes and tool calls, with the actions that
    /// resolve it — answer a permission prompt, prompt or steer, interrupt, change the mode,
    /// archive, resume, or drop into the session with `forge attach`. Sessions keep running when the board closes.
    /// Defaults target the local daemon (loopback + the persisted daemon token); `--url` /
    /// `--token` override.
    Board {
        /// Daemon base URL (e.g. `http://127.0.0.1:7420`). Defaults to the local daemon's
        /// loopback origin on the configured `[remote] port` (7420).
        #[arg(long)]
        url: Option<String>,
        /// Daemon token. Defaults to the persisted `serve-token` in the config dir (what
        /// `forge serve` reads).
        #[arg(long)]
        token: Option<String>,
        /// Show only this project (a directory's last path component, as the cards name it).
        /// Defaults to the project the current directory belongs to, when a session is running
        /// there.
        #[arg(long)]
        project: Option<String>,
        /// Start on every project the daemon knows, instead of preselecting the current one.
        #[arg(long, conflicts_with = "project")]
        all: bool,
    },
    /// IDE mode: review what agents changed, with per-hunk stage and revert (F2 or Esc leaves).
    Ide {
        #[arg(long, help = "Project directory (default: here)")]
        cwd: Option<String>,
        #[arg(long, help = "Daemon base URL")]
        url: Option<String>,
        #[arg(long, help = "Daemon token")]
        token: Option<String>,
    },
    /// Plan and dispatch: hand one request to a coordinator session on the running `forge serve`
    /// daemon, which reads the project and proposes a split into work items. Nothing starts until
    /// you approve the split (all of it, or `--only` some items), ask for a revision, or cancel;
    /// then each item runs as its own session, in its own git worktree by default. `forge board`
    /// shows and approves the same dispatches. Defaults target the local daemon (loopback + the
    /// persisted daemon token); `--url` / `--token` override.
    Dispatch {
        #[command(subcommand)]
        cmd: DispatchCmd,
        /// Daemon base URL (e.g. `http://127.0.0.1:7420`). Defaults to the local daemon's
        /// loopback origin on the configured `[remote] port` (7420).
        #[arg(long, global = true)]
        url: Option<String>,
        /// Daemon token. Defaults to the persisted `serve-token` in the config dir (what
        /// `forge serve` reads).
        #[arg(long, global = true)]
        token: Option<String>,
    },
    /// What your sessions did while you were away: how each one ended (finished, failed, waiting
    /// on you, interrupted, still working), what it spent and whether it has changes to land.
    Brief {
        /// How far back to look: 90m, 8h, 2d. A bare number is hours.
        #[arg(long, default_value = "8h")]
        since: String,
        /// Print the daemon's JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Daemon base URL. Defaults to the local daemon's loopback origin.
        #[arg(long)]
        url: Option<String>,
        /// Daemon token. Defaults to the persisted `serve-token` in the config dir.
        #[arg(long)]
        token: Option<String>,
    },
    /// Send a message to another daemon-hosted (fleet) session's `forge serve` daemon, without
    /// attaching. `--follow-up` (default) queues the message for delivery when the target session
    /// goes idle / at its current turn's end; `--steer` jumps the queue, delivered at the
    /// target's very next turn boundary ahead of anything already queued (never injected into a
    /// turn already streaming). Message text is capped at 16KB.
    Send {
        /// Target session name or a unique id prefix.
        target: String,
        /// The message text.
        message: String,
        /// Deliver at the target's next turn boundary, ahead of the queued backlog (default:
        /// queue as a normal follow-up).
        #[arg(long, conflicts_with = "follow_up")]
        steer: bool,
        /// Queue for delivery when the target goes idle (the default; accepted for symmetry).
        #[arg(long)]
        follow_up: bool,
        /// Daemon base URL. Defaults to the local daemon's loopback origin on the configured
        /// `[remote] port` (7420).
        #[arg(long)]
        url: Option<String>,
        /// Daemon token. Defaults to the persisted `serve-token` in the config dir.
        #[arg(long)]
        token: Option<String>,
    },
    /// Ship a finished session in one step: commit its changes with a generated message, push the
    /// branch (never forced), open the pull request with a generated title and body plus the
    /// session's provenance, and arm PR Watch in merge mode so Forge merges it when checks pass.
    /// Stops at the first refusal (detached HEAD, the base branch, a failing commit hook, no write
    /// access) and says why. Needs the daemon (`forge serve --local`) and a signed-in `gh`.
    Ship {
        /// Session id (a unique prefix is accepted) of a session running on the daemon.
        session: String,
        /// Pull request title instead of the generated one.
        #[arg(long)]
        title: Option<String>,
        /// Commit message instead of the generated one.
        #[arg(long, short = 'm')]
        message: Option<String>,
        /// Base branch for the pull request (default: the repository's default branch).
        #[arg(long)]
        base: Option<String>,
        /// Open the pull request as a draft.
        #[arg(long)]
        draft: bool,
        /// How PR Watch merges once checks pass.
        #[arg(long, value_parser = ["squash", "merge", "rebase", "auto"])]
        method: Option<String>,
        /// Daemon base URL. Defaults to the local daemon's loopback origin.
        #[arg(long)]
        url: Option<String>,
        /// Daemon token. Defaults to the persisted `serve-token` in the config dir.
        #[arg(long)]
        token: Option<String>,
    },
    /// List this project's GitHub issues, or start a session on one. `--start N` opens a worktree
    /// session whose first prompt carries the issue (title, body, comments), arms PR Watch for it,
    /// and tells the agent to open a pull request containing `Fixes #N`. Needs the daemon
    /// (`forge serve --local`) and a signed-in `gh`.
    Issues {
        /// Start a session on this issue number instead of listing.
        #[arg(long, value_name = "N")]
        start: Option<u64>,
        /// With --start or --drain: work in the project checkout instead of a new worktree.
        #[arg(long)]
        no_worktree: bool,
        /// With --start or --drain: PR Watch mode for the session.
        #[arg(long, value_parser = ["off", "fix", "merge"], default_value = "fix")]
        watch: String,
        /// With --start --watch merge: how to merge (squash, merge, rebase, auto).
        #[arg(long, value_parser = ["squash", "merge", "rebase", "auto"])]
        method: Option<String>,
        /// Which issues to list.
        #[arg(long, value_parser = ["open", "closed", "all"], default_value = "open")]
        state: String,
        /// Drain a backlog: start these issues (comma-separated) a few at a time, each like
        /// `--start`, the next as one finishes. `--watch`, `--method` and `--no-worktree` apply.
        #[arg(long, value_name = "N,N,...", value_delimiter = ',', conflicts_with_all = ["start", "drain_status", "cancel_drain"])]
        drain: Vec<u64>,
        /// With --drain: how many issue sessions run at once (1-8).
        #[arg(long, value_name = "N", requires = "drain", value_parser = clap::value_parser!(u8).range(1..=8))]
        parallel: Option<u8>,
        /// With --drain: stop starting issues once this slice of a subscription window is spent
        /// (`claude:30%w`, `codex:15%w`, `$5`); starting resumes after the window resets.
        #[arg(long, value_name = "SPEC", requires = "drain")]
        budget: Option<String>,
        /// Show every drain and where each issue stands.
        #[arg(long, conflicts_with_all = ["start", "cancel_drain"])]
        drain_status: bool,
        /// Stop a drain starting more issues (sessions already running are left alone).
        #[arg(long, value_name = "ID", conflicts_with = "start")]
        cancel_drain: Option<String>,
        /// Daemon base URL. Defaults to the local daemon's loopback origin.
        #[arg(long)]
        url: Option<String>,
        /// Daemon token. Defaults to the persisted `serve-token` in the config dir.
        #[arg(long)]
        token: Option<String>,
    },
    /// Run an OpenAI-compatible HTTP endpoint backed by Forge's model mesh — embed Forge as your
    /// app's AI backend. Point any OpenAI-compatible client's `base_url` at `http://<host>:<port>/v1`
    /// and every chat completion is routed through the mesh (tier-based model choice, cross-provider
    /// failover, quota-spread, cost tracking). See docs/features/embed-ai-backend.md.
    Api {
        /// Bind address (default 127.0.0.1 — loopback only). Use 0.0.0.0 to accept LAN/container
        /// traffic (put a reverse proxy in front for TLS + public exposure).
        #[arg(long)]
        host: Option<String>,
        /// Listen port (default 8787).
        #[arg(long)]
        port: Option<u16>,
        /// Require this bearer token on requests (`Authorization: Bearer <KEY>`). Falls back to the
        /// FORGE_API_KEY env var; open to all callers when neither is set.
        #[arg(long)]
        api_key: Option<String>,
        /// Serve the offline deterministic mock provider instead of real models (testing).
        #[arg(long)]
        mock: bool,
    },
    /// List past sessions (newest first). Archived sessions are hidden unless asked for; resuming
    /// one (`forge chat --resume <id>`) or `--unarchive <id>` brings it back. `--delete <id>`
    /// removes one for good.
    Sessions {
        /// List only archived sessions.
        #[arg(long, conflicts_with = "all")]
        archived: bool,
        /// List live and archived sessions together (archived ones are tagged).
        #[arg(long)]
        all: bool,
        /// Un-archive this session (id or unique prefix) so it shows in the normal list again.
        #[arg(long, value_name = "ID", conflicts_with_all = ["archived", "all"])]
        unarchive: Option<String>,
        /// PERMANENTLY delete this session (id or unique prefix): its messages, tool records,
        /// subagent sessions, usage and snapshots, and its copy on synced devices. Shows what goes
        /// and asks you to type the short id first. Refuses a session that is open in a terminal,
        /// running in the daemon, or still owns a worktree, and says what to do instead. The
        /// database is scrubbed (secure_delete + WAL truncate), not just unlinked.
        #[arg(long, value_name = "ID", conflicts_with_all = ["archived", "all", "unarchive"])]
        delete: Option<String>,
        /// With --delete: skip the confirmation prompt.
        #[arg(long, requires = "delete")]
        yes: bool,
        /// With --delete: also VACUUM the database file afterwards so it shrinks. Needs the daemon
        /// stopped and no `forge chat` open (it takes exclusive access); the delete itself is
        /// already scrubbed without it.
        #[arg(long, requires = "delete")]
        compact_db: bool,
    },
    /// Replay a past session from the record: one id prints its turn-by-turn transcript
    /// (model, tokens, cost, time per turn); two ids diff their summaries.
    Replay {
        /// One session id to reconstruct, or two to diff (git-style prefixes accepted).
        ids: Vec<String>,
        /// Emit the transcript as machine-readable JSON instead of the human-readable format.
        /// Only valid with a single session id.
        #[arg(long)]
        json: bool,
        /// Render the transcript to one self-contained HTML file at this path (session metadata
        /// header + a user/assistant/tool card per turn, inline CSS, no external assets). Only
        /// valid with a single session id.
        #[arg(long)]
        html: Option<std::path::PathBuf>,
        /// Re-execute the session's user prompts on the CURRENT model/mesh in a fresh session,
        /// then diff the new run against the original (reproducibility audit). Tools run under
        /// your normal permission mode, exactly as `forge run` would. Single id only.
        #[arg(long)]
        rerun: bool,
        /// Print secrets verbatim. By default every output (transcript, --json, --html) masks
        /// configured API keys, secret-named env values, credential shapes (sk-…, ghp_…, JWTs,
        /// PEM keys, Bearer …) and `password=…`-style values as `[redacted]`.
        #[arg(long)]
        no_redact: bool,
        /// Search the session's whole history for these words instead of replaying it, folded
        /// (compacted-away) messages included. Prints ranked hits with their seq. Single id only.
        #[arg(long, value_name = "WORDS", conflicts_with_all = ["html", "rerun"])]
        search: Option<String>,
    },
    /// The counterfactual: branch a past session BEFORE turn N — every earlier turn held
    /// verbatim as fixed context — and re-ask that one prompt, optionally on a different model.
    /// (`forge replay --rerun` replays the whole history fresh; a fork changes ONE variable.)
    /// Conversation-state only: files are not rewound.
    Fork {
        /// Session id, or a prefix of one (see `forge sessions`).
        session: String,
        /// 1-based user turn to re-ask (default: the session's last turn).
        #[arg(long)]
        turn: Option<usize>,
        /// Pin the counterfactual turn to a specific model (e.g. `groq::llama-3.3-70b`).
        #[arg(long)]
        model: Option<String>,
        /// Run the forked turn now and print the original-vs-fork diff (the counterfactual card).
        #[arg(long)]
        rerun: bool,
        /// Forward --mock to the forked turn (offline deterministic provider; for tests/demos).
        #[arg(long)]
        mock: bool,
    },
    /// Show the fork lineage: each forked-from source with its counterfactual branches.
    Tree,
    /// Trace lines of a file back to the session/model/turn that wrote them, from the store's
    /// own tool-call records (no git dependency). See docs/features/forge-blame.md.
    Blame {
        /// File to attribute, relative or absolute.
        file: String,
        /// Print the full provenance card for this one 1-based line instead of the whole-file
        /// summary: model, session, timestamp, the user prompt that started the turn, the
        /// assistant's own message, and a `forge replay <session-id>` pointer.
        #[arg(long)]
        line: Option<usize>,
        /// Emit machine-readable JSON instead of the human-readable table.
        #[arg(long)]
        json: bool,
    },
    /// Inspect past assay runs stored in the database.
    Assay {
        #[command(subcommand)]
        sub: AssayCmd,
    },
    /// Run Forge against an evaluation benchmark (e.g. SWE-bench) and emit predictions.
    Bench {
        #[command(subcommand)]
        sub: BenchCmd,
    },
    /// List discovered slash commands + skills (project and user scope) with their descriptions.
    Commands,
    /// Show the auto-discovered model catalog and the mesh's best pick per tier.
    ///
    /// See also: `forge mesh` (why the mesh routes a given prompt the way it does) and
    /// `forge benchmarks` (the measured quality scores behind the picks).
    Models {
        /// Re-ping the currently benched/excluded models and persist the result (clear the ones
        /// that recovered, re-bench the still-dead). Cheap: only touches benched models, not the
        /// whole catalog. Use `--probe --all` to ping every discovered model (costs real money on
        /// paid providers).
        #[arg(long)]
        probe: bool,
        /// With `--probe`, ping EVERY discovered model, not just the benched ones. This calls each
        /// paid model once and can cost a few dollars across a large catalog.
        #[arg(long)]
        all: bool,
        /// Clear all stale model benches (forget every rate-limited/unavailable mark) and exit.
        #[arg(long)]
        clear: bool,
        /// Exclude a model or a whole provider from discovery and routing, then exit. Takes a full
        /// model id (`openrouter::z-ai/glm-5.3`) or a bare provider name (`openrouter`). Writes
        /// `[mesh] disabled` in your user config; the credential is left untouched, so this is the
        /// remedy for a stale key causing failover noise. Reverse it with `--enable`.
        #[arg(long, value_name = "MODEL_OR_PROVIDER")]
        disable: Option<String>,
        /// Remove an entry added by `--disable`, letting the mesh route to it again, then exit.
        #[arg(long, value_name = "MODEL_OR_PROVIDER")]
        enable: Option<String>,
        /// List every entry currently in `[mesh] disabled` (the models and providers switched off
        /// with `--disable` / `forge auth <provider> --disable`), then exit.
        #[arg(long, conflicts_with_all = ["disable", "enable"])]
        disabled: bool,
        /// Print a report card per model: how each one did FOR YOU over the last `--days` days
        /// (calls, share that completed, failed, failed over, median latency and cost, tool-error
        /// rate) beside its benchmark score. Reads only counts from the local store, then exits.
        #[arg(long)]
        report: bool,
        /// With `--report`, limit to sessions in a repository (default: the current directory
        /// when given without a value; omit the flag for all repos).
        #[arg(long, value_name = "PATH", num_args = 0..=1, default_missing_value = ".", requires = "report")]
        repo: Option<String>,
        /// With `--report`, how many trailing days to cover.
        #[arg(long, default_value_t = 30, requires = "report")]
        days: u32,
        /// With `--report`, emit JSON instead of the table.
        #[arg(long, requires = "report")]
        json: bool,
    },
    /// Explain how the mesh routes — classification, scored candidates, quota pressure, the
    /// conservation roll, and the final pick. With a PROMPT, explains that prompt; without one,
    /// shows the per-tier picks + subscription quota overview. `--smoke` verifies a viable pick
    /// for every task tier without sending a model request. `--json` for machine output.
    ///
    /// See also: `forge models` (the discovered catalog + per-tier picks) and
    /// `forge benchmarks` (the measured quality scores the routing is based on).
    Mesh {
        /// The task prompt to explain (quote it). Omit for the per-tier / quota overview.
        prompt: Vec<String>,
        /// Emit the explanation as JSON instead of the formatted view.
        #[arg(long)]
        json: bool,
        /// Verify the actual router has a viable pick for trivial, standard, and complex work.
        /// This is selection-only: it never sends a prompt to a model.
        #[arg(long)]
        smoke: bool,
    },
    /// Show measured model benchmark scores (Artificial Analysis, ADR-0011) and how well they
    /// cover the discovered catalog. No key needed: scores come from the published Forge mirror,
    /// or your own key (ARTIFICIALANALYSIS_API_KEY or `forge auth artificialanalysis`) when set.
    /// `--refresh` forces a re-fetch.
    ///
    /// See also: `forge models` (the discovered catalog + per-tier picks) and `forge mesh`
    /// (how those scores drive routing for a specific prompt).
    Benchmarks {
        #[arg(long)]
        refresh: bool,
        /// Publisher use: fetch the feed with the key in the environment and write the Forge
        /// mirror document to PATH instead of showing scores.
        #[arg(long, hide = true, value_name = "PATH")]
        export_mirror: Option<std::path::PathBuf>,
        /// With `--export-mirror`: the previously published document, to reject a truncated feed.
        #[arg(long, hide = true, value_name = "PATH", requires = "export_mirror")]
        previous: Option<std::path::PathBuf>,
        /// With `--previous`: publish even when the feed holds under half the previous
        /// document's models (the feed legitimately shrank, e.g. AA retired model variants).
        #[arg(long, hide = true, requires = "previous")]
        allow_shrink: bool,
    },
    /// Manage local LLMs (Ollama): detect specs, install/run a Gemma model that fits, list/start.
    Local {
        #[command(subcommand)]
        sub: Option<LocalCmd>,
    },
    /// Diagnose your setup — config, providers/keys, CLI bridges, Ollama, git, terminal — with
    /// actionable fixes. Paste its output into bug reports. Exits non-zero if anything is broken.
    Doctor {
        /// Update outdated agent CLIs (claude, codex, agy) by running each vendor's own updater.
        #[arg(long)]
        fix: bool,
    },
    /// Automatic error reports: see exactly what would be sent, what was sent, switch the mode,
    /// or report a problem yourself. Reports never contain prompts, replies, code, paths or keys.
    Report(crate::report_args::ReportArgs),
    /// Update Forge to the latest release. A standalone binary install (curl/zip) is replaced in
    /// place; Homebrew/cargo installs print the right upgrade command. `--check` only reports.
    Update {
        /// Only check whether a newer release exists; download/replace nothing.
        #[arg(long)]
        check: bool,
        /// Put back the build the last update replaced (a standalone install keeps it beside the
        /// binary as `forge.prev`). Running it again undoes the rollback.
        #[arg(long, conflicts_with = "check")]
        rollback: bool,
    },
    Backup(host::BackupArgs),
    /// Internal: run Forge's tool registry as an MCP server (spawned by the CLI bridge so
    /// claude/codex use Forge's tools under Forge's permission gate). Defaults to stdio; pass
    /// `--transport http --bind <addr>` to serve over streamable-HTTP for remote orchestration
    /// (requires the `FORGE_MCP_SERVE_TOKEN` bearer token).
    #[command(hide = true)]
    McpServe {
        /// Transport to serve on: `stdio` (default) or `http` (streamable-HTTP).
        #[arg(long, default_value = "stdio")]
        transport: ServeTransportArg,
        /// Address to bind when `--transport http` (ignored for stdio).
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
    },
    /// Store a provider API key securely in the OS keyring (reads the key from stdin). Runs ADD by
    /// default — repeat to stack multiple keys that Forge rotates across (multiplies free rate
    /// limits). `--replace` overwrites with a single key, `--list` shows how many are stored,
    /// `--remove` deletes them all (`--remove --key …abcd` deletes just one), `--disable` /
    /// `--enable` switch the provider off/on in the mesh and keep the key.
    Auth {
        /// Provider: anthropic, openai, gemini, groq, nvidia, sambanova, mistral, openrouter,
        /// together, fireworks, perplexity, bedrock, vertex, …, or `xai-oauth` / `codex-oauth`
        /// (subscription OAuth login — no key, reads nothing from stdin; experimental).
        provider: String,
        /// Delete all stored keys for this provider instead of setting one. For `xai-oauth` /
        /// `codex-oauth`: bare `--remove` signs out every account; pair with `--account <id>` to
        /// remove one.
        #[arg(long, conflicts_with_all = ["list", "replace", "disable", "enable"])]
        remove: bool,
        /// With `--remove`: delete only the stored key ending in this masked suffix (the `…abcd`
        /// from `--list`; at least 4 characters) and keep the others in rotation.
        #[arg(long, value_name = "SUFFIX", requires = "remove")]
        key: Option<String>,
        /// Stop the mesh routing to this provider without deleting its key (undo: `--enable`).
        #[arg(long, conflicts_with_all = ["list", "replace", "enable"])]
        disable: bool,
        /// Let the mesh route to this provider again after `--disable`.
        #[arg(long, conflicts_with_all = ["list", "replace"])]
        enable: bool,
        /// Show how many keys are stored for this provider (masked), don't read a new one. For
        /// `xai-oauth` / `codex-oauth`, lists every signed-in account and which one is active.
        #[arg(long, conflicts_with = "replace")]
        list: bool,
        /// Replace all stored keys with the single key read from stdin (instead of appending).
        /// Ignored for OAuth providers.
        #[arg(long)]
        replace: bool,
        /// OAuth providers only: force RFC 8628 device authorization when advertised.
        #[arg(long)]
        device: bool,
        /// OAuth providers only: use pasted redirect (or read it from stdin when no value is given).
        #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "REDIRECT")]
        paste: Option<String>,
        /// OAuth providers only: target account id for `--switch` / `--remove`.
        #[arg(long)]
        account: Option<String>,
        /// OAuth providers only: switch the active account to `--account <id>` instead of logging in.
        #[arg(long)]
        switch: bool,
    },
    /// Manage custom OpenAI-compatible providers (LM Studio, vLLM, llama.cpp, proxies, …): register
    /// a runtime endpoint, list providers, or remove one. Complements `forge auth` (which stores
    /// keys); this declares the endpoint itself.
    Provider {
        #[command(subcommand)]
        cmd: ProviderCmd,
    },
    /// Guided first-run setup: enable providers (enter API keys), declare which subscription plan
    /// backs each installed CLI bridge, and optionally install a local LLM that fits this machine.
    Setup,
    /// Alias for `setup` (kept for muscle memory) — runs the same guided setup.
    Init,
    /// Connect to the configured MCP servers and show their status (or one server's tools, or
    /// import a Claude-Code `.mcp.json`).
    Mcp {
        #[command(subcommand)]
        cmd: Option<McpCmd>,
    },
    /// Auto-memory — durable facts Forge remembers across sessions, scoped to this project (or
    /// `--global`). No subcommand lists them; otherwise add/search/remove/clear.
    Memory {
        #[command(subcommand)]
        cmd: Option<MemoryCmd>,
        /// Operate on the global scope instead of this project.
        #[arg(long, global = true)]
        global: bool,
    },
    #[command(subcommand, about = "Attach Forge to a logged-in browser")]
    Browser(crate::browser_args::BrowserOp),
    /// Pull requests Forge is watching. `forge prs queue` shows the merge queue: which PR lands
    /// next, which wait behind it, and which were handed back to their session. Needs the daemon.
    Prs {
        #[command(subcommand)]
        op: PrsOp,
    },
    /// Git worktrees — what they cost on disk, and reclaiming the ones that are safe to remove.
    Worktree {
        #[command(subcommand)]
        op: WorktreeOp,
    },
    /// Lattice — native code-intelligence graph (tree-sitter + SQLite). Build it, then query.
    Lattice {
        #[command(subcommand)]
        op: LatticeOp,
    },
    /// Continue ONE conversation in the other tool: Claude Code <-> Forge, in both directions,
    /// repeatedly, without duplicating or losing history. Run in a project directory with no
    /// arguments after leaving either tool, and the conversation reopens in the other.
    ///
    /// Examples:
    ///   forge switch                      # the newest session here, opened in the other tool
    ///   forge switch <id> --to claude     # a Forge session, resumed in Claude Code
    ///   forge switch <id> --dry-run       # say what would happen, write nothing
    Switch(SwitchArgs),
    /// Import commands + skills from another AI CLI into Forge's scopes.
    Import {
        #[command(subcommand)]
        source: ImportSource,
    },
    /// Git integration helpers (co-author hook installation, etc.).
    Git {
        #[command(subcommand)]
        cmd: GitCmd,
    },
    /// Natural-language shell: describe what you want to know in plain English and Forge
    /// runs the right shell commands, then explains the results.
    ///
    /// Examples:
    ///   forge nl "what changed performance-wise since last week"
    ///   forge nl "which tests are slowest"
    ///   forge nl "show disk usage by directory"
    Nl {
        /// Your question in plain English.
        query: Vec<String>,
        /// Override the permission mode for this run.
        #[arg(long, value_enum)]
        mode: Option<Mode>,
    },
    /// Manage Forge skills.
    Skill {
        #[command(subcommand)]
        sub: SkillCmd,
    },
    /// Copy a full Forge install (config, skills, MCP, model metadata; optionally keys + history)
    /// to another machine. The bundle is a directory — move it with scp -r / rsync / USB.
    Migrate {
        #[command(subcommand)]
        cmd: MigrateCmd,
    },
    /// Manage Forge plugins (skill packs). Alias: `plugins`.
    ///
    /// Forge uses skills as its plugin model. `forge plugin install` accepts GitHub repositories,
    /// Git URLs, and packages from registered marketplaces; `list` shows installed packs and
    /// configured marketplaces.
    #[command(alias = "plugins")]
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
    /// Enable or disable Forge's self-MCP mode: a sub-Forge session started as an MCP server
    /// so the agent can call `forge_chat` / `forge_assay` as native tools (self-driving mode).
    #[command(name = "self")]
    SelfMcp {
        #[command(subcommand)]
        action: SelfMcpAction,
    },
    /// The repository's own CI, run locally: `forge ci plan` lists what would run (and what is
    /// skipped, with the reason), `forge ci run` runs it. Overrides live in `.forge/ci.toml`.
    Ci(ci::CiArgs),
    /// The project's scratchpad and to-do list: `forge notes`, `add`, `done`, `rm`, `pad`. The
    /// same notes the desktop, web and mobile Notes surface and the TUI `/notes` overlay edit.
    Notes {
        #[command(subcommand)]
        cmd: Option<NotesCmd>,
    },
    /// Register/list/remove recurring tasks that fire `forge run` on a native OS timer (systemd
    /// on Linux, launchd on macOS, Task Scheduler on Windows) — the headless analog to
    /// `/loop`/`/goal`. With no subcommand, lists registered schedules.
    Schedule {
        #[command(subcommand)]
        cmd: Option<ScheduleCmd>,
    },
    /// Install/control `forge serve` as an opt-in, always-on user-level background service
    /// (systemd `--user` on Linux, a launchd agent on macOS, a logon scheduled task on Windows).
    /// Unlike `forge schedule` (fires one-shot ticks), this supervises one long-lived `forge
    /// serve` process: it restarts on crash and (Linux/macOS) at login.
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// The overnight autopilot: queue big tasks, drain them headless (`run`), read the digest
    /// (`report`). Each drained task runs in its own isolated git worktree, budget-capped and
    /// optionally assay-gated, and leaves a review-ready `autopilot/<slug>` branch. With no
    /// subcommand, lists the queue.
    Queue {
        #[command(subcommand)]
        cmd: Option<QueueCmd>,
    },
    /// Inspect `/goal` runs recorded by the daemon. `forge goal show [SESSION]` prints the
    /// validation contract table (assertion, pass/fail, proof) of a `--contract` goal.
    Goal {
        #[command(subcommand)]
        cmd: GoalCmd,
    },
    /// The model scoreboard for this repo: wins/losses and the resulting routing boost per
    /// model, learned from `/duel` arenas and `forge queue run --shadow` passes.
    Scoreboard,
    /// Usage statistics from the local store. `forge stats cache [--session [ID]]`: prompt-cache
    /// hit rate per model and the cause of each miss.
    Stats {
        #[command(subcommand)]
        cmd: StatsCmd,
    },

    /// How turns ended: counts by end reason and the last turns that did not finish
    /// (`final_answer`, `stalled`, `provider_error`, `interrupted`, ...). `--backfill` classifies
    /// history from before turns were recorded; it prints unless `--write` is given.
    Turns {
        /// Look back this far (`7d`, `12h`, `30m`).
        #[arg(long, default_value = "7d")]
        since: String,
        /// Only this session (id or unique prefix).
        #[arg(long)]
        session: Option<String>,
        /// How many unfinished turns to list.
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
        /// Classify historical turns from the transcript (shape only).
        #[arg(long)]
        backfill: bool,
        /// With `--backfill`: store the result instead of printing it.
        #[arg(long, requires = "backfill")]
        write: bool,
    },

    /// A 2-minute guided tour of Forge — what it does and the commands to try, no API keys
    /// needed. `--demo` also runs a real offline turn (mock model) in a scratch directory so
    /// you can watch the loop work.
    Tour {
        /// Run a live offline demo turn (mock model) in a scratch directory.
        #[arg(long)]
        demo: bool,
    },
    /// Trust the current project (or PATH): load its `.forge/` hooks, MCP servers, permission
    /// mode and allow rules. Until then Forge applies only a project's restrictive and cosmetic
    /// settings. `--revoke` forgets the trust; `--list` shows every trusted project.
    Trust {
        /// Project directory (defaults to the current directory).
        path: Option<std::path::PathBuf>,
        /// Stop trusting the project.
        #[arg(long, conflicts_with = "list")]
        revoke: bool,
        /// List trusted projects.
        #[arg(long)]
        list: bool,
    },
    /// Local whisper.cpp speech-to-text (voice.md, V1) — transcribe an audio file, or
    /// pre-download a model.
    Voice {
        #[command(subcommand)]
        op: VoiceOp,
    },
}

#[derive(Subcommand)]
pub(crate) enum VoiceOp {
    /// Transcribe an audio file (wav/m4a/aac/mp4) to text on stdout. Downloads the model on
    /// first use (progress on stderr).
    Transcribe {
        /// Path to the audio file.
        file: String,
        /// Language code (e.g. `en`, `nl`) — overrides `[voice] language` for this run. Omit (or
        /// `auto`) to auto-detect.
        #[arg(long)]
        language: Option<String>,
        /// Model size: tiny, base, small, or medium — overrides `[voice] model` for this run.
        #[arg(long)]
        model: Option<String>,
    },
    /// Pre-download a whisper model so the first real transcription isn't slowed by the fetch.
    Setup {
        /// Model size: tiny, base, small, or medium (default: `[voice] model`, else `base`).
        #[arg(long)]
        model: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum MigrateCmd {
    /// Write the install into a DEST.tar.gz bundle (config + skills + MCP + model metadata).
    ///
    /// Examples:
    ///   forge migrate export ./forge-bundle
    ///   forge migrate export ./forge-bundle --include-keys --include-sessions
    Export {
        /// Destination path; `.tar.gz` is appended when missing.
        dest: std::path::PathBuf,
        /// Also bundle API keys — WRITTEN IN PLAINTEXT. Move + delete the bundle carefully.
        #[arg(long)]
        include_keys: bool,
        /// Also bundle full session history + usage (the whole db). Off by default (private/large).
        #[arg(long)]
        include_sessions: bool,
    },
    /// Restore an install from a bundle (.tar.gz or directory) SRC produced by `export`.
    ///
    /// Example:  forge migrate import ./forge-bundle
    Import {
        /// Bundle directory to restore from.
        src: std::path::PathBuf,
        /// Replace an existing session db instead of preserving it (default keeps your history).
        #[arg(long)]
        force: bool,
    },
    /// Export then copy to TARGET over SSH and run the remote import (forge must be on the remote).
    ///
    /// Example:  forge migrate push me@server --include-keys
    Push {
        /// SSH target, e.g. `user@host`.
        target: String,
        /// Include API keys (PLAINTEXT in transit/temp). See `export --include-keys`.
        #[arg(long)]
        include_keys: bool,
        /// Include full session history + usage.
        #[arg(long)]
        include_sessions: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum SelfMcpAction {
    /// Enable self-MCP: Forge starts a sub-Forge agent as an MCP server at session startup,
    /// making forge_chat / forge_assay / forge_interrupt available as tools.
    Enable,
    /// Disable self-MCP: stop injecting the sub-Forge MCP server at session startup.
    Disable,
    /// Show whether self-MCP is currently enabled.
    Status,
}

#[derive(Subcommand)]
pub(crate) enum MemoryCmd {
    /// Add a memory by hand.
    Add {
        /// The fact to remember.
        text: Vec<String>,
        /// Kind: preference | decision | fact | reference.
        #[arg(long, default_value = "fact")]
        kind: String,
    },
    /// Search memories by keyword.
    Search {
        /// Query words.
        query: Vec<String>,
    },
    /// Remove one memory by id.
    Rm {
        /// Memory id (from `forge memory`).
        id: String,
    },
    /// Delete every memory in the scope.
    Clear,
}

#[derive(Subcommand)]
pub(crate) enum ServiceCmd {
    /// Install and start a user-level background service running `forge serve`. Exposure
    /// defaults to `--lan` (same default as `forge serve` itself) when none of
    /// `--tunnel`/`--lan`/`--local` is given.
    Install {
        /// Bind loopback and open a public tunnel (cloudflared/ngrok) — passed through to
        /// `forge serve --tunnel`.
        #[arg(long, conflicts_with_all = ["lan", "local", "anywhere"])]
        tunnel: bool,
        /// Deprecated alias for `--tunnel`; managed Forge Anywhere uses `forge anywhere` and
        /// needs no exposure flag at all.
        #[arg(long, hide = true, conflicts_with_all = ["lan", "local", "tunnel"])]
        anywhere: bool,
        /// Bind the LAN with self-signed HTTPS. This is already the default; accepted for
        /// symmetry with `forge serve --lan`.
        #[arg(long, conflicts_with_all = ["tunnel", "anywhere", "local"])]
        lan: bool,
        /// Bind loopback only (control from this machine) — passed through to
        /// `forge serve --local`.
        #[arg(long, conflicts_with_all = ["tunnel", "anywhere", "lan"])]
        local: bool,
        /// Listen port. Defaults to `[remote] port` from config, else 7420 — same resolution as
        /// `forge serve --port`. The resolved value is baked into the installed unit.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Stop and remove the background service.
    Uninstall,
    /// Report whether the service is installed, running, and whether its port responds.
    Status {
        /// Port to probe with a TCP connect. Defaults to `[remote] port` from config, else 7420
        /// — override this if the service was installed with a non-default `--port`.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Start the installed service without reinstalling it.
    Start,
    /// Stop the installed service without uninstalling it.
    Stop,
    /// Restart the installed service.
    Restart,
    Logs(host::LogsArgs),
    /// Emit the daemon-failure notification. Invoked by the unit's `OnFailure=`, not by hand.
    #[command(hide = true)]
    Alert,
}

#[path = "args/import.rs"]
pub(crate) mod import;
pub(crate) use import::ImportSource;

#[path = "args/mcp.rs"]
pub(crate) mod mcp;
#[allow(unused_imports)] // used by the binary, not the completions facade
pub(crate) use mcp::{ControlCmd, McpCmd, ServeTransportArg};

#[path = "args/plugins.rs"]
pub(crate) mod plugins;
pub(crate) use plugins::PluginCmd;

#[path = "args/switch.rs"]
pub(crate) mod switch;
pub(crate) use switch::SwitchArgs;

/// Output format for `forge run`. `text` is the human line renderer; `stream-json` emits NDJSON
/// events mirroring Claude Code's `--output-format stream-json` so tools can embed Forge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum OutputFormat {
    Text,
    #[value(name = "stream-json")]
    StreamJson,
    /// One final Claude-Code-shaped `result` object (`claude -p --output-format json`).
    Json,
}

impl OutputFormat {
    /// Machine-readable formats own stdout: no TUI, no heartbeat, no fleet hand-off.
    pub(crate) fn is_machine(self) -> bool {
        !matches!(self, OutputFormat::Text)
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Mode {
    #[value(alias = "ask")]
    Default,
    #[value(alias = "auto-edit", alias = "autoedit")]
    AcceptEdits,
    #[value(alias = "full")]
    Bypass,
    #[value(alias = "read-only", alias = "readonly")]
    Plan,
    /// Proceed on safe actions, ask only for risky ones (destructive shell, writes outside the
    /// workspace, network uploads, credential access).
    Auto,
}

impl From<Mode> for forge_types::PermissionMode {
    fn from(m: Mode) -> Self {
        match m {
            Mode::Default => forge_types::PermissionMode::Default,
            Mode::AcceptEdits => forge_types::PermissionMode::AcceptEdits,
            Mode::Bypass => forge_types::PermissionMode::Bypass,
            Mode::Plan => forge_types::PermissionMode::Plan,
            Mode::Auto => forge_types::PermissionMode::Auto,
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum GoalCmd {
    /// Print a goal's state and its validation contract: each assertion, pass or fail, and the
    /// proof (the tail of the check's output). Without a session, the newest goal on record.
    Show {
        /// Session id or unique prefix.
        session: Option<String>,
        /// Print the stored record as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[path = "args/dispatch.rs"]
pub(crate) mod dispatch;
#[allow(unused_imports)] // used by the binary, not the completions facade
pub(crate) use dispatch::{DispatchCmd, DispatchModeArg};

#[path = "args/skill.rs"]
pub(crate) mod skill;
#[allow(unused_imports)] // used by the binary, not the completions facade
pub(crate) use skill::{ExportScope, SkillCmd};

#[path = "args/vcs.rs"]
pub(crate) mod vcs;
#[allow(unused_imports)] // used by the binary, not the completions facade
pub(crate) use vcs::{GitCmd, PrsOp, QueueAction, QueueTarget, ReviewArgs, WorktreeOp};

#[path = "args/lattice.rs"]
pub(crate) mod lattice;
pub(crate) use lattice::LatticeOp;

#[path = "args/queue.rs"]
pub(crate) mod queue;
pub(crate) use queue::QueueCmd;
