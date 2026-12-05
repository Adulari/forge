//! The `forge` binary: parse arguments, load config, wire the subsystems behind their
//! traits, and drive one agent turn. This is the thin composition root (ADR-0002).

use std::io::IsTerminal;

use clap::Parser;

use forge_core::Session;
use forge_provider::DispatchProvider;
use forge_store::Store;
use forge_types::TaskTier;

pub(crate) use cli::args::anywhere::{ShareExpiry, SyncCmd};
pub(crate) use cli::args::host::BackupArgs;
pub(crate) use cli::args::mcp::{McpSyncTarget, McpTransportArg};
pub(crate) use cli::args::plugins::PluginMarketplaceCmd;
pub(crate) use cli::args::{
    AnywhereCmd, AssayCmd, AssayFormat, BenchCmd, Cli, Command, ControlCmd, ExportScope,
    FailOnSeverity, GitCmd, GoalCmd, HostCmd, ImportSource, LatticeOp, LocalCmd, McpCmd, Mode,
    OutputFormat, PluginCmd, ProviderCmd, QueueCmd, ScheduleCmd, Scope, SelfMcpAction, ServiceCmd,
    SkillCmd, VoiceOp,
};
pub(crate) use cli::commands::assay::{assay_cmd, spawn_assay};
pub(crate) use cli::commands::blame::blame_cmd;
pub(crate) use cli::commands::git::{git_cmd, maybe_install_git_hook};
pub(crate) use cli::commands::import::import_cmd;
pub(crate) use cli::commands::lattice::lattice_cmd;
pub(crate) use cli::commands::local::{
    auth, auth_codex_oauth, auth_xai_oauth, local_cmd, maybe_autostart_local, provider_label,
};
pub(crate) use cli::commands::mcp::{mcp_cmd, plugin_cmd};
pub(crate) use cli::commands::memory::memory_cmd;
pub(crate) use cli::commands::migrate::migrate_cmd;
pub(crate) use cli::commands::models::{
    benchmarks_cmd, build_provider_and_router, discover_catalog, mesh_explain, models,
    read_cached_catalog, spawn_catalog_refresh,
};
pub(crate) use cli::commands::provider::provider_cmd;
pub(crate) use cli::commands::queue::{queue_cmd, scoreboard_cmd};
pub(crate) use cli::commands::replay::{
    fork_cmd, open_store, replay_cmd, replay_rerun_cmd, replay_search_cmd, resolve_resume_mode,
    resolve_session, sessions, store_path, tree_cmd, ResumeMode,
};
pub(crate) use cli::commands::run::{
    build_session, chat, fmt_age, nl_cmd, run, session_title, DoneGuard,
};
pub(crate) use cli::commands::schedule::schedule_cmd;
pub(crate) use cli::commands::self_mcp::self_mcp_cmd;
pub(crate) use cli::commands::service::service_cmd;
pub(crate) use cli::commands::sessions_delete::sessions_delete_cmd;
pub(crate) use cli::commands::skill::{commands_cmd, skill_cmd};
pub(crate) use cli::commands::stats::stats_cmd;
pub(crate) use cli::commands::tour::tour_cmd;
pub(crate) use cli::commands::turns::turns_cmd;
pub(crate) use cli::commands::voice::voice_cmd;

mod alloc_policy;
mod anywhere;
mod api_serve;
mod apns;
mod apns_e2e;
mod assay_output;
mod attach;
mod attach_paths;
mod balance;
mod bench;
mod benchmarks;
mod blame;
mod board;
mod bridge_stats;
mod brief_client;
#[path = "cli/browser_args.rs"]
mod browser_args;
mod ci_run;
mod cli;
mod clipboard_image;
mod context_windows;
mod control_http;
mod control_settings;
mod daemon_cwd;
mod daemon_failing;
mod doctor;
mod doctor_agents;
mod doctor_daemon;
mod doctor_environment;
mod doctor_health;
mod doctor_providers;
mod first_run;
mod fleet_peers;
mod host_add;
mod host_caps;
mod host_lock;
mod host_pressure;
mod host_reclaim;
mod hosts;
mod ide_host;
mod image_input;
pub(crate) mod live_observer;
mod local;
mod log_filter;
mod login_path;
mod mcp_agent;
mod mcp_control;
mod mcp_serve;
mod mentions;
mod model_report;
mod onboarding;
mod open_pr_hooks;
#[cfg(test)]
mod outage_e2e;
mod ports;
mod power;
mod preview;
mod push;
mod push_tool;
mod remote;
mod replay;
#[path = "cli/report_args.rs"]
mod report_args;
mod reporting;
mod serve;
mod serve_access;
mod serve_account_sync;
mod serve_actions;
mod serve_agent_installs;
mod serve_agents;
mod serve_brief;
mod serve_claude_link;
mod serve_clients;
mod serve_clients_cli;
mod serve_control;
mod serve_crews;
mod serve_custody;
mod serve_diagnostics;
mod serve_dispatch;
mod serve_drain;
mod serve_fleet_ws;
mod serve_fork_move;
mod serve_git;
#[cfg(test)]
mod serve_going_away;
mod serve_history;
mod serve_history_search;
mod serve_hosts;
mod serve_ide;
mod serve_import;
mod serve_input_gate;
mod serve_issues;
mod serve_keybindings;
mod serve_lifecycle;
mod serve_media;
mod serve_merge_queue;
mod serve_notes;
mod serve_onboarding;
mod serve_pairing;
mod serve_ports;
mod serve_pr;
mod serve_pr_review;
mod serve_pr_watch;
mod serve_project_actions;
mod serve_project_ops;
mod serve_push_owners;
mod serve_push_routes;
mod serve_recovery;
mod serve_relay;
mod serve_restart_redrive;
mod serve_revoke;
mod serve_schedules;
mod serve_ship_caps;
mod serve_skills;
mod serve_skills_confine;
mod serve_spend;
mod serve_terminal;
mod serve_terminal_util;
mod serve_turns;
mod serve_update;
mod serve_workspace;
mod serve_workspace_pdf;
mod serve_worktree_start;
mod session_delete;
mod startup_trace;
mod telemetry;
mod terminal_owner;
mod timefmt;
mod update;
mod update_auto;
mod update_check;
mod update_feed;
mod update_rollback;
mod update_state;
mod voice;

/// Env var carrying the current subagent nesting depth across the process boundary (forge →
/// claude/codex → `forge mcp-serve`). mcp-serve advertises `spawn_agents` only while
/// `depth <= max_depth`, and bumps it for any children it spawns (RFC subagent-orchestration 3c).
pub(crate) const FORGE_SUBAGENT_DEPTH_ENV: &str = "FORGE_SUBAGENT_DEPTH";

/// Where diagnostic logs go. On an interactive terminal we must NEVER write to stderr — the
/// inline TUI shares the screen, and a library log (e.g. genai dumping a 429 body via
/// `tracing::error!`) would shred the display. There, logs go to a file; otherwise stderr.
#[derive(Debug, PartialEq, Eq)]
enum LogTarget {
    Stderr,
    File,
}

fn log_target(interactive: bool) -> LogTarget {
    if interactive {
        LogTarget::File
    } else {
        LogTarget::Stderr
    }
}

/// Install the tracing subscriber. Interactive → a log file under `.forge/` (so nothing ever
/// leaks onto the TUI); non-interactive (pipe/CI) → stderr as before. Default level is `warn`
/// unless `RUST_LOG` overrides.
fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(log_filter::DEFAULT_LOG_FILTER));
    match log_target(std::io::stdout().is_terminal()) {
        LogTarget::Stderr => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .init();
        }
        LogTarget::File => {
            let _ = std::fs::create_dir_all(".forge");
            // `.forge/` also holds files a project commits (config, skills, commands), so ignore
            // only the runtime state, and never touch an ignore file the project already has.
            if !std::path::Path::new(".forge/.gitignore").exists() {
                let _ = std::fs::write(
                    ".forge/.gitignore",
                    "# Forge runtime state; safe to edit.\n.gitignore\nforge.log\n",
                );
            }
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(".forge/forge.log")
            {
                Ok(file) => tracing_subscriber::fmt()
                    .with_env_filter(filter)
                    .with_ansi(false)
                    .with_writer(move || file.try_clone().expect("clone forge.log handle"))
                    .init(),
                // Can't open the log file → stay silent rather than corrupt the TUI.
                Err(_) => tracing_subscriber::fmt()
                    .with_env_filter(EnvFilter::new("off"))
                    .init(),
            }
        }
    }
}

fn main() {
    startup_trace::begin();
    // Before the runtime (and so before any second thread): `set_var` is only sound while this is
    // the sole thread. Logged later, once tracing exists.
    let login_path_added = login_path::hydrate_for_daemon();
    exit_quietly_on_broken_pipe();
    alloc_policy::init();
    #[cfg(unix)]
    // SAFETY: single-threaded here; ignoring SIGXFSZ turns an `ulimit -f` overrun into an ordinary
    // write error instead of a core-dumping kill.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
    // Parsing the clap command tree needs a ~1.7 MiB frame in a debug build (measured on
    // `Command::augment_subcommands`), and Windows gives the main thread 1 MiB, so the real work
    // runs on a thread whose stack is explicit instead of the platform's default.
    let worker = std::thread::Builder::new()
        .name("forge-main".into())
        .stack_size(MAIN_STACK_BYTES)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("build the tokio runtime")
                .block_on(run_cli(login_path_added));
        })
        .expect("spawn the main worker thread");
    // Re-raising keeps a panic's exit status (101) and the panic hook output the same as before.
    if let Err(panic) = worker.join() {
        std::panic::resume_unwind(panic);
    }
}

pub(crate) const MAIN_STACK_BYTES: usize = 16 * 1024 * 1024;

/// How a failed write to stdout/stderr ends the process, from the text of the panic `print!` raises.
#[derive(Debug, PartialEq, Eq)]
enum StdioFailure {
    /// The reader went away (`forge mcp tools | head`): exit like other Unix CLIs, silently.
    BrokenPipe,
    /// Anything else (`> /dev/full`, a closed descriptor): one line instead of a panic report.
    Other(String),
}

fn classify_stdio_panic(text: &str) -> Option<StdioFailure> {
    let detail = text.split_once("failed printing to std")?.1;
    Some(if detail.contains("Broken pipe") {
        StdioFailure::BrokenPipe
    } else {
        StdioFailure::Other(format!("failed writing to std{detail}"))
    })
}

/// Whether `error` is, at any depth, a write to a reader that has gone away.
fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

/// `forge run | head` closes stdout early; `println!` then panics. Exit like other Unix CLIs
/// (128 + SIGPIPE) instead of printing a panic and exiting 101. Installed here rather than by
/// resetting SIGPIPE so the daemon and chat keep ignoring the signal.
fn exit_quietly_on_broken_pipe() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let text = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or_default();
        match classify_stdio_panic(text) {
            Some(StdioFailure::BrokenPipe) => std::process::exit(141),
            Some(StdioFailure::Other(message)) => {
                use std::io::Write as _;
                // stderr may be the broken stream, so this write cannot be allowed to panic.
                let _ = writeln!(std::io::stderr(), "error: {message}");
                std::process::exit(1);
            }
            None => default_hook(info),
        }
    }));
}

async fn run_cli(login_path_added: Vec<String>) {
    init_tracing();
    startup_trace::mark("runtime + tracing up");
    startup_trace::sample_memory_at_start();
    if !login_path_added.is_empty() {
        tracing::info!(added = ?login_path_added, "PATH extended from the login shell");
    }

    let cli = Cli::parse();
    startup_trace::mark("args parsed");
    let Some(command) = cli.command.or_else(first_run::bare_command) else {
        return;
    };
    {
        let config = forge_config::load().ok();
        if let Some(config) = &config {
            // Resolved once, so every terminal surface (and the startup error below) shares it.
            forge_tui::theme::init(&config.tui);
            forge_tools::set_attach_endpoint(config.browser.endpoint());
            forge_tools::set_browser_permissions(
                config.browser.allow_eval,
                config.browser.allow_cookie_access,
            );
            forge_tools::set_harness(&config.harness);
            preview::install(config);
        }
        open_pr_hooks::install(config.as_ref());
    }
    startup_trace::mark("config + theme + hooks");
    cli::commands::trust::startup_trust_gate(&command);
    startup_trace::mark("trust gate");
    push_tool::install_local_sink();
    reporting::start(&command);
    let telemetry_run = telemetry::start(&command);
    startup_trace::mark("telemetry start");
    if telemetry_run.show_notice() && std::io::stdout().is_terminal() {
        println!(
            "note: Forge sends anonymous usage counts (never code, prompts, paths, or device IDs)\n\
             and, when it crashes or hits an internal error, a scrubbed error report (never your\n\
             prompts, replies, code, paths or keys; see `forge report --show-last`).\n\
             Disable with `[telemetry] enabled = false` / `DO_NOT_TRACK=1` and `forge report --mode off`\n\
             / `FORGE_NO_REPORTS=1`."
        );
    }
    let serving = matches!(&command, Command::Serve { cmd: None, .. });
    let result = cli::dispatch::dispatch(command).await;
    telemetry::finish(telemetry_run, result.is_ok());
    if let Err(e) = &result {
        reporting::report_top_level(e);
    }
    reporting::finish();
    if let Err(e) = result {
        if is_broken_pipe(&e) {
            std::process::exit(141);
        }
        if serving {
            daemon_failing::record_failure(&format!("{e:#}"), Some(exit_code_for(&e)));
        }
        print_top_level_error(&e);
        std::process::exit(exit_code_for(&e));
    }
}

/// `EX_CONFIG` from sysexits(3): the invocation cannot succeed as configured, so retrying it
/// unchanged is pointless.
///
/// This exists for supervisors. `forge serve` runs under a unit whose drop-in sets
/// `StartLimitIntervalSec=0` — deliberately, so a daemon whose tunnel or network is down retries
/// forever instead of giving up. That is right for a transient failure and wrong for a permanent
/// one: on 2026-08-07 a store the binary could not open (schema newer than it supports) produced
/// **632 consecutive restarts**, roughly one every ten seconds, with Anywhere down throughout and
/// nothing reporting it. Retrying could never have fixed it.
///
/// Returning a distinct code lets the unit say `RestartPreventExitStatus=78`, so a permanent
/// failure stops the service and shows up as `failed` — visible — while network resilience is
/// untouched.
fn exit_code_for(e: &anyhow::Error) -> i32 {
    const EX_CONFIG: i32 = 78;
    // A config file that does not parse (or fails validation) stays that way until someone edits
    // it, so a restart loop only hides the one-line cause in the journal.
    let bad_config = e.chain().any(|c| {
        c.downcast_ref::<forge_config::ConfigError>()
            .is_some_and(|c| {
                matches!(
                    c,
                    forge_config::ConfigError::Load(_) | forge_config::ConfigError::Invalid(_)
                )
            })
    });
    if bad_config
        || e.chain().any(|c| {
            c.downcast_ref::<forge_store::StoreError>()
                .is_some_and(|s| matches!(s, forge_store::StoreError::SchemaTooNew { .. }))
        })
    {
        EX_CONFIG
    } else {
        1
    }
}

/// Print a top-level error as a readable one-liner (Display + a compact cause chain) instead of the
/// raw multi-line Debug anyhow dump, followed by a single next-step hint. Config/provider failures
/// point at `forge doctor`.
fn print_top_level_error(e: &anyhow::Error) {
    let causes: Vec<String> = e.chain().skip(1).map(|c| c.to_string()).collect();
    let colored = std::io::stderr().is_terminal();
    eprintln!(
        "{}",
        forge_tui::theme::render_error(&format!("{e}"), &causes, error_next_step(e), colored)
    );
}

/// One-line next-step hint for a failed command. Provider/config/auth failures get the `forge
/// doctor` pointer; anything else gets a generic detail hint.
fn error_next_step(e: &anyhow::Error) -> &'static str {
    // A store written by a NEWER build is the one failure that has repeatedly taken this machine
    // down — most recently 632 consecutive restarts with Anywhere dark throughout — and the generic
    // hint below is useless for it: `forge doctor` and `RUST_LOG=debug` do not tell you the remedy
    // is a newer binary. Five recoveries have instead gone through someone being told, out of band,
    // to hand-write `PRAGMA user_version`. Say the supported remedy in the output instead.
    //
    // Matched by downcast, not by substring on the message, so rewording the Display text cannot
    // silently drop this back to the generic branch. Deliberately does NOT suggest rewriting
    // user_version: that tells SQLite the file is older than it is, and is only safe when every
    // migration in between was additive — a judgement this hint cannot make for the user.
    if e.chain().any(|c| {
        c.downcast_ref::<forge_store::StoreError>()
            .is_some_and(|s| matches!(s, forge_store::StoreError::SchemaTooNew { .. }))
    }) {
        return "this store was written by a newer Forge — install a build at least that new (`forge update`); `forge doctor` reports the store path and both schema versions";
    }
    if e.chain().any(|c| {
        c.downcast_ref::<forge_core::CoreError>()
            .is_some_and(|core| matches!(core, forge_core::CoreError::ProviderDown { .. }))
    }) {
        return "the provider is down, not misconfigured: send `continue` in this session once it is back, or raise mesh.outage_wait_secs to wait longer";
    }
    if e.to_string().starts_with("the run did not finish") {
        return "the session is kept: send `continue` to pick it up where it stopped";
    }
    let text = e
        .chain()
        .map(|c| c.to_string().to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let config_or_provider = [
        "api key",
        "provider",
        "config",
        "no usable model",
        "auth",
        "model",
    ]
    .iter()
    .any(|k| text.contains(k));
    if config_or_provider {
        "run `forge doctor` to check your provider keys + config"
    } else {
        "run `forge doctor` for a health check, or re-run with RUST_LOG=debug for detail"
    }
}

#[cfg(test)]
mod error_hint_tests {
    use super::{error_next_step, exit_code_for};

    fn schema_too_new() -> anyhow::Error {
        anyhow::Error::new(forge_store::StoreError::SchemaTooNew {
            found: 26,
            supported: 25,
        })
    }

    /// The failure that produced 632 restarts must name its actual remedy. Before this, it fell
    /// through to the generic `RUST_LOG=debug` hint, which points nowhere useful.
    #[test]
    fn a_store_from_a_newer_build_points_at_upgrading_the_binary() {
        let hint = error_next_step(&schema_too_new());
        assert!(hint.contains("forge update"), "got: {hint}");
        assert!(!hint.contains("RUST_LOG"), "got the generic hint: {hint}");
    }

    /// It must survive being wrapped, because that is how it actually arrives — the store error
    /// reaches the top level as a cause under `opening session store`, not as the head of the chain.
    #[test]
    fn the_hint_survives_a_wrapped_cause_chain() {
        let wrapped = schema_too_new().context("opening session store");
        assert!(error_next_step(&wrapped).contains("forge update"));
        assert_eq!(
            exit_code_for(&wrapped),
            78,
            "must stay EX_CONFIG when wrapped"
        );
    }

    /// Never suggest rewriting `user_version`: it is only safe when every migration in between was
    /// additive, which this hint cannot determine. Pinned so nobody adds it as a convenience.
    #[test]
    fn the_hint_does_not_suggest_hand_writing_the_pragma() {
        let hint = error_next_step(&schema_too_new());
        assert!(!hint.contains("PRAGMA"), "got: {hint}");
        assert!(!hint.contains("user_version"), "got: {hint}");
    }

    #[test]
    fn a_provider_that_stayed_down_gets_the_wait_advice_not_the_key_check() {
        let down = anyhow::Error::new(forge_core::CoreError::ProviderDown {
            model: "drill::flash".into(),
            message: "drill::flash: provider still down after 15s".into(),
        })
        .context("running agent turn");
        let hint = error_next_step(&down);
        assert!(
            hint.contains("continue") && hint.contains("outage_wait_secs"),
            "{hint}"
        );
        assert!(!hint.contains("provider keys"), "{hint}");
    }

    /// The pre-existing branches must be untouched by the early return.
    /// A corrupt config.toml reaches the top level as `loading Forge configuration` over a
    /// figment error; it must be a permanent failure so `RestartPreventExitStatus=78` stops the loop.
    #[test]
    fn a_config_that_does_not_parse_is_a_permanent_failure() {
        let dir = std::env::temp_dir().join(format!("forge-badcfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[mesh]\nfast = = 1\n").unwrap();
        let err = forge_config::ConfigError::from(
            figment::Figment::new()
                .merge(<figment::providers::Toml as figment::providers::Format>::file_exact(&path))
                .extract::<toml::Value>()
                .unwrap_err(),
        );
        let wrapped = anyhow::Error::new(err).context("loading Forge configuration");
        assert_eq!(exit_code_for(&wrapped), 78);
        let one_line = format!("{wrapped:#}");
        assert!(one_line.contains("config.toml"), "{one_line}");
        let invalid = anyhow::Error::new(forge_config::ConfigError::Invalid("x".into()));
        assert_eq!(exit_code_for(&invalid), 78);
        let missing_key = anyhow::Error::new(forge_config::ConfigError::MissingKey(
            "a".into(),
            "B".into(),
        ));
        assert_eq!(exit_code_for(&missing_key), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn other_errors_keep_their_existing_hints() {
        let provider = anyhow::anyhow!("no usable model for this request");
        assert!(error_next_step(&provider).contains("provider keys"));

        let other = anyhow::anyhow!("something unrelated broke");
        assert!(error_next_step(&other).contains("RUST_LOG=debug"));
        assert_eq!(exit_code_for(&other), 1);
    }
}

#[cfg(test)]
mod stdio_failure_tests {
    use super::{classify_stdio_panic, is_broken_pipe, StdioFailure};

    #[test]
    fn a_closed_reader_is_a_quiet_exit_and_other_write_failures_are_one_line() {
        assert_eq!(
            classify_stdio_panic("failed printing to stdout: Broken pipe (os error 32)"),
            Some(StdioFailure::BrokenPipe)
        );
        assert_eq!(
            classify_stdio_panic(
                "failed printing to stdout: No space left on device (os error 28)"
            ),
            Some(StdioFailure::Other(
                "failed writing to stdout: No space left on device (os error 28)".into()
            ))
        );
        assert_eq!(classify_stdio_panic("index out of bounds"), None);
    }

    #[test]
    fn a_broken_pipe_is_found_anywhere_in_the_error_chain() {
        let io = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        let wrapped = anyhow::Error::new(io).context("writing the listing");
        assert!(is_broken_pipe(&wrapped));
        assert!(!is_broken_pipe(&anyhow::anyhow!("unrelated")));
    }
}
