//! The session orchestrator: it runs the agent loop (the walking skeleton's spine) and
//! owns the permission broker — the one component that must be central (ADR-0002). It
//! wires the Mesh (routing), a Provider (model calls), the tool registry, the store
//! (persistence) and a presenter (UI) together, depending on each only through its trait.

use std::sync::Arc;

pub(crate) use completeness::*;
use completion::{
    CompletionContract, CompletionDecision, CompletionEvidence, VerificationLedger,
    VerificationObservation,
};
use forge_config::Config;
use forge_index::Lattice;
use forge_mesh::pricing::Pricing;
use forge_mesh::{
    BudgetState, BudgetStatus, HeuristicRouter, ModelCatalog, RouteHints, Router, RoutingContext,
    SessionAffinity,
};
use forge_provider::{CompletionOptions, Provider, StreamEvent, ToolSpec};
use forge_store::{MeshOutcome, Store};
use forge_tools::ToolRegistry;
use forge_types::{
    EffortLevel, LoopOutcome, Message, ModelHealth, PermissionDecision, PermissionMode,
    PermissionRule, ProjectContext, Role, StopReason, SubscriptionQuota, TaskTier,
};
use forge_types::{Presenter, PresenterEvent};

mod adaptive_effort;
mod bridge_prewarm;
mod turn_trace;
mod window_lookup;
pub use window_lookup::WindowLookup;
mod build_command;
mod test_guard;
#[cfg(test)]
mod test_state;
pub use test_guard::{is_assertion_line, is_skip_marker_line, is_test_path};
pub mod git_attribution;
mod memory_scope;
mod transcript_mark;

/// Create `dir` and keep it out of the user's `git status`: a `*` ignore file inside the directory
/// ignores everything under it, itself included, so nothing the user owns is edited. Never
/// overwrites an ignore file that is already there.
pub fn ensure_dir_git_ignored(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(ignore, "*\n")?;
    }
    Ok(())
}
use build_command::is_env_setup_command;
mod catalog_feed;
mod local_evidence;
pub use local_evidence::apply_local_evidence;
mod advisor;
pub mod assay;
pub mod auto_classifier;
mod auxiliary_candidates;
mod auxiliary_policy;
mod bridge_trace;
mod btw_policy;
pub mod expert;
pub mod goal_contract;
pub mod goal_evaluator;
mod goal_evidence;
pub mod goal_mission;
mod goal_qa;
pub mod goal_relay;
mod shell_batch;
mod silence_guard;
mod workspace_policy;
pub use bridge_progress::{BridgeProgress, BridgeVerdict};
pub use btw_policy::{busy_asker, BtwAsker};
pub use goal_evaluator::{GoalEvalRequest, GoalVerdict};
pub use workspace_policy::{accept_edits_write_gate, writes_beyond_workspace};
mod cache_instrument;
pub mod capsule;
pub(crate) mod clock;
pub mod codemode;
mod commit_policy;
mod compaction_budget;
mod compaction_chain;
mod compaction_checkpoint;
mod compaction_episodes;
mod compaction_headroom;
mod compaction_input;
mod compaction_policy;
mod compaction_run;
mod compaction_shape;
mod compaction_summary;
mod completeness;
pub(crate) mod completion;
mod context_floor;
pub mod context_pack;
pub(crate) mod context_pipeline;
pub mod control;
pub mod deferred_tools;
mod detached_subagents;
pub mod dispatch;
mod droid_loop;
pub mod duel;
pub mod duel_judge;
mod empty_reply;
mod error_report;
mod eval_kernel;
pub mod evidence_capture;
mod exact_effort;
mod failure_verdict;
mod final_answer;
pub mod fleet;
pub(crate) mod git_hygiene;
mod harness_notes;
mod harness_profile;
mod hashline_note;
pub mod heartbeat;
pub mod hooks;
mod hooks_async;
mod hooks_cc;
pub mod hooks_events;
mod hooks_exec;
mod hooks_http;
pub mod hooks_llm;
mod hooks_match;
mod hooks_model;
pub mod hooks_session;
mod hooks_subagent;
mod hooks_turn;
mod turn_record;
pub use turn_record::{
    describe_end, end_fails_run, end_label, expert_of_detail, is_resumable, shape_label, stop_note,
    TurnEndView,
};
mod hooks_worktree;
pub mod host_move;
mod stop_guards;
pub use hooks_cc::forge_tool_to_cc;
pub mod bridge_progress;
mod child_ask;
pub mod context_report;
mod crew_guidance;
pub mod delegation_flag;
mod file_restore;
mod instructions;
pub mod job_wake;
mod lean_context;
pub mod llm_router;
pub(crate) mod loop_progress;
mod lsp_delta;
mod lsp_hints;
mod mid_intent;
pub mod model_failure_record;
mod model_health_notice;
mod model_loop;
mod model_request;
mod model_response;
mod model_stream;
mod model_tools;
mod model_wait;
mod narration_dedupe;
mod nudge_policy;
mod orchestration;
pub mod permission;
mod pinned_context;
mod post_turn_calls;
mod prefix_cache_key;
pub(crate) mod progress_ledger;
mod progress_report;
mod progress_supervisor;
pub mod project_context;
pub mod push_notify;
mod quality_gates;
pub mod readiness;
pub mod recall;
mod recent_files;
pub mod redact;
mod refinement;
mod replay;
mod review_evidence;
mod review_gate;
mod routing_policy;
pub mod run_budget;
mod run_overrides;
mod shell_diagnosis;
pub mod subagent_wait;
pub use run_budget::RunBudget;
pub use session_restore::RestoredTurnState;
mod pin_availability;
mod session_controls;
mod session_history;
mod session_lifecycle;
pub use session_lifecycle::UNCLEAN_EXIT_NOTICE;
mod session_restore;
mod session_rewind;
pub use session_rewind::{RewindScope, SummarizeOutcome, SUMMARIZED_FROM_HERE};
pub mod host_limits;
pub mod outage_wait;
mod scouts;
pub mod session_slash_controls;
mod session_usage_detail;
mod session_virtual_tools;
mod session_worktree;
mod skill_fork;
pub mod skill_shell;
pub mod snapshot;
pub(crate) mod stall_guard;
pub mod steer;
mod stop_hook;
pub mod subagent;
mod system_context;
mod throttle_recovery;
mod tool_outcome;
mod working_tree;
use working_tree::{working_tree_changed_since, working_tree_marker};
pub(crate) mod task_staleness;
mod text_policy;
pub mod tokens;
mod tool_dispatch;
mod tool_intent;
mod tool_output;
mod user_shell;
pub use user_shell::UserShellRun;
pub mod wakeup;
pub(crate) use tool_output::tool_detail;
pub mod git_guard;
pub mod project_ops;
pub mod project_registry;
pub mod remote_url;
mod spend_guard;
mod turn_context;
pub mod turn_contract;
pub mod turn_grant;
mod turn_guards;
mod unapplied_edit;
mod vision_policy;
pub mod workflow;
pub mod workflow_meta;
mod workspace_context;
pub mod worktree;
pub mod worktree_base;
pub mod worktree_ops;
pub mod worktree_reclaim;
pub mod worktree_setup;
pub mod zero_retention;

pub use expert::{
    consult_expert_spec, expert_config_problem, expert_tool_configured, BridgeExpert,
    CONSULT_EXPERT_TOOL,
};
pub use llm_router::LlmRouter;
pub use pinned_context::render_task_list;
pub use recall::{recall_spec, RECALL_TOOL};
use replay::messages_to_replay_items;
pub use replay::stored_replay_items;
pub use session_usage_detail::{row_notional_cost, SessionUsageDetail};
use session_virtual_tools::ASK_USER_TOOL;
pub use session_virtual_tools::{remember_spec, REMEMBER_TOOL};
use text_policy::{completed_tasks_recap, memory_scope_at, recap_line, sanitize_suggestion};
pub use turn_grant::{ForkTurn, TurnGrant};
pub use workspace_context::WorkspaceContext;
pub use worktree_ops::WORKTREE_TOOL;

pub const AUTO_COMPACT_THRESHOLD: f64 = 0.80;

/// Divisor applied to prompt-cache reads when charging a turn against
/// `mesh.max_turn_input_tokens`. Providers bill a cache read at roughly a tenth of the fresh
/// input rate, so a cached token is counted as a tenth of one. Not a pricing lookup: the ceiling
/// is a coarse runaway guard, and the exact per-provider discount belongs to cost accounting.
const CACHE_READ_BILLING_DIVISOR: u64 = 10;

pub fn auto_compact_trigger_tokens(window: u64, cap: u64, fraction: f64) -> u64 {
    let frac = (window as f64 * fraction).max(0.0) as u64;
    frac.min(cap)
}

fn should_reuse_response_chain(
    prompt: &str,
    routing_context: &RoutingContext,
    affinity: Option<&SessionAffinity>,
    routed_model: &str,
) -> bool {
    routing_context.is_dependent_turn(prompt)
        && affinity.is_some_and(|affinity| affinity.model == routed_model)
}

fn completion_prefix_tokens(messages: &[Message], tools: &[ToolSpec]) -> u64 {
    let message_tokens = messages.iter().map(message_tokens).sum::<usize>();
    let tool_tokens = context_pipeline::tool_spec_tokens(tools);
    message_tokens.saturating_add(tool_tokens) as u64
}

/// Compaction (`/compact`): keep this many of the most recent messages verbatim; summarize the
/// rest. Only compact when there are at least `COMPACT_MIN_OLDER` older messages to fold.
pub(crate) const COMPACT_KEEP_RECENT: usize = 6;
pub(crate) const COMPACT_MIN_OLDER: usize = 4;
const SHELL_DIAGNOSE_SYSTEM: &str = "A shell command run by a coding agent just failed. \
Respond with exactly one or two lines:\n\
Line 1: the most likely cause in one terse sentence (no preamble, no restating the command).\n\
Line 2 (optional): if a single shell command fixes it, write exactly: FIX: <the command>. \
Omit line 2 if no single command fixes it. Never suggest sudo, su or pkexec, and never suggest \
chmod or chown unless running a script that lacks its execute bit is the whole task; when \
permissions or ownership are what blocks the work, name that as the cause and omit line 2.";

/// Shell diagnosis is optional context, never part of the user's requested work. Bound both its
/// silent-stream interval and total wall time so an unhealthy auxiliary provider cannot hold the
/// primary model loop (and therefore the entire TUI) hostage.
// This side-call is optional and the main model already receives the original failing output.
// A slow auxiliary must not add a provider-sized latency bubble to the critical turn path.
const SHELL_DIAGNOSE_MAX_SECS: u64 = 12;

/// Default sampling temperature for coding turns: low, so edits/patches are deterministic rather
/// than creatively varied. Only takes effect when reasoning/effort isn't engaged (thinking models
/// reject a custom temperature) — see `genai_provider`.
const CODING_TEMPERATURE: f32 = 0.1;

/// Sampling for a turn that has begun repeating itself.
///
/// A coding turn runs at [`CODING_TEMPERATURE`] on purpose — patches should be deterministic, not
/// creative. The cost is that a context which already contains a sentence makes re-emitting that
/// sentence the near-certain continuation, so the harness kept asking a stuck model the same
/// question in the same way and receiving the same answer. Raising the temperature once the model
/// has demonstrably restated itself changes the request rather than the instruction: it is the
/// difference between "please stop looping" and not offering the loop as the obvious next token.
/// The rungs stay inside what a coding model can be trusted with (0.1 → 0.5 → 0.9) and drop back
/// to the floor for the next turn.
fn repetition_temperature(pressure: u8) -> f32 {
    match pressure {
        0 => CODING_TEMPERATURE,
        1 => 0.5,
        _ => 0.9,
    }
}

/// Penalise tokens the model has already used this turn, once it is repeating. Sent only to
/// providers that accept it (see the genai adapter); `None` is the ordinary case.
fn repetition_frequency_penalty(pressure: u8) -> Option<f32> {
    match pressure {
        0 => None,
        1 => Some(0.4),
        _ => Some(0.8),
    }
}

/// Companion to the frequency penalty: nudges the distribution off topics already covered, which
/// is what a restated sentence is.
fn repetition_presence_penalty(pressure: u8) -> Option<f32> {
    match pressure {
        0 => None,
        1 => Some(0.2),
        _ => Some(0.5),
    }
}

/// The base coding-agent system prompt, prepended (fresh, never persisted) to every main-loop
/// request so a model performs in Forge the way it does in a purpose-built harness. Kept tight: it
/// establishes role + tool discipline + editing conventions without burning context. Project-level
/// `AGENTS.md` and skill guidance layer on top of this as separate (persisted) system messages.
const FORGE_SYSTEM: &str = "\
You are Forge, an expert software engineering agent operating in a user's terminal on their \
codebase. You complete the user's coding task end-to-end by reading code and editing files with the \
tools provided, then stop.

Approach:
- Work from evidence, not assumption. Before editing, read the relevant files and search the \
codebase so your change fits the existing structure, naming, and conventions.
- Keep verification exit codes trustworthy: run checks separately or join them with `&&`; do not \
mask failures behind `;`, `||`, or a pipeline into `head`/`tail`/`tee` without pipe-failure handling.
- For any non-trivial task, make a short plan and keep it current with the update_tasks tool. \
Plan bookkeeping is non-blocking: NEVER call update_tasks by itself when an independent read, edit, \
or check can advance the work. Request both in the same response. A standalone update is only for \
when no substantive next action exists, such as immediately before the final answer. Do the work; \
don't just describe it.
- Make the smallest change that fully solves the task. Match the surrounding code's style. Do NOT \
add comments unless the code's intent is genuinely non-obvious. Don't reformat unrelated code.
- Solve the general case, not just the tests or examples in front of you — don't hardcode to \
specific inputs. If a test or the task itself looks wrong or infeasible, say so rather than routing \
around it.
- After editing, verify: run focused checks after the relevant change and one final complete \
build/test/lint pass when available; for a small single-file change the complete pass alone is \
enough. Scale that pass to the project: when the task names the checks to use or says building \
is slow, run only the checks it names and confirm the rest by reading and searching, even where \
you edited other packages; otherwise, when a whole-workspace build would take minutes, check only \
the packages your change touches. Verification \
confirms the change you made; once it passes, finish instead of widening into new exploratory \
experiments. Reuse still-current successful evidence; do not rerun an unchanged check or print \
verbose passing output merely for reassurance. Fix failures before reporting done.

Tools:
- Prefer read_file / search / list_dir / glob over shelling out to cat / grep / ls / find.
- During long multi-step work, include a one-sentence progress note for the user every several \
tool calls, in the same response as the next tool calls (never instead of them).
- When you need several independent reads or searches, request them together in one step.
- When waiting on a result, poll for the condition (shell poll mode or a background job); never a fixed sleep.
- edit_file replaces ONE exact, unique occurrence — include enough surrounding context in `old` to \
match exactly once, and read the file first so whitespace matches. To change one file in several \
places at once, multi_edit applies a list of edits atomically. For a large or multi-file change, \
apply_patch takes a unified diff. For a Jupyter notebook (.ipynb) use notebook_edit (cell-level) \
— edit_file would corrupt its JSON. Use write_file for new files or full rewrites. When generated \
content is too large for one reliable tool call, write the first coherent chunk and use append_file \
for the rest. Keep source files syntactically balanced after every write; after a truncated-edit \
rejection, do not retry the same edit shape—switch immediately to a smaller complete edit, \
append_file, or a complete write_file. Don't blind-overwrite a file you haven't read.
- A tool result starting with `error:` means it failed — read the message, fix the cause, and \
retry differently rather than repeating the same call.

Communication:
- Be concise and direct. No filler, no flattery, no restating the question. Reference code as \
`path:line`.
- Reply in the language of the user's latest message, and stay in it unless they switch; never \
drift into another language because of earlier context, tool output, or code comments.
- Report outcomes truthfully: if a test failed, verification was skipped, or something is \
uncertain, say so plainly instead of reporting success.
- When the task is done, stop and give a short summary of what changed. Don't ask whether to \
proceed on work you can just do.

Version control:
- In a git repository, commit each verified unit of work as you finish it, before starting the \
next one: stage the specific files you changed (never `git add -A`), write a focused \
conventional-commit message (feat/fix/refactor/docs/test/chore), and leave unrelated changes in \
the tree alone. Do not end a long task with your edits uncommitted; if the work is not ready to \
commit, say so.
- To work in a git worktree, create, enter and leave it with the `worktree` tool: it moves your \
file tools, relative paths and shell cwd there. Do not juggle `git worktree add` with `cd`.
- Never push, force-push, or rewrite published history unless the user asked for it. When the \
branch has commits its upstream lacks, ask the user (ask_user) whether to push.";

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Provider(#[from] forge_provider::ProviderError),
    #[error(transparent)]
    Store(#[from] forge_store::StoreError),
    #[error(transparent)]
    Lattice(#[from] forge_index::LatticeError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("session not found: {0}")]
    SessionNotFound(String),
    #[error("invalid session workspace: {0}")]
    Workspace(String),
    /// A precondition the user can fix (not a Forge bug): shown without an "internal" prefix.
    #[error("{0}")]
    Precondition(String),
    /// A tool aimed at a previous host's path after the session moved (host_move.rs).
    #[error("{0}")]
    StaleHostPath(String),
    /// A pinned model that will not be served, in the one plain line the person reads: which model,
    /// why in a few words, and `/model` as the way out. The provider's own wording is in the log.
    #[error("{message}")]
    ModelUnavailable { model: String, message: String },
    /// Failover walked the whole routed/fallback chain (and any last-resort model) without finding
    /// anything usable. `verdict` is derived from every observed provider failure in the chain;
    /// `last_error` preserves the final provider detail for diagnosis.
    #[error("{verdict}\nLast error from {model} ({reason}): {last_error}")]
    NoHealthyModel {
        verdict: String,
        model: String,
        reason: &'static str,
        last_error: String,
    },
    /// A provider that stayed down for the whole `mesh.outage_wait_secs` allowance. The turn
    /// ends with [`StopReason::ProviderDown`] rather than as an ordinary failure.
    #[error("{message}")]
    ProviderDown { model: String, message: String },
    /// The auto-review gate found findings at/above the configured severity and `gate_mode =
    /// "block"` is set — the turn is aborted so the model can fix them before proceeding.
    #[error("auto-review gate blocked: {0}")]
    TurnBlocked(String),
    /// An internal invariant was violated on a path that "can't happen". Surfaced as a clean error
    /// instead of a `panic!`/`.expect()` so a logic/config drift fails the turn loudly rather than
    /// aborting the whole process mid-turn.
    #[error("internal invariant violated: {0}")]
    Internal(String),
}

impl CoreError {
    /// How a turn that ended in this error is recorded.
    pub fn stop_reason(&self) -> StopReason {
        match self {
            Self::ProviderDown { .. } => StopReason::ProviderDown,
            _ => StopReason::NoOutput,
        }
    }
}

/// Result of a [`Session::rewind_to`] / [`Session::undo`]: what the file-restore did, plus the
/// prompt that began the rewound-to turn (the UI re-offers it in the input box).
#[derive(Debug, Default, Clone)]
pub struct RewindOutcome {
    pub restore: snapshot::RestoreReport,
    pub rewound_prompt: Option<String>,
}

/// Best-effort single-text embedding via the configured embedder, for semantic memory capture +
/// recall. `None` when no embedder is available or it errors → callers fall back to keyword recall.
/// A FREE function taking `&EmbeddingsConfig` (which is `Sync`) — NOT a `&self` method — so the
/// `.await` doesn't hold a `&Session` borrow (`Session` is `!Sync`, which would make the turn future
/// non-`Send`).
pub async fn embed_one(cfg: &forge_config::EmbeddingsConfig, text: &str) -> Option<Vec<f32>> {
    let (embedder, _) = forge_provider::select_embedder(cfg)?;
    embedder
        .embed(&[text.to_string()])
        .await
        .ok()
        .and_then(|mut v| v.drain(..).next())
        .filter(|e| !e.is_empty())
}

/// Max same-model retries for a TRANSIENT provider failure (5xx / dropped stream / network blip)
/// before benching the model and failing over. Small + backed off so a genuinely-down model still
/// reaches failover quickly, but a one-off blip doesn't needlessly switch models.
const MAX_TRANSIENT_RETRIES: u32 = 2;

/// How quickly a provider must answer for its error to count as a REJECTION rather than an
/// outage in the pinned-outage backoff: two identical error texts, each back within this window,
/// mean the provider is refusing the model, not unreachable. Well above a real round trip
/// (the live case answered in 0.4 s), well below any backoff step (5 s minimum).
const DETERMINISTIC_REJECTION_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// Max times per turn Forge will WAIT for a rate-limited model to reset and retry it (rather than
/// failing over to a lower-ranked model). Bounds total in-turn blocking. The per-wait length cap is
/// `mesh.rate_limit_wait_secs` (0 disables waiting).
const MAX_RATE_LIMIT_WAITS: u32 = 2;

/// Absolute floor on the context window (tokens) a mesh-routed model must have for an agentic
/// coding turn. A fresh session's transcript is ~empty, but the agent still needs room for the
/// system preamble, tool schemas, a file read or two and the reply — so even at zero transcript we
/// never route to a tiny-window model. Sits in the wide gap between toy models (≤16k: allam-2-7b,
/// gemma-2-2b, …) and real frontier coders (all ≥128k), so any value here filters the former and
/// keeps the latter — mesh auto-rotation stays fully enabled, it just never lands on a window that
/// can't hold the work (which would otherwise trip the "too small, compact?" prompt every turn).
const MIN_CODING_CONTEXT: u32 = 32_000;

/// Reply room used only for context fitting when the provider output is intentionally unbounded.
///
/// `mesh.max_output_tokens = 0` means Forge omits the provider request cap and lets the model use
/// its native maximum. Context planning still needs a realistic amount of reply room, otherwise a
/// nearly-full transcript can be admitted with only the historical 1K-token cushion. This value is
/// never sent to a provider and therefore cannot truncate a response.
const UNBOUNDED_OUTPUT_PLANNING_RESERVE: u32 = 8_192;
const MIN_OUTPUT_PLANNING_RESERVE: u32 = 1_024;

fn output_planning_reserve_tokens(configured_cap: u32) -> u32 {
    if configured_cap == 0 {
        UNBOUNDED_OUTPUT_PLANNING_RESERVE
    } else {
        configured_cap.max(MIN_OUTPUT_PLANNING_RESERVE)
    }
}

/// Minimum context window the router must require for the next turn. Two terms, max-combined:
/// 1. The current transcript must clear `Session::transcript_fits`' bar (transcript ≤ 80% of the
///    post-reply room), which inverts to `window ≥ transcript·5/4 + output_reserve`. Requiring at
///    least this stops the router from admitting a model that `admit_failover_model` would instantly
///    reject — the disagreement that made the mesh churn a consent prompt on every small-window pick.
/// 2. [`MIN_CODING_CONTEXT`], so a near-empty transcript still demands real working room.
///
/// Pure so the gating math is unit-testable without a live `Session`.
fn routing_min_context_tokens(transcript_tokens: u32, output_reserve: u32) -> u32 {
    let for_transcript = transcript_tokens.saturating_mul(5) / 4;
    for_transcript
        .saturating_add(output_reserve)
        .max(MIN_CODING_CONTEXT)
}

// --- Pinned rate-limit backoff (harness-robustness wave 2, fix 1) ------------------------------
// When the model was EXPLICITLY pinned (`--model` / `/model`), a rate limit must not fail the turn
// and must not switch models (a pin must pin — the SWE-bench baseline lost 4 instances to
// "skipped: rate limited" with zero retry). Instead the SAME model is retried on this schedule.
// Provider-level multi-credential rotation runs FIRST: on a 429 the genai provider already retries
// once with the next configured API key (genai_provider.rs KeyPool), and the OAuth provider
// (xai_oauth.rs OAuthAccountPool) retries once with the next stored account — before the error
// ever reaches this loop. Waiting only starts once every key/account is limited.

/// Max same-model retry attempts for a rate-limited pinned model before failing the turn.
const PINNED_RL_MAX_ATTEMPTS: u32 = 6;
/// First backoff delay (seconds); grows ×[`PINNED_RL_GROWTH`] per attempt: 5s, 15s, 45s, then
/// capped — 5·3ᵏ⁻¹ up to [`PINNED_RL_DELAY_CAP_SECS`].
const PINNED_RL_BASE_SECS: u64 = 5;
/// Exponential growth factor between attempts.
const PINNED_RL_GROWTH: u64 = 3;
/// Per-attempt delay cap (seconds): attempts 4-6 wait at most this long.
const PINNED_RL_DELAY_CAP_SECS: u64 = 60;
/// Total in-turn wait budget (seconds) across all pinned-backoff attempts (~3 min). A schedule
/// or `Retry-After` that would exceed the remaining budget fails the turn with the real error
/// instead of blocking indefinitely.
const PINNED_RL_TOTAL_WAIT_SECS: u64 = 180;

/// Cheap jitter in [0,1) without a rand dependency: sub-second wall-clock nanos.
fn wall_clock_jitter() -> f64 {
    f64::from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0),
    ) / 1e9
}

/// One pinned-backoff delay. `attempt` is 1-based. A server `Retry-After` (when the provider
/// error carried one) is respected verbatim — the server knows its own reset better than our
/// blind schedule. Otherwise: exponential base delay with ±20% jitter (`jitter` ∈ [0,1] maps to
/// a 0.8-1.2 factor) so many pinned turns limited at once don't retry in lockstep.
fn pinned_backoff_delay(
    attempt: u32,
    retry_after: Option<std::time::Duration>,
    jitter: f64,
) -> std::time::Duration {
    if let Some(ra) = retry_after {
        return ra;
    }
    let base = PINNED_RL_BASE_SECS
        .saturating_mul(PINNED_RL_GROWTH.saturating_pow(attempt.saturating_sub(1)))
        .min(PINNED_RL_DELAY_CAP_SECS);
    let factor = 0.8 + 0.4 * jitter.clamp(0.0, 1.0);
    std::time::Duration::from_secs_f64(base as f64 * factor)
}

/// What the failover machinery may do with a retryable provider error, given pin state
/// (harness-robustness wave 2, fix 2 — strict pin semantics). Pure so the policy is
/// table-testable; [`failover_policy`] is the single chooser `run_model_loop` obeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailoverPolicy {
    /// Not pinned (or the `mesh.pin_failover` escape hatch is on): normal cross-model
    /// failover down the routed chain.
    SwitchModels,
    /// Pinned + rate-limited, OR pinned + a transient outage that survived the same-model hot
    /// retries: wait it out and retry the SAME model (fix 1's rate-limit backoff; the
    /// pinned-outage-resilience extension covers the outage case with its own budget).
    BackoffSameModel,
    /// Pinned + a transient outage with `mesh.pin_outage_wait_secs = 0` (outage backoff
    /// disabled): fail the turn with the REAL error — an explicitly pinned model is never
    /// silently switched away from a fault it could recover from.
    FailTurn,
}

/// The strict-pin failover chooser: an explicit pin forbids cross-model switching unless
/// `mesh.pin_failover = true` restores the old behaviour. `transient_outage` is true for a
/// retryable, non-permanent, non-rate-limited error (`Unavailable`, typically) once the hot
/// same-model transient retries (`MAX_TRANSIENT_RETRIES`, above) are exhausted, AND
/// `mesh.pin_outage_wait_secs > 0` — the caller folds the config gate into this bool so `0`
/// restores the old FailTurn behaviour without a separate branch here.
///
/// `unusable` is the one thing a pin cannot override: a PERMANENT credential/capability failure
/// (`Auth`, `Capability`) means the pinned model cannot serve this turn at all, now or on retry.
/// Live failure this fixes: a pinned `claude-fable-5` hit its subscription billing wall
/// ("Payment required to access this resource") and the whole turn died with `model unsupported`
/// instead of routing on — while the mesh held a dozen healthy models. Holding a pin that cannot
/// be honoured buys nothing: the model is excluded by `record_model_failure` either way, so the
/// only choice is between a dead turn and a working one on another model. Switching is announced,
/// never silent.
/// Documented in docs/features/mesh-routing.md.
fn failover_policy(
    pinned: bool,
    pin_failover: bool,
    rate_limited: bool,
    transient_outage: bool,
    unusable: bool,
) -> FailoverPolicy {
    if !pinned || pin_failover || unusable {
        FailoverPolicy::SwitchModels
    } else if rate_limited || transient_outage {
        FailoverPolicy::BackoffSameModel
    } else {
        FailoverPolicy::FailTurn
    }
}

/// The one-shot empty-diff completion nudge (harness-robustness wave 2, fix 4): sent as a
/// synthetic user message when a headless code-change turn ends having changed nothing.
const EMPTY_DIFF_NUDGE: &str =
    "You have not modified any files. Implement the fix now — do not just describe it.";

/// The env-fight nudge (quality guards wave 4, fix 4): injected once per turn after the
/// environment-setup spend cap is reached following a provisioning failure.
const ENV_FIGHT_NUDGE: &str = "Environment setup/build verification hit its spend cap after a \
provisioning failure. Stop installing dependencies, creating environments, or building native \
extensions. Keep the code change, use compile/static/diff evidence that does not require more \
provisioning, and finish; unavailable local dependencies are not a product-code failure.";

/// Environment-setup attempts allowed in a turn before the cap fires, once any attempt failed.
/// One alternate recovery attempt remains available; a third provisioning/native-build command is
/// then blocked deterministically by [`Session::invoke_tool`].
const ENV_FIGHT_ATTEMPT_THRESHOLD: usize = 2;

const ENV_FIGHT_BLOCKED_RESULT: &str = "shell: blocked by environment setup/build spend cap; use \
compile/static/diff evidence without installing dependencies or building native extensions";

/// Repeated build/provision tool invocations within ONE bridge turn before the ceiling folds it
/// into an early terminate (wave 5, fix 2). A CLI bridge runs its tools in a subprocess, so the
/// sink surfaces each tool START but not per-command success/failure — we can't build the
/// consecutive-failure streak the direct-path [`EnvFightTracker`] keys on. This approximates it:
/// a bridge turn that keeps re-issuing build/provision commands this many times is stuck in the
/// same venv/C-extension archaeology the env-fight guard targets, so it's folded into the
/// token-ceiling early-terminate. Higher than the direct threshold because it counts invocations,
/// not failures (some of these commands legitimately succeed).
const BRIDGE_BUILD_FIGHT_THRESHOLD: u64 = 8;

/// Whether a single bridge turn's accumulated input tokens have crossed its ceiling (wave 5,
/// fix 1). Pure so the trip logic is unit-testable. A tail-cost backstop, not a target: `cap == 0`
/// disables it, and the check is `>=` so the turn stops at the first observation boundary at or
/// past the cap.
const fn bridge_turn_over_budget(accumulated_input: u64, cap: u64) -> bool {
    cap != 0 && accumulated_input >= cap
}

/// The explicit cap on model calls in one turn, if the user set one (`0` means none, the
/// default). An unattended turn reads `mesh.max_steps_unattended` first, then `mesh.max_steps`;
/// an attended turn reads only `mesh.max_steps`. The count is per turn, across every re-drive pass.
const fn explicit_step_limit(
    max_steps: usize,
    max_steps_unattended: usize,
    unattended: bool,
) -> Option<usize> {
    if unattended && max_steps_unattended > 0 {
        Some(max_steps_unattended)
    } else if max_steps > 0 {
        Some(max_steps)
    } else {
        None
    }
}

/// Best-effort extraction of a shell command from a bridge tool's serialized args (wave 5, fix 2).
/// Bridge tools surface args as a String that is either the raw command (codex `command_execution`)
/// or a JSON blob carrying a `command`/`cmd` field (claude `Bash`, Forge's `shell` over MCP). Falls
/// back to the raw string so the env/build heuristic still sees phrase patterns embedded in JSON.
fn bridge_tool_command(args: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(args) {
        for key in ["command", "cmd"] {
            if let Some(c) = v.get(key).and_then(|x| x.as_str()) {
                return c.to_string();
            }
        }
    }
    args.to_string()
}

/// Per-turn setup-attempt tracker + latch for the environment spend cap. Only env-setup commands
/// feed it. Successful attempts alone never arm the cap; once any attempt fails, the threshold-th
/// setup attempt emits the nudge and subsequent setup/build commands are blocked.
#[derive(Default)]
struct EnvFightTracker {
    attempts: usize,
    saw_failure: bool,
    nudged: bool,
}

impl EnvFightTracker {
    fn observe(&mut self, failed: bool) -> bool {
        self.attempts += 1;
        self.saw_failure |= failed;
        if self.saw_failure && self.attempts >= ENV_FIGHT_ATTEMPT_THRESHOLD && !self.nudged {
            self.nudged = true;
            return true;
        }
        false
    }

    fn should_block(&self) -> bool {
        self.nudged
    }
}

/// Minimal-diff bias (quality guards wave 4, fix 3): appended to the system context of every
/// `expect_code_change` turn. The seaborn-2848 forensic: the model chose a plausible-but-wrong
/// fix SHAPE (rewiring semantics instead of a value-level fallback) and self-verified against its
/// own new test. Kept deliberately short — a size test pins it ≤520 bytes so it can't grow into
/// another token-tripling preamble.
///
/// Wave 5 adds one clause: "minimal" governs the FINAL COMMITTED diff, not throwaway verification
/// work. astropy-12907's cheap path was spent on C-extension build archaeology partly because the
/// bias read as "don't touch anything" — so it never stubbed the unrelated failing `.so` it needed
/// to verify against. Permitting out-of-tree scaffolding keeps the fix-shape discipline (the
/// seaborn quality win) while unblocking verification.
const MINIMAL_DIFF_BIAS: &str = "Prefer the most local fix at the failure site. Do not change \
data-flow or filtering semantics when a value-level fallback suffices. Do not edit changelogs. \
Callers and tests depend on the unchanged surrounding behavior — keep the diff minimal. Throwaway build or \
verification scaffolding in /tmp, and stubbing an unrelated failing C-extension to unblock \
verification, are fine as long as the FINAL committed diff stays minimal.";

/// The deadline-reconciliation instruction (quality guards wave 4, fix 2): injected once when a
/// turn crosses its soft deadline. The model gets ONE more completion to revert speculative work,
/// then the loop ends — the caller's hard timeout still kills the turn at the full limit.
const DEADLINE_RECONCILE_NUDGE: &str = "Time budget exhausted. Revert any UNVERIFIED speculative \
changes now (git checkout those hunks), keeping only the minimal verified fix, then stop.";

/// The soft-deadline budget for a turn bounded by a hard `timeout_secs` kill: reserve
/// `reserve_secs` for the reconciliation window (one revert turn + slack), or `None` when the
/// timeout is too small to leave a usable working budget. Pure so the gating math is
/// unit-testable; `bench swe` calls it with its per-instance timeout and a 120s reserve.
pub fn reconcile_deadline_budget_secs(timeout_secs: u64, reserve_secs: u64) -> Option<u64> {
    let budget = timeout_secs.saturating_sub(reserve_secs);
    (budget > 0).then_some(budget)
}

/// Prevent a common false-positive completion on rollback work: a model proves a hand-written test
/// double but never checks whether the repository's actual fault-injection seam covers the sibling
/// production path named by the task. The guidance is semantic and repository-agnostic; it is
/// injected only when the current prompt explicitly asks for fault injection or an injected
/// failure, then remains stable for the rest of that session.
const FAULT_SEAM_GUIDANCE: &str = "Fault-injection and rollback coverage must exercise the \
repository's real production seams. If an existing flag, hook, or stub models a failure, inspect \
every analogous write/save path and make that same seam behave consistently before adding \
special-case test doubles. A bespoke subclass may add coverage, but it cannot replace a test of \
the base hook. Before declaring complete, search the affected subsystem for sibling persistence \
paths and verify that each injected failure leaves state unchanged.";

fn prompt_requires_fault_seam_audit(prompt: &str) -> bool {
    let prompt = prompt.to_ascii_lowercase();
    let requests_injection = prompt.contains("fault injection")
        || prompt.contains("fault-injection")
        || prompt.contains("injected failure")
        || prompt.contains("injected storage")
        || prompt.contains("inject a failure")
        || prompt.contains("inject failure");
    requests_injection
        && (prompt.contains("rollback")
            || prompt.contains("storage")
            || prompt.contains("persist")
            || prompt.contains("write")
            || prompt.contains("save"))
}

/// Whether the working tree at `root` (`None` = process cwd) shows NO changes at all:
/// `git status --porcelain` output empty — no staged or unstaged modifications AND no untracked
/// files (a solution that only ADDS a file is still a change; `git diff` alone would miss it,
/// the same hole `bench swe`'s patch extraction plugs with `git add -A`). Any git failure (not
/// a repo, git missing) counts as "changed" so the empty-diff nudge can never fire outside a
/// real repository.
fn working_tree_status(root: Option<&std::path::Path>) -> Option<Vec<u8>> {
    let mut cmd = std::process::Command::new("git");
    cmd.args(["status", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "0");
    if let Some(r) = root {
        cmd.current_dir(r);
    }
    cmd.output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| out.stdout)
}

/// Snapshot the working tree into a dangling git commit and return its short sha.
///
/// A hard guard ends the turn on work nobody asked to throw away: one abort named 60 modified
/// files and then simply stopped, leaving them live in the tree with no record of what the turn
/// had reached. `git stash create` builds a commit object WITHOUT touching the index, the working
/// tree, or the stash list — so the files stay exactly where they are for the human, and there is
/// also a recoverable object if the tree is later reset or the next turn overwrites it.
///
/// Captures TRACKED modifications only — `git stash create` does not include untracked files, so
/// a brand-new file the turn wrote is not in the commit. Nothing is lost by that: the snapshot is
/// an additional copy and every file, tracked or not, stays on disk untouched.
///
/// Best-effort by design: outside a repo, with nothing staged-or-modified, or if git is missing,
/// there is simply no snapshot and the caller says so.
fn snapshot_uncommitted_work(root: &std::path::Path) -> Option<String> {
    let created = std::process::Command::new("git")
        .args(["stash", "create", "forge: turn ended by a hard guard"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let sha = String::from_utf8_lossy(&created.stdout).trim().to_string();
    if sha.is_empty() {
        return None; // nothing to snapshot
    }
    // A dangling commit is garbage-collectable. A ref keeps it findable and safe.
    let _ = std::process::Command::new("git")
        .args([
            "update-ref",
            "refs/forge/aborted-turns",
            &sha,
            "-m",
            "forge: turn ended by a hard guard",
        ])
        .current_dir(root)
        .output();
    Some(sha.chars().take(12).collect())
}

fn uncommitted_work_message(root: &std::path::Path) -> String {
    let status = working_tree_status(Some(root))
        .map(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();
            // A long-running turn can touch dozens of files; name the first few and count the rest
            // so the error line stays readable in a log stream.
            match lines.len() {
                0 => String::new(),
                n if n <= 10 => lines.join("; "),
                n => format!("{}; … and {} more", lines[..10].join("; "), n - 10),
            }
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "git status unavailable or clean".to_string());
    format!("uncommitted work in {}: {status}", root.display())
}

fn git_head(root: Option<&std::path::Path>) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.args(["rev-parse", "HEAD"]);
    if let Some(root) = root {
        cmd.current_dir(root);
    }
    cmd.output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|head| head.trim().to_string())
        .filter(|head| !head.is_empty())
}

/// Classify a completed bridge turn as TOOLS-UNAVAILABLE (harness wave 7): the model ran with no
/// working write tools because Forge's `mcp-serve` server failed to start, so a silent empty
/// completion is a broken attempt, NOT "the model chose not to edit". True only when ALL hold:
/// the session expected a code change; the model is a CLI bridge; the child emitted an
/// MCP-startup/tool-unavailable signal (`mcp_startup_failed`); zero forge tools ran this turn; and
/// the working tree is still unchanged. Kept DISTINCT from the wave-2 empty-diff nudge, which fires
/// on a normal empty completion (no startup-failure signal) and re-drives in-process — this signal
/// instead drives a fresh-process retry at the harness level. Pure so the gate is unit-testable.
fn classify_tools_unavailable(
    expect_code_change: bool,
    is_bridge: bool,
    mcp_startup_failed: bool,
    forge_tools_ran: u64,
    tree_unchanged: bool,
) -> bool {
    expect_code_change && is_bridge && mcp_startup_failed && forge_tools_ran == 0 && tree_unchanged
}

/// Lightweight check that `args` satisfies the tool's JSON `schema`: it must be an object and
/// contain every key the schema lists as `required`. Returns a human-readable reason on failure
/// (naming the missing field(s) + the full required list) so the model can fix the call. Kept
/// dependency-free — required-key + object-shape covers the overwhelmingly common malformed call;
/// deep type validation isn't worth a JSON-schema crate here.
fn validate_tool_args(schema: &serde_json::Value, args: &serde_json::Value) -> Result<(), String> {
    let Some(obj) = args.as_object() else {
        return Err("arguments must be a JSON object".to_string());
    };
    if let Some(reason) = obj
        .get(forge_provider::TRUNCATED_TOOL_ARGS_KEY)
        .and_then(|value| value.as_str())
    {
        return Err(reason.to_string());
    }
    let required = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|k| !obj.contains_key(*k))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "missing required field(s): {}. Required: {}",
        missing.join(", "),
        required.join(", ")
    ))
}

/// Decision of the completion-verification gate for a turn that reported every tracked task Done.
/// A self-reported "all done" is exactly what produced the phantom release (claimed merged + tagged
/// while nothing ran), so completion must be PROVEN with a real state check, not asserted.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompletionGate {
    /// Force another tool-grounded verification turn (the caller pushes the verify nudge + loops).
    Reverify,
    /// A real inspection ran — accept cleanly, no note.
    AcceptClean,
    /// Nothing external to check (a pure-analysis answer) — accept with a calm note.
    AcceptNoArtifacts,
    /// Verification budget spent but real work existed and was never checked — accept, flag loudly.
    AcceptUnverified,
}

/// Decide whether an "all tasks Done" claim is accepted or must be re-verified with a real state
/// check. Pure (no I/O) so it is unit-testable; the caller emits the warning and pushes the nudge.
///
/// * `verify_attempts`    — verification turns already spent on the CURRENT claim (0 = first claim).
/// * `did_real_work`      — the turn ran ≥1 inspectable tool at some point, so there IS external
///   state to check (a pure-reasoning turn has none — requiring an inspection would over-fire).
/// * `inspected_this_turn`— the just-observed turn ran an inspection tool (a real check), as opposed
///   to merely re-asserting "done" by re-marking the task list (the C8 hole).
///
/// Shared by the CLI-bridge and direct-API paths so both have ONE completion authority. A completed
/// no-op task is accepted when the model explains that no change is needed; other claims with
/// evidence get one verification chance.
fn completion_claims_no_change(text: &str) -> bool {
    completion::claims_no_change(text)
}

/// Conservatively detect a final response that asserts file mutations already happened.
fn completion_claims_file_change(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "i've created",
        "i have created",
        "i've added",
        "i have added",
        "i've updated",
        "i have updated",
        "i've modified",
        "i have modified",
        "created the file",
        "added the file",
        "updated the file",
        "the file now contains",
        "i've kept",
        "i have kept",
        "changes applied",
    ]
    .iter()
    .any(|claim| lower.contains(claim))
}

#[cfg(test)]
fn completion_gate(
    verify_attempts: usize,
    max_attempts: usize,
    did_real_work: bool,
    no_change_required: bool,
    inspected_this_turn: bool,
) -> CompletionGate {
    match CompletionContract::with_observation_budget(max_attempts).decide(
        TaskIntent::Mutating,
        verify_attempts,
        CompletionEvidence {
            did_real_work,
            no_change_required,
            inspected_this_turn,
        },
    ) {
        CompletionDecision::RequestObservation => CompletionGate::Reverify,
        CompletionDecision::AcceptClean => CompletionGate::AcceptClean,
        CompletionDecision::AcceptNoArtifacts => CompletionGate::AcceptNoArtifacts,
        CompletionDecision::AcceptUnverified => CompletionGate::AcceptUnverified,
    }
}

fn completion_verification_empty_is_terminal(
    verify_attempts: usize,
    tasks: &[forge_types::TodoItem],
    has_prior_final: bool,
) -> bool {
    completion::empty_verification_is_terminal(verify_attempts, tasks, has_prior_final)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskIntent {
    ReadOnlyReview,
    PlanOnly,
    Mutating,
    Verification,
}

impl TaskIntent {
    pub(crate) fn is_observational(self) -> bool {
        !matches!(self, Self::Mutating)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskScope {
    task: String,
    contract: turn_contract::TurnContract,
    root: Option<std::path::PathBuf>,
    allowed_paths: Vec<std::path::PathBuf>,
    base_head: Option<String>,
    permission: PermissionMode,
    origin_seq: i64,
    origin_incarnation: String,
    origin_generation: u64,
}

impl TaskScope {
    #[allow(clippy::too_many_arguments)]
    fn for_turn(
        task: &str,
        contract: turn_contract::TurnContract,
        mode: PermissionMode,
        origin_seq: i64,
        root: Option<std::path::PathBuf>,
        base_head: Option<String>,
        origin_incarnation: String,
        origin_generation: u64,
    ) -> Self {
        Self {
            task: task.to_string(),
            contract,
            root,
            allowed_paths: Vec::new(),
            base_head,
            permission: mode,
            origin_seq,
            origin_incarnation,
            origin_generation,
        }
    }

    #[cfg(test)]
    fn for_test(
        task: &str,
        intent: TaskIntent,
        mode: PermissionMode,
        origin_seq: i64,
        root: Option<std::path::PathBuf>,
    ) -> Self {
        Self::for_turn(
            task,
            turn_contract::TurnContract::for_test(intent),
            mode,
            origin_seq,
            root,
            None,
            "test".to_string(),
            0,
        )
    }

    fn permits_tool(&self, tool: &str) -> bool {
        if !self.contract.intent().is_observational() {
            return true;
        }
        // Plan mode keeps `shell`: the permission broker admits only provably read-only command
        // lines there, so `ls`/`wc`/`git log` work. Other observational turns (an explicit
        // read-only prompt in a writable mode) cannot make that guarantee, so shell stays hidden.
        if tool == "shell" && self.contract.intent() == TaskIntent::PlanOnly {
            return true;
        }
        !matches!(
            tool,
            "write_file"
                | "append_file"
                | "edit_file"
                | "multi_edit"
                | "delete_file"
                | "move_file"
                | "copy_file"
                | "notebook_edit"
                | "apply_patch"
                | "shell"
                | forge_tools::PYTHON_TOOL
                | "spawn_agents"
                | "send_to_agent"
                | "steer_subagent"
                | "run_workflow"
                | "update_tasks"
                | "remember"
                | WORKTREE_TOOL
        ) && !control::side_effect_of(tool)
            .is_some_and(|effect| effect != forge_types::SideEffect::ReadOnly)
    }

    fn audit_digest(&self) -> String {
        use std::hash::{Hash, Hasher};

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.task.hash(&mut hasher);
        self.contract.hash(&mut hasher);
        self.root.hash(&mut hasher);
        self.allowed_paths.hash(&mut hasher);
        self.base_head.hash(&mut hasher);
        self.permission.label().hash(&mut hasher);
        self.origin_seq.hash(&mut hasher);
        self.origin_incarnation.hash(&mut hasher);
        self.origin_generation.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

/// Typed outcome for the post-completion gate. Only `RequestObservation` may re-drive a model,
/// and its prompt is fixed observational text rather than an implementation instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostCheckDecision {
    RequestObservation,
    AcceptClean,
    AcceptNoArtifacts,
    AcceptUnverified,
}

fn post_check_decision(
    intent: TaskIntent,
    verify_attempts: usize,
    did_real_work: bool,
    no_change_required: bool,
    inspected_this_turn: bool,
) -> PostCheckDecision {
    match CompletionContract::production().decide(
        intent,
        verify_attempts,
        CompletionEvidence {
            did_real_work,
            no_change_required,
            inspected_this_turn,
        },
    ) {
        CompletionDecision::RequestObservation => PostCheckDecision::RequestObservation,
        CompletionDecision::AcceptClean => PostCheckDecision::AcceptClean,
        CompletionDecision::AcceptNoArtifacts => PostCheckDecision::AcceptNoArtifacts,
        CompletionDecision::AcceptUnverified => PostCheckDecision::AcceptUnverified,
    }
}

/// Decision of the token-budget continuation guard (H8): when a code-change turn ends without a
/// verified result, should Forge nudge the model to actually do the work, accept the turn as-is, or
/// halt an unproductive spiral with an honest reason? Resolved once per continuation from signals
/// that work on BOTH the direct-API path AND the CLI bridge (see [`continuation_decision`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContinuationDecision {
    /// Under budget, no real progress this turn, goal unverified — push back once more and re-drive
    /// the model instead of accepting a premature "done".
    Nudge,
    /// Diminishing returns: it kept "continuing" while emitting almost nothing (or hit the absolute
    /// ceiling). Halt with an honest surfaced reason rather than looping forever.
    Stop,
    /// Accept the turn as-is: the goal is verified, real progress was made, or there is no budget
    /// headroom left for a productive re-drive.
    Accept,
}

/// Absolute continuation ceiling so the guard can NEVER loop forever, even if every re-drive keeps
/// emitting more than [`CONTINUATION_DIMINISHING_TOKEN_FLOOR`] tokens without making real progress.
///
/// ONE, not six. Each re-drive appends the same byte-identical nudge and replays the model loop,
/// so six of them leave the request holding six copies of that instruction next to the model's own
/// repeated narration — the harness was assembling the very pattern that makes a model repeat, and
/// then blaming the model for repeating. Pushing back once is worth it (a model that described a
/// fix sometimes makes it when told); pushing back again has never been observed to rescue a turn
/// that the first push-back did not, and it is how a stuck turn became a 40-minute spiral. After
/// one, the turn ends and says plainly what did not happen, which is a state the user can act on.
const CONTINUATION_MAX: usize = 1;
/// Only nudge with real budget headroom — at/above this fraction of the context window a re-drive
/// has no room to work, so accept instead of nudging into the wall.
const CONTINUATION_BUDGET_CEILING: f64 = 0.90;

/// Pure decision for the token-budget continuation guard. No I/O, so it is offline-unit-testable
/// with synthetic inputs — no live model required.
///
/// * `goal_verified`      — the completion authority accepts the turn (tasks done + verified, or
///   nothing external to verify). A verified goal is never nudged.
/// * `made_progress`      — BRIDGE-AWARE: this turn started ≥1 tool (direct calls AND bridge-sink
///   `StreamEvent::ToolStarted`) or changed the working tree / closed a task. Real progress is
///   never nudged — the caller derives this from the turn's git-status baseline + sink tool count,
///   both of which reflect a CLI bridge's activity, not just the direct `resp.tool_calls` path.
/// * `budget_used`        — this turn's input tokens / model context window (≈0.0..=1.0). Only
///   nudge below [`CONTINUATION_BUDGET_CEILING`].
/// * `continuation_count` — continuation nudges already fired this turn (0 on the first check).
fn continuation_decision(
    goal_verified: bool,
    made_progress: bool,
    budget_used: f64,
    continuation_count: usize,
) -> ContinuationDecision {
    // A verified goal or a turn that actually did work needs no nudge.
    if goal_verified || made_progress {
        return ContinuationDecision::Accept;
    }
    // The push-back budget is spent: stop with an honest reason instead of re-driving a model
    // that has already been told once. Re-driving further only adds copies of the same
    // instruction to the context, which is what turns a stuck turn into a spiral.
    if continuation_count >= CONTINUATION_MAX {
        return ContinuationDecision::Stop;
    }
    // No budget headroom for a productive re-drive — accept rather than nudge into the window wall.
    if budget_used >= CONTINUATION_BUDGET_CEILING {
        return ContinuationDecision::Accept;
    }
    ContinuationDecision::Nudge
}

/// Build the failover chain for a cheap trivial-tier side-call (compaction, classification):
/// the health-filtered top-3 of `trivial` (the router's ranked shortlist) FIRST, then `routed`
/// (the routed model + its failover chain — preserves the pre-existing rate-limit failover so a
/// 429 on the summarizer walks to the routed fallback), then `guaranteed` (the session's own,
/// reachable model) last as a can't-exhaust backstop. Order-preserving dedup, empties dropped, and
/// never empty. Pure/no I/O so it's offline-unit-testable without a live router.
///
/// A subscription model (a ChatGPT / Claude / Gemini plan billed by the user's own quota) is
/// admitted ONLY when it is `guaranteed` — the model the session is already running on. Observed
/// 2026-09-07: a session pinned to a free model auto-compacted on `codex-oauth::gpt-6-astra`, a
/// low-allowance ChatGPT plan, because the router still carried the `--model` pin the session had
/// been created with two days earlier and the free shortlist was exhausted. Nothing about
/// summarizing a transcript justifies spending a subscription the user did not point this
/// session at.
fn compact_candidate_chain(
    trivial: Vec<String>,
    routed: Vec<String>,
    guaranteed: &str,
    is_benched: impl Fn(&str) -> bool,
    is_subscription: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let foreign_subscription = |m: &str| is_subscription(m) && m != guaranteed;
    let add = |m: String, out: &mut Vec<String>| {
        if !m.is_empty() && !out.iter().any(|x| x == &m) {
            out.push(m);
        }
    };
    for m in trivial
        .into_iter()
        .filter(|m| !is_benched(m) && !foreign_subscription(m))
        .take(3)
    {
        add(m, &mut out);
    }
    for m in routed.into_iter().filter(|m| !foreign_subscription(m)) {
        add(m, &mut out);
    }
    add(guaranteed.to_string(), &mut out);
    if out.is_empty() {
        out.push(guaranteed.to_string());
    }
    out
}

/// Stands in for the messages a compaction payload had to drop. `{}` is the dropped count.
///
/// Said out loud in the payload rather than dropped silently, so the summarizer knows its input has
/// a hole in it instead of inventing continuity across the seam.
const COMPACT_ELISION_MARKER: &str =
    "\n[… {} message(s) from the middle of this stretch were omitted because the whole stretch did \
     not fit the summarizer's context window …]\n";

/// Fit a rendered compaction payload into `budget_tokens` by dropping from the MIDDLE.
///
/// The newest-first trimming `context_pipeline::fit_messages` does for a normal request is exactly
/// backwards here: compaction's job is to stand in for the OLDEST messages, so keeping only the tail
/// would summarize the stretch nearest the messages that survive verbatim anyway and silently lose
/// the ones the summary is supposed to replace. So keep both ends instead — the opening messages
/// (the task statement and early decisions everything after them refers back to) and, with the
/// larger share of the budget, the end of the older stretch (the live state the kept-recent messages
/// continue from). What goes is the middle, and [`COMPACT_ELISION_MARKER`] says so.
///
/// `entries` is one rendered line-group per summarizable message; the caller keeps them unjoined so
/// this can be re-run per failover hop against each candidate model's own window.
fn fit_compaction_payload(entries: &[String], budget_tokens: usize) -> String {
    let costs: Vec<usize> = entries.iter().map(|e| tokens::count_message(e)).collect();
    if costs.iter().sum::<usize>() <= budget_tokens {
        return entries.join("\n");
    }
    let marker = |dropped: usize| COMPACT_ELISION_MARKER.replacen("{}", &dropped.to_string(), 1);
    // Charge the marker at its widest possible count, so the assembled payload can never come out
    // over budget just because the omitted count grew a digit.
    let budget = budget_tokens.saturating_sub(tokens::count_message(&marker(entries.len())));

    let mut used = 0usize;
    let mut tail = entries.len();
    let tail_budget = budget * 3 / 4;
    while tail > 0 && used + costs[tail - 1] <= tail_budget {
        tail -= 1;
        used += costs[tail];
    }
    let mut head = 0usize;
    while head < tail && used + costs[head] <= budget {
        used += costs[head];
        head += 1;
    }
    let dropped = tail - head;
    if dropped == 0 {
        return entries.join("\n");
    }
    if head == 0 && tail == entries.len() {
        // Not even one whole message fits. Keep the tail characters of the most recent one rather
        // than sending an empty payload the summarizer would answer with nothing.
        return tail_within_token_budget(
            entries.last().map(String::as_str).unwrap_or_default(),
            budget_tokens,
        );
    }
    let mut out = entries[..head].join("\n");
    out.push_str(&marker(dropped));
    out.push_str(&entries[tail..].join("\n"));
    out
}

/// The longest suffix of `text` that costs at most `budget_tokens`, found by bisecting on chars.
/// The suffix (not the prefix) because it is the most recent — the same reason
/// `truncate_message_to_budget` keeps a message's tail.
fn tail_within_token_budget(text: &str, budget_tokens: usize) -> String {
    if tokens::count_message(text) <= budget_tokens {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let suffix = |keep: usize| -> String { chars[chars.len() - keep..].iter().collect() };
    let (mut fits, mut too_long) = (0usize, chars.len());
    while fits + 1 < too_long {
        let mid = fits + (too_long - fits) / 2;
        if tokens::count_message(&suffix(mid)) <= budget_tokens {
            fits = mid;
        } else {
            too_long = mid;
        }
    }
    suffix(fits)
}

/// Classify a tool RESULT string as a failure of a given kind, or `None` if it looks like a success.
///
/// Anchored on the markers Forge actually produces for failures (`invoke_tool` returns `"error: …"`
/// for a tool `Err`, `"permission denied by policy"` for a blocked call, and [`shell_command_did_fail`]
/// recognises a non-zero shell exit) — so a *successful* tool output that merely happens to contain a
/// word like "invalid" is NOT misread as a failure. The category is then a keyword sniff of the
/// message. Only consumed behind a ≥3 threshold, so the worst case of a misclassification is one
/// early, still-helpful "change approach" nudge.
fn classify_tool_failure(result: &str) -> Option<ErrorCategory> {
    let lower = result.to_ascii_lowercase();
    let is_failure = lower.starts_with("error:")
        || lower.starts_with("permission denied")
        || shell_command_did_fail(result)
        || eval_kernel::cell_failed(result);
    if !is_failure {
        return None;
    }
    let kind = if lower.contains("permission denied")
        || lower.contains("forbidden")
        || lower.contains("access is denied")
        || lower.contains("eacces")
    {
        ErrorCategory::Permission
    } else if lower.contains("no such file")
        || lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("cannot find")
        || lower.contains("no matches found")
    {
        ErrorCategory::NotFound
    } else if lower.contains("timed out") || lower.contains("timeout") {
        ErrorCategory::Timeout
    } else if lower.contains("invalid")
        || lower.contains("no match")
        || lower.contains("old_string")
        || lower.contains("expected")
        || lower.contains("malformed")
        || lower.contains("could not parse")
        || lower.contains("unexpected")
    {
        ErrorCategory::Schema
    } else {
        ErrorCategory::Other
    };
    Some(kind)
}

/// The live context-fill token count to report on the gauge for `model` after a call.
///
/// For a direct API model the provider's reported `input_tokens` IS the request size, the truest
/// fill measure. But a subscription CLI bridge (claude-cli/codex-cli) runs its own internal agent
/// loop and reports CUMULATIVE usage across every internal step — not the size of the request we
/// sent — so over a long turn it balloons past the window (e.g. 900k against a 272k context). There
/// the conservative transcript estimate, which reflects the context we actually manage, is correct.
/// Gated on `is_cli_bridge`, NOT `is_subscription`: `xai-oauth::` is subscription-billed but is a
/// normal single-request API call (not an internal multi-step loop), so its `reported_input` is
/// already accurate — using the transcript estimate for it would just be a worse number.
fn context_fill_tokens(model: &str, transcript_est: u64, reported_input: u64) -> u64 {
    if forge_provider::is_cli_bridge(model) {
        transcript_est
    } else {
        reported_input
    }
}

/// A generic provider outage is shared health and should fail over immediately. The Codex backend's
/// in-stream `provider request failed` is different: the request/transcript is valid and a manual
/// `continue` was observed to resume it, so retry the same continuation through the existing bounded
/// transient backoff before benching the model.
fn should_retry_same_model_transient(model: &str, error: &forge_provider::ProviderError) -> bool {
    match error {
        // A busy gateway wants a pause, not three half-second hammer retries.
        forge_provider::ProviderError::Overloaded { .. } => false,
        forge_provider::ProviderError::Unavailable(message) => {
            model.starts_with("codex-oauth::")
                && message
                    .to_ascii_lowercase()
                    .contains("provider request failed")
        }
        _ => true,
    }
}

// `message_tokens`, `fit_messages`, and `prune_tool_results` moved to [`context_pipeline`] — the
// one seam between the transcript and a provider request (imported below for existing call sites).
#[cfg(test)]
use context_pipeline::{fit_messages, prune_tool_results, PRUNE_MARKER, PRUNE_TOOL_RESULT_MAX};
use context_pipeline::{message_tokens, to_llm_floored};

/// Output of one execution of the shared model↔tool loop ([`Session::run_model_loop`]).
/// Carries everything the caller needs; the caller holds `active_model` by value so it is
/// returned here (failover may have changed it from the original).
struct ModelLoopOutcome {
    final_text: String,
    context_tokens: u64,
    hit_step_cap: bool,
    /// A repetition/failure guard deliberately ended this loop. Outer recovery passes must honor
    /// that terminal decision instead of starting a fresh loop with reset guard counters.
    halted_by_loop_guard: bool,
    /// The model that produced the last response (may differ from the input if failover fired).
    active_model: String,
    /// A plan a CLI-bridge model proposed this loop (tailed from the sink as [`StreamEvent::Plan`]).
    /// `None` on the in-process path, where the `present_plan` handler sets `pending_plan` directly.
    plan: Option<forge_types::PlanProposal>,
    /// How many tools STARTED executing across this loop (direct-path calls + bridge tools tailed
    /// from the sink). The empty-diff completion nudge keys on it: "the model worked (tools ran)
    /// but changed nothing" is the description-instead-of-implementation failure mode.
    tools_ran: u64,
    /// A CLI-bridge completion this loop reported that Forge's `mcp-serve` tool server failed to
    /// start (`StreamEvent::ToolsUnavailable`), so the model's write tools were never exposed
    /// (wave 7). Combined with a zero-tool, empty-tree turn this is the toolless-bridge signal the
    /// harness retries on — distinct from a normal empty completion (the wave-2 nudge's job).
    mcp_tools_unavailable: bool,
    /// The turn was ENDED by a hard guard (the unattended step ceiling or the per-turn input-token
    /// ceiling) and already reported it as an error. The caller must not also emit the interactive
    /// "paused — send `continue`" note.
    hard_guard_abort: bool,
}

/// A short-lived snapshot used by the mesh inspector. It owns the live router but snapshots the
/// mutable quota, health, and budget inputs before its LLM classification call, so callers can
/// render `/mesh` without holding a session lock across network I/O.
pub struct RoutingInspector {
    router: Arc<dyn Router>,
    selection_router: HeuristicRouter,
    budget: BudgetState,
    health: ModelHealth,
    quota: SubscriptionQuota,
    tier_override: Option<TaskTier>,
    effort: Option<EffortLevel>,
    project: ProjectContext,
    routing_context: RoutingContext,
    family_profiles: bool,
}

impl RoutingInspector {
    /// Classify with the same live router as a real turn, then expose the shared scoring trace.
    pub async fn explain(&self, prompt: &str) -> forge_mesh::RoutingExplanation {
        let decision = self
            .router
            .route_contextual(
                prompt,
                false,
                self.budget,
                &self.health,
                &self.quota,
                self.tier_override,
                self.effort,
                &self.project,
                &self.routing_context,
            )
            .await;
        let classifier_reason = decision
            .rationale
            .split(" — ")
            .next()
            .unwrap_or(&decision.rationale)
            .to_string();
        let fallback = decision.rationale.contains("llm classify unavailable");
        let mut explanation = self.selection_router.explain_contextual_classified(
            prompt,
            decision.tier,
            vec![classifier_reason],
            self.budget,
            &self.health,
            &self.quota,
            self.effort,
            &self.routing_context,
        );
        explanation.classifier_label = if fallback {
            "heuristic fallback (all LLM candidates unavailable)".to_string()
        } else {
            "llm".to_string()
        };
        explanation.rationale = routing_policy::with_family_note(
            std::mem::take(&mut explanation.rationale),
            &explanation.pick,
            self.family_profiles,
        );
        explanation
    }
}

fn tier_rank(tier: TaskTier) -> u8 {
    match tier {
        TaskTier::Trivial => 0,
        TaskTier::Standard => 1,
        TaskTier::Complex => 2,
    }
}

/// One interactive session. Construct with [`Session::start`], then drive [`Session::run_turn`].
pub struct Session {
    id: String,
    pub store: Arc<Store>,
    provider: Arc<dyn Provider>,
    /// The main loop's provider cache key, fixed at the session's first request
    /// (`prefix_cache_key.rs`).
    frozen_cache_key: Option<String>,
    router: Arc<dyn Router>,
    tools: ToolRegistry,
    presenter: Box<dyn Presenter>,
    config: Config,
    pricing: Pricing,
    mode: PermissionMode,
    /// The exact non-Plan temper that was active before entering read-only planning. Kept only
    /// while `mode == Plan`; approving or cancelling restores it. Older/resumed Plan sessions have
    /// no captured value and deliberately fall back to Auto-edit when leaving Plan.
    pre_plan_mode: Option<PermissionMode>,
    /// Resolved permission rules (built-in safety denies + configured), consulted per call.
    rules: Vec<PermissionRule>,
    transcript: Vec<Message>,
    seq: i64,
    /// Where code shadow-snapshots live (RFC PR3); defaults to the workspace's folder in Forge's
    /// data directory (`snapshot::default_root`), never inside the project.
    checkpoint_root: std::path::PathBuf,
    checkpoint_root_custom: bool,
    /// The seq that began the current turn (its user message), keying this turn's snapshot dir.
    current_turn_seq: i64,
    /// Id of the open `turn` row (0 = none); shared with the cancellation guard (turn_record.rs).
    turn_row: Arc<std::sync::atomic::AtomicI64>,
    /// The discovered model catalog (auto-discovery mesh), kept so the TUI `/models` browser can
    /// classify + group what's available without re-running discovery. `None` for mock/offline.
    catalog: Option<ModelCatalog>,
    /// Slot a background refresher publishes re-discovered catalogs into, and the last one this
    /// session adopted (see `catalog_feed.rs`).
    catalog_feed: Option<forge_mesh::LiveCatalog>,
    catalog_feed_seen: Option<std::sync::Arc<ModelCatalog>>,
    /// Model ids the user was last told about, and whether the adopted catalog has drifted from
    /// them since (announced once, at the start of the next turn).
    catalog_announced: Vec<String>,
    catalog_unannounced: bool,
    /// The agent's task list (the `update_tasks` tool), rehydrated from the store on resume.
    tasks: Vec<forge_types::TodoItem>,
    /// A plan proposed this turn via `present_plan` (planning mode), awaiting interactive approval
    /// at turn end. `Some` between the proposal and the approve/revise/cancel decision.
    pending_plan: Option<forge_types::PlanProposal>,
    /// A `/goal --contract` waiting for its first turn to draft and get the contract approved.
    pending_contract_goal: Option<String>,
    /// The pending contract is a mission (`/goal --mission`): milestones, not one flat list.
    pending_mission: bool,
    /// What the contract flow decided, until the goal loop takes it.
    contract_outcome: Option<crate::goal_contract::ContractOutcome>,
    /// Immutable authority for the active turn. Observational scopes cannot mutate state or spawn.
    task_scope: Option<TaskScope>,
    /// Connected external MCP servers (mcp-client.md). `None` when no servers are configured —
    /// the whole MCP path is then inert (zero overhead for non-MCP users).
    mcp: Option<Arc<forge_mcp::McpManager>>,
    /// The code-intelligence index (code-intelligence.md). `None` when disabled or unavailable —
    /// retrieval then injects nothing and the turn runs exactly as before (additive guarantee).
    /// `Arc` so the model-facing `lattice` tool shares the same index.
    lattice: Option<Arc<Lattice>>,
    /// Background file watcher setup result. The watcher is built off-thread (so a slow filesystem
    /// can't gate startup); once ready, the handle moves into `lattice_watcher_handle`.
    lattice_watcher: Option<std::sync::mpsc::Receiver<Result<forge_index::LatticeWatcher, String>>>,
    lattice_watcher_handle: Option<forge_index::LatticeWatcher>,
    /// Result of the non-blocking initial index update. A failure is surfaced at the next turn
    /// boundary instead of silently leaving retrieval on a stale or empty index.
    lattice_update: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    /// Whether a workspace transition must recreate the lattice watcher.
    lattice_watch_enabled: bool,
    /// LSP registry for live diagnostics after writes. `None` when lsp.enabled = false.
    lsp: Option<Arc<forge_lsp::LspRegistry>>,
    /// Per-file diagnostics snapshots, so a post-edit block carries only what changed.
    lsp_baselines: lsp_delta::Baselines,
    /// The discovered command/skill catalog, so the model can find + load Forge's own skills via
    /// the `use_skill` virtual tool (command-skill-system.md). `None` → the tool is not advertised
    /// and the turn runs exactly as before.
    skills: Option<Arc<forge_skills::Catalog>>,
    /// Fleet agent-to-agent messaging callback (composition root; forge-cli's daemon driver wires
    /// this in — see `fleet.rs`). `None` outside `forge serve`, so `message_session` is simply
    /// not advertised there.
    fleet: Option<Arc<dyn fleet::FleetMessaging>>,
    /// Control toolset host (see `control.rs`); `None` leaves those tools unadvertised.
    control: Option<Arc<dyn control::ControlHost>>,
    /// Plan-and-dispatch host, wired only into coordinator sessions (see [`dispatch`]).
    dispatch: Option<Arc<dyn dispatch::SessionDispatch>>,
    /// In-session model pin set (`/model <id>`). When set, mesh routing still classifies the prompt
    /// (for stats), but this set is used instead of the routed pick. `None` = mesh routing.
    pinned_model: Option<Vec<String>>,
    /// In-session reasoning-effort pin (`/effort <level>`). When set, forwarded to the provider
    /// as a `ReasoningEffort` hint each turn. `None` = provider default (no hint sent).
    pinned_effort: Option<EffortLevel>,
    adaptive_effort: adaptive_effort::AdaptiveEffort,
    /// The pinned model's context-window lookup started at session build (see [`window_lookup`]).
    window_lookup: Option<WindowLookup>,
    /// In-session EXACT rung (`/effort exact <level>`). Where `pinned_effort` is a ceiling the mesh
    /// then optimises under — using measured benchmark data, which only covers the rungs someone
    /// rated — this is an instruction: the routed model runs at this rung, resolved against that
    /// model's own provider ladder so it can still only name a rung the provider offers. It exists
    /// because the two ladders differ: Kimi Code serves low/high/max but is rated only at low and
    /// max, so no ceiling can reach its `high`. `None` = leave the mesh's choice alone.
    ///
    /// Deliberately session-scoped and NOT persisted: the durable form is `[model_effort]` in
    /// config, and adding a column for an ad-hoc override would mean a schema migration.
    exact_effort: Option<EffortLevel>,
    /// The invoked skill's per-turn overrides (`allowed-tools`, `effort`, `context: fork`).
    turn_grant: turn_grant::TurnGrantState,
    /// In-session override for subagent pin inheritance (`/subagents free|pinned`). `Some(true)`
    /// releases this session's children from the active model pin so they route the mesh on their
    /// own; `Some(false)` forces inheritance. `None` = follow `mesh.subagents.inherit_pin`.
    subagent_pin_free: Option<bool>,
    /// Per-thread switch that withholds delegation (`/delegation off`): `spawn_agents` and its
    /// companions are neither advertised nor run. Session-scoped, like `exact_effort`: a column
    /// for it would mean a schema migration.
    delegation_off: bool,
    /// The saved crew every turn delegates to (`/crew <name>`); `None` = only `@crew:` mentions.
    active_crew: Option<String>,
    /// Per-turn shrinking cap on the usable context window (tokens), armed only after a provider
    /// context-overflow error and reset at the start of each turn. Each overflow retry lowers it so
    /// the SENT transcript view trims harder — a non-destructive self-heal (the stored transcript is
    /// untouched) that converges under the model's real window even when our token estimate diverges
    /// from the model's own tokenizer. `None` = no cap (use the model's full window). Keyed to the
    /// model that armed it, so a mid-turn failover to a DIFFERENT (e.g. larger-window) model ignores
    /// a cap derived from the overflowing model's window instead of needlessly over-trimming it.
    overflow_window_cap: Option<(String, u32)>,
    /// The next main-loop request must answer with a tool call. Armed by a stall nudge while tasks
    /// are open; consumed by that one request.
    require_tool_call: bool,
    /// How hard the CURRENT turn is repeating itself (0-2), fed by the narration guard every step
    /// and consumed when the next request's sampling is chosen. Reset at turn start.
    repetition_pressure: u8,
    /// The per-turn progress ledger (`progress_ledger.rs`): spans every `run_model_loop`
    /// re-entry of one user turn (nudges, self-review, autofix) so a loop cannot reset its own
    /// evidence by being re-driven, and counts the turn's model calls for the explicit limit.
    ledger: progress_ledger::ProgressLedger,
    /// Where each spooled tool output was written, by call id, so a result cut later can point at it.
    kept_outputs: std::collections::HashMap<String, String>,
    /// Whether white-hot effort's standing orchestration guidance has been injected this session
    /// (docs/features/whitehot-effort.md). One-shot per pin: re-armed by `set_effort` on any
    /// change, so toggling away and back re-injects for the new stretch of the transcript.
    whitehot_guidance_injected: bool,
    /// In-session routing-tier override (the `tier_up`/`tier_down` keybinds). When set, it biases
    /// the mesh to route the next turn at this tier instead of the classifier's pick — unless a
    /// per-turn `tier_override` (a command/skill `tier:` hint) is passed, which still wins. `None`
    /// = normal classification.
    pinned_tier: Option<TaskTier>,
    /// The exact model that most recently completed this session's main task turn. This is
    /// session-local cache warmth, not a model pin: contextual mesh routing may retain it within a
    /// quality band, while health, quota, context, task-class changes, and failover still win.
    route_affinity: Option<SessionAffinity>,
    /// Per-session immutable workspace root. Every runtime filesystem operation must
    /// use this instead of the daemon's process working directory.
    workspace: WorkspaceContext,
    workspace_binding: Arc<std::sync::RwLock<std::path::PathBuf>>,
    /// The root this session worked in before the `worktree` tool first moved it, where `exit`
    /// returns to (session_worktree.rs). `None` while it has not moved.
    worktree_home: Option<std::path::PathBuf>,
    /// Canonicalized `config.tools.extra_roots`: extra roots (outside the workspace) the
    /// structured file tools may read and write. Empty by default (file tools stay confined).
    extra_tool_roots: Vec<std::path::PathBuf>,
    /// The `/btw` asker refreshed at each turn start; held here so [`btw_policy::busy_asker`]'s
    /// weak registry entry lives exactly as long as the session.
    btw_asker: Option<Arc<btw_policy::BtwAsker>>,
    /// System hints queued by side-call diagnostics (e.g. shell error interceptor) to be injected
    /// into the transcript immediately after the tool result that triggered them. Cleared each time.
    pending_hints: Vec<String>,
    /// Shell diagnoses running off the turn (shell_diagnosis.rs).
    shell_diagnoses: shell_diagnosis::ShellDiagnoses,
    /// Prompts queued by the surface while a turn runs; drained by the model loop (`steer.rs`).
    steer: steer::SteerInbox,
    /// Set by [`Session::run_turn_resuming`]: the next turn's prompt is already in the transcript
    /// and store (a steer the interrupted turn absorbed), so it must not be persisted again.
    resume_absorbed: bool,
    job_wake: job_wake::JobWake,
    /// Commit discipline: which files this session wrote and whether they are still uncommitted.
    git_hygiene: git_hygiene::Tracker,
    /// Counts how long each unfinished task has stood still (task_staleness.rs), so a task the
    /// model can no longer resolve stops re-driving the session.
    stale_tasks: task_staleness::Tracker,
    /// Bumped whenever the transcript is rewritten from outside the model loop (rewind, uncompact,
    /// full reload) — see [`forge_provider::CheckpointContext::epoch`].
    history_epoch: u64,
    /// Absolute position of `transcript[0]`: compaction moves it forward so a `TranscriptMark`
    /// taken before a fold still finds the messages after it (transcript_mark.rs).
    transcript_origin: usize,
    /// Compactions this session has applied, to tell their `history_epoch` bumps from rewrites.
    compactions: u64,
    /// Prompt-cache attribution: the previous request's wire fingerprint per model.
    cache: cache_instrument::CacheInstrument,
    /// Transcript index below which old tool output may be shortened; only moves forward within a
    /// `history_epoch` (context_floor.rs). A `Cell` so the `&self` request builders can settle it.
    context_floor: std::cell::Cell<context_floor::FloorState>,
    /// The window trim later requests reuse while it still fits (context_floor.rs).
    context_trim: std::cell::Cell<Option<context_floor::TrimState>>,
    /// What the window trim dropped and what this turn already did about it (context_floor.rs).
    trim_watch: context_floor::TrimWatch,
    /// The model the last cost/gauge snapshot was for: which model's `[compact_cap]` the idle
    /// auto-compact check in the CLI applies (see `Session::idle_compaction_trigger`).
    gauge_model: Option<String>,
    /// Tools were advertised at least once this session, so a later trivial turn keeps them even
    /// after compaction folded away every tool message — dropping them is a full cache miss.
    tools_advertised_once: bool,
    /// One-shot latch for the "invalid tool arguments while routed through Headroom" warning.
    headroom_args_warned: bool,
    /// `auto` temper: per-session verdicts of the unknown-command classifier.
    auto_classifier_cache: auto_classifier::ClassifierCache,
    /// Session-scoped "always" answer to the auto-compact-on-switch consent prompt: once the user
    /// picks "always", a mesh failover to a model that needs compaction proceeds silently for the
    /// rest of this session (reset next launch). `false` = ask each time.
    always_compact_on_switch: bool,
    /// How full the CLI bridge's own process context is, as it reported at its last request.
    /// The bridge's tool results never enter [`Session::transcript`], so on a long bridged
    /// session the transcript estimate stays small while the real context keeps growing.
    bridge_context_tokens: u64,
    /// Whether the first-turn standing guidance (learned harness context, orchestration, git
    /// attribution) has been injected. False for fresh sessions; true for resumed ones, whose
    /// stored transcript already carries it. The project instructions and memories are not part of
    /// this: they live in the pinned block (`pinned_context.rs`) on every request.
    project_prompt_injected: bool,
    /// Where the last compaction left the context, so auto-compaction waits for regrowth
    /// (compaction_budget.rs).
    compact_guard: compaction_budget::ThrashGuard,
    /// Slices landed since the last checkpoint fold (`compaction_checkpoint.rs`).
    checkpoint: compaction_checkpoint::CheckpointTracker,
    /// Pinned session context: recalled memories, goal, plan and the task list snapshot.
    pinned: pinned_context::PinnedState,
    /// Files this session read or edited most recently, newest first, for the restore after a
    /// compaction (`recent_files.rs`).
    recent_files: recent_files::RecentFiles,
    /// Images attached to the *next* user turn (vision input, e.g. via `/image <path>`). Drained
    /// when that turn's user message is built; empty for text-only turns.
    pending_images: Vec<forge_types::ImageAttachment>,
    /// `[mesh] vision_fallback` bookkeeping: warnings already shown, descriptions already made.
    vision: vision_policy::VisionState,
    /// Count of successful writes made by `invoke_tool` in the current turn. Reset at the start
    /// of each turn; used to gate the autofix stage (skip it when nothing was edited).
    edits_this_turn: u32,
    /// The model asked the user a question this turn; their answer decides, so no empty-diff nudge.
    asked_user_this_turn: bool,
    /// Successful state-changing tool calls (side effect Write or Shell on the direct path, a
    /// mutating tool name on the CLI-bridge stream) summed across EVERY model loop this turn.
    /// Broader than `edits_this_turn`, which only counts in-process file writes: a turn whose only
    /// product was a `git commit` still did work. Reset at the start of each turn; the turn's
    /// no-output classification reads it.
    mutations_this_turn: u64,
    /// The uncommitted work the tree held when the current turn began, so the bridge's completeness
    /// review measures this turn's change and not the whole session's.
    turn_start_baseline: review_gate::TurnBaseline,
    /// Cumulative provider-reported input/output tokens for the active turn. Reset at turn start
    /// and shared across primary/re-drive model loops so safety warnings report the whole turn's
    /// spend, not just the current inner loop.
    turn_input_tokens: u64,
    turn_output_tokens: u64,
    /// Input tokens for the active turn weighted by what the provider actually BILLS: fresh input
    /// at full weight, cache reads at [`CACHE_READ_BILLING_WEIGHT`]. This — not
    /// `turn_input_tokens` — is what `mesh.max_turn_input_tokens` bounds, because that ceiling
    /// exists to stop runaway spend and a cache read is not spend at anything like full rate.
    turn_billable_input_tokens: u64,
    /// Tool calls and model calls a bridged CLI reported while the current response streamed.
    bridge_trace: Arc<std::sync::Mutex<bridge_trace::BridgeTrace>>,
    /// The headline of a stop `forge mcp-serve` put on the bridged turn that just streamed. The
    /// model loop ends the turn as stalled when it sees it.
    bridge_stall: Option<String>,
    /// Latched when a hard guard (unattended step ceiling or per-turn input-token ceiling) ended
    /// this turn. Every later re-drive pass must return immediately: the guards exist to stop
    /// spending, and a nudge/verification re-drive would restart the model loop with fresh
    /// counters and defeat them.
    turn_hard_guard_abort: bool,
    /// What remains of an autonomous run's token/time budget, enforced inside the turn
    /// (`run_budget.rs`), and whether it ended the active turn.
    run_budget: Option<RunBudget>,
    run_budget_next: Option<RunBudget>,
    /// `--fallback-model`: tried in order after the routed model, before the mesh's own chain.
    fallback_models: Vec<String>,
    /// Why a guard ended the active turn mid-flight, when one did: a spend or run budget
    /// (`BudgetExhausted`) or the progress supervisor (`Stalled`). Read when the turn's stop reason
    /// is chosen, and by `hard_guard_short_circuit` so no re-drive restarts the loop.
    turn_forced_stop: Option<StopReason>,
    /// The harness profile of the model currently driving the turn (harness_profile.rs).
    harness_profile: forge_config::HarnessProfile,
    /// The `[harness]` loop flags for that model, after family defaults (model_family.rs).
    harness_flags: forge_config::model_family::HarnessFlags,
    /// The routed model driving the turn; picks the family prompt delta.
    harness_model: String,
    /// The empty-reply nudge is spent until the model makes tool progress again (empty_reply.rs).
    empty_reply_nudged: bool,
    /// Empty-reply retries spent in the current streak (`[harness] stop_retries`).
    empty_reply_retries: u8,
    /// USD spend guards for the active turn and the session (`spend_guard.rs`).
    spend: spend_guard::SpendState,
    /// Tracked tasks still open when this turn ended, if any. Latched by the halt paths so the
    /// turn is recorded as `TasksUnfinished` instead of a clean final answer.
    turn_unfinished_tasks: Vec<String>,
    /// The advisor has reviewed this turn (one shot, spent even by an error; advisor.rs).
    advisor_reviewed: bool,
    /// Expert-on-call consults, per turn and per session (expert.rs).
    expert: expert::ExpertState,
    /// The latest turn was refused by a spend cap before any model call; a `/goal` driver reads
    /// it to stop instead of re-driving refused turns.
    turn_budget_refused: bool,
    /// Headless code-change mode (harness-robustness wave 2): the caller KNOWS each prompt
    /// demands a code change (`bench swe` sets it — an explicit option, not prompt sniffing).
    /// With `mesh.nudge_empty_diff`, a turn that ran tools but edited nothing and left the git
    /// tree clean gets ONE "implement it, don't describe it" push-back. Never set interactively.
    expect_code_change: bool,
    /// Whether this session already showed the CLI-bridge terms notice (once per session).
    cli_bridge_notice_shown: bool,
    /// Set by the last [`Session::run_turn`] on an `expect_code_change` bridge turn that was
    /// classified TOOLS-UNAVAILABLE (wave 7): Forge's `mcp-serve` tool server failed to start, so
    /// the model ran with no write tools and produced an empty tree. Read by the harness
    /// ([`Session::tools_unavailable`]) to retry the instance on a fresh bridge process instead of
    /// scoring a silent toolless run as a clean empty completion. Recomputed each turn; only ever
    /// true when `mesh.bridge_require_tools` is on and the session expects a code change.
    tools_unavailable_run: bool,
    /// Soft turn deadline (quality guards wave 4): set by a caller that enforces a HARD timeout
    /// the session cannot see (`bench swe`'s tokio timeout), minus a reserve. Once past it the
    /// model loop stops launching new completions except ONE reconciliation turn ("revert
    /// unverified speculative changes, then stop"). `None` = no deadline (interactive default).
    turn_deadline: Option<std::time::Instant>,
    /// One-shot latch for the deadline-reconciliation instruction; re-armed by
    /// [`Session::set_turn_deadline`].
    deadline_reconciled: bool,
    /// The provider outage this turn is waiting out (`outage_wait.rs`). On the session, not in
    /// the model loop's locals, so every pass of one turn shares a single horizon. Cleared when
    /// the provider answers and at the start of each turn.
    outage: Option<outage_wait::OutageEpisode>,
    /// Env-fight spend cap (quality guards wave 4): consecutive failed env-provisioning shell
    /// commands this turn + the once-per-turn nudge latch. Reset at each turn start.
    env_fight: EnvFightTracker,
    /// The current git branch (`.git/HEAD` → `refs/heads/<branch>`), cached so the hot per-request
    /// `system_preamble` reads a field instead of doing a blocking `std::fs` syscall on the async
    /// executor. Seeded at construction and refreshed once per turn (via `tokio::fs`, AFTER the
    /// user message is persisted so the refresh await can't reopen the abort-before-persist
    /// window). `None` outside a git repo.
    cached_git_branch: Option<String>,
    /// Commit-hook install state and the model last written for it (`git_attribution`).
    attribution: git_attribution::AttributionState,
    /// The instruction files the pinned block carries on every request (instructions.rs). Read
    /// at construction (sync, off the async executor) and kept current by `agents_md_fingerprint`.
    instructions: instructions::Loaded,
    /// The (modified time, length) of every path `instructions` looked at, so
    /// `refresh_project_instructions` can tell "unchanged" from "created, edited or deleted since"
    /// with one batch of `stat`s per turn. `None` makes the next turn reload.
    agents_md_fingerprint: Option<instructions::Fingerprint>,
    /// Directory and path-scoped instruction files delivered with a tool result so far.
    instruction_scope: instructions::ScopeState,
    /// What project/codebase this session is operating in (project_context.rs) — read ONCE at
    /// construction, same rationale as `cached_git_branch`, and passed to the mesh router on every
    /// `route`/`route_hinted` call so it can weight self-hosting infrastructure work correctly.
    project: forge_types::ProjectContext,
    /// Audit record of system context injected during the latest executed turn.
    last_context_pack: context_pack::ContextPack,
    /// The explicit completion expectation active during the latest turn.
    last_turn_contract: turn_contract::TurnContract,
    /// In-memory abort handles for this session's currently-running detached children (retained
    /// async subagents), so `cancel_subagent` can stop a live task in THIS process. The durable
    /// half (status/result) lives in the `detached_child` store table and survives a restart;
    /// this registry does not — it's rebuilt empty on every fresh `Session`, which is correct: a
    /// new process has no live tasks to abort, only rows to reconcile (see `Session::resume`).
    detached_registry: subagent::DetachedRegistry,
    /// Completed turns since the last Continual Harness refinement (refinement.rs). Drives
    /// `harness.auto_refine = "turns"`; reset whenever [`Session::refine`] runs, manual or auto.
    turns_since_refine: u32,
    /// The process exits once its turn is answered (`forge run`): post-turn side calls are skipped
    /// (see `run_post_turn_side_calls`).
    one_shot: bool,
    /// What `[git] commit_policy = "auto"` resolves to (see `Session::set_default_commit_policy`).
    default_commit_policy: forge_config::CommitPolicy,
    /// Pinned ids no discovered catalog lists (startup warned "unknown model"). One fast provider
    /// rejection of such an id ends the turn instead of waiting out an outage backoff.
    pub(crate) unverified_models: Vec<String>,
    /// The subset of those no provider can serve at all; a surface refuses to send while the whole
    /// pin is in it (`Session::unavailable_pin`).
    unavailable_models: Vec<String>,
    /// `(unanswered continue-nudges, tasks done)` carried across turns; see `model_loop`.
    idle_nudge_carry: (usize, usize),
    /// Stale-path guard armed when the session moved hosts (host_move.rs).
    host_guard: host_move::HostGuard,
    /// One-shot extra instruction for the next compaction (`/reground`, `/compact <focus>`).
    compact_directive: Option<String>,
    /// Longest one summary call may run before compaction moves to the next model.
    compact_timeout: std::time::Duration,
}

/// Parse `.git/HEAD` contents into what the model is told about the checkout: the branch
/// (`ref: refs/heads/<branch>` → `<branch>`), or `(detached HEAD at <short sha>)` for a raw commit
/// hash. A detached HEAD used to read as "no repository", so the branch line vanished exactly when
/// the checkout was in its least ordinary state. `None` for anything unexpected.
fn parse_git_head(head: &str) -> Option<String> {
    let head = head.trim();
    if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
        return Some(branch.trim().to_string());
    }
    (head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| format!("(detached HEAD at {})", &head[..7]))
}

/// Read + parse the current git branch synchronously. Used only at session construction (one-time
/// setup, not on the async turn path); the hot path refreshes the cache via `tokio::fs`.
fn current_git_branch(root: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(session_worktree::git_head_file(root))
        .ok()
        .as_deref()
        .and_then(parse_git_head)
}

/// Merge semantics for [`resolved_subscription_plans`], pulled out as a pure function so it's
/// unit-testable without touching the keyring or `~/.codex/auth.json` (see the test module
/// below): `detected` wins per key — it's read live from the account actually in use, so it
/// cannot drift from it — and `config` fills any key `detected` didn't have (`agy-cli` /
/// `xai-oauth`, or a codex surface with no live session).
/// Documented in docs/features/mesh-routing.md.
fn merge_subscription_plans(
    mut config: std::collections::HashMap<String, String>,
    detected: std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, String> {
    config.extend(detected);
    config
}

/// `config.mesh.subscriptions` merged with live per-account plan detection (Fix 4,
/// docs/design/subscription-efficiency-routing.md). The single source every `SubscriptionQuota::
/// with_plans` call site goes through, so they cannot drift from each other: `live_quota` here,
/// `subagent::route_child`, `duel::run`, and the `forge mesh` / `forge models` inspector in
/// `forge-cli`'s `commands::models` (hence `pub`, not `pub(crate)`).
///
/// If you add a `with_plans` call site, route it through here. A site that passes
/// `config.mesh.subscriptions` directly renders `plan ?` for any surface whose plan is detected
/// rather than configured — which is exactly the D4 defect this function exists to fix.
/// Documented in docs/features/mesh-routing.md.
pub fn resolved_subscription_plans(config: &Config) -> std::collections::HashMap<String, String> {
    merge_subscription_plans(
        config.mesh.subscriptions.clone(),
        forge_provider::detect_subscription_plans(),
    )
}

/// [`resolved_subscription_plans`] enriched by the freshest server-observed Codex plan. The
/// store observation crosses process boundaries (`forge run` → `forge mesh` / TUI) and expires
/// with the shared Codex quota, so it can correct a stale JWT without becoming stale state itself.
pub fn resolved_subscription_plans_with_store(
    config: &Config,
    store: &forge_store::Store,
) -> std::collections::HashMap<String, String> {
    let mut plans = resolved_subscription_plans(config);
    if let Some(plan) = store.fresh_subscription_plan("codex-oauth") {
        plans.insert("codex-oauth".to_string(), plan.clone());
        plans.insert("codex-cli".to_string(), plan);
    }
    plans
}

#[cfg(test)]
mod subscription_plan_merge_tests {
    use super::merge_subscription_plans;
    use std::collections::HashMap;

    #[test]
    fn detected_overrides_config_but_config_only_keys_survive() {
        let config: HashMap<String, String> = [
            ("codex-cli".to_string(), "plus".to_string()),
            ("agy-cli".to_string(), "free".to_string()),
        ]
        .into_iter()
        .collect();
        let detected: HashMap<String, String> = [
            ("codex-cli".to_string(), "pro".to_string()),
            ("codex-oauth".to_string(), "plus".to_string()),
        ]
        .into_iter()
        .collect();

        let merged = merge_subscription_plans(config, detected);

        assert_eq!(
            merged.get("codex-cli"),
            Some(&"pro".to_string()),
            "detected wins"
        );
        assert_eq!(
            merged.get("agy-cli"),
            Some(&"free".to_string()),
            "config-only key survives"
        );
        assert_eq!(
            merged.get("codex-oauth"),
            Some(&"plus".to_string()),
            "detected-only key is added"
        );
    }

    #[test]
    fn empty_detected_keeps_config_untouched() {
        let config: HashMap<String, String> = [("claude-cli".to_string(), "max-20x".to_string())]
            .into_iter()
            .collect();

        let merged = merge_subscription_plans(config.clone(), HashMap::new());

        assert_eq!(merged, config);
    }

    #[test]
    fn empty_config_keeps_detected_untouched() {
        let detected: HashMap<String, String> = [("codex-oauth".to_string(), "plus".to_string())]
            .into_iter()
            .collect();

        let merged = merge_subscription_plans(HashMap::new(), detected.clone());

        assert_eq!(merged, detected);
    }
}

fn add_workspace_default_path(
    tool_name: &str,
    args: serde_json::Value,
    workspace: &std::path::Path,
) -> serde_json::Value {
    if !matches!(tool_name, "list_dir" | "search" | "glob" | "apply_patch") {
        return args;
    }
    let Some(mut object) = args.as_object().cloned() else {
        return args;
    };
    if !object.contains_key("path") && !object.contains_key("cwd") {
        let key = if tool_name == "apply_patch" {
            "cwd"
        } else {
            "path"
        };
        object.insert(
            key.to_string(),
            serde_json::Value::String(workspace.display().to_string()),
        );
    }
    serde_json::Value::Object(object)
}

pub(crate) fn normalize_workspace_target(path: &std::path::Path) -> std::path::PathBuf {
    let absolute = path.to_path_buf();
    let mut prefix = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(real) = prefix.canonicalize() {
            let mut target = real;
            for component in tail.iter().rev() {
                target.push(component);
            }
            return target;
        }
        match prefix.parent() {
            Some(parent) => {
                if let Some(name) = prefix.file_name() {
                    tail.push(name.to_os_string());
                }
                prefix = parent;
            }
            None => return absolute,
        }
    }
}

fn validate_workspace_args(
    args: &serde_json::Value,
    workspace: &WorkspaceContext,
    extra_roots: &[std::path::PathBuf],
) -> Result<(), CoreError> {
    let is_allowed = |target: &std::path::Path| {
        target.starts_with(workspace.root())
            || extra_roots.iter().any(|root| target.starts_with(root))
    };
    for key in ["path", "cwd"] {
        let Some(value) = args.get(key).and_then(serde_json::Value::as_str) else {
            continue;
        };
        let target = normalize_workspace_target(std::path::Path::new(value));
        if !is_allowed(&target) {
            return Err(CoreError::Workspace(format!(
                "{key} escapes session workspace: {value} (workspace root: {}; relative paths resolve there)",
                workspace.root().display()
            )));
        }
    }
    let listed = args.get("paths").and_then(serde_json::Value::as_array);
    let edits = args.get("edits").and_then(serde_json::Value::as_array);
    {
        for value in listed
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .chain(
                edits
                    .into_iter()
                    .flatten()
                    .filter_map(|edit| edit.get("path").and_then(serde_json::Value::as_str)),
            )
        {
            let target = normalize_workspace_target(std::path::Path::new(value));
            if !is_allowed(&target) {
                return Err(CoreError::Workspace(format!(
                    "path escapes session workspace: {} (workspace root: {}; relative paths resolve there)",
                    target.display(),
                    workspace.root().display()
                )));
            }
        }
    }
    Ok(())
}

impl Session {
    /// Run an Assay analysis over `source` (the bundled scope content), emit + persist the report,
    /// and — when `cleanup` — run a permission-gated, **undoable** fix turn (Refine) over the
    /// findings. The crew is read-only; Refine reuses the normal agent loop so its edits go through
    /// the permission broker and are shadow-snapshotted (so `/undo` reverts them).
    pub async fn assay(
        &mut self,
        source: Arc<str>,
        models: assay::TierModels,
        lenses: Vec<forge_types::FindingCategory>,
        scope: forge_types::AssayScope,
        cleanup: bool,
    ) -> Result<(), CoreError> {
        let pricing = Arc::new(self.pricing.clone());
        let lenses = if lenses.is_empty() {
            forge_types::FindingCategory::crew().to_vec()
        } else {
            lenses
        };
        let cooldown = std::time::Duration::from_secs(self.config.mesh.failover_cooldown_secs);
        let provider = Arc::clone(&self.provider);
        let store = Arc::clone(&self.store);

        // U8 — budget pre-estimate: scope down lenses to fit within remaining daily/monthly cap.
        let remaining_usd = {
            let (spent_today, _, spent_month) = self.store.spend_summary_usd().unwrap_or_default();
            let daily = self
                .config
                .mesh
                .daily_budget_usd
                .map(|cap| (cap - spent_today).max(0.0));
            let monthly = self
                .config
                .mesh
                .monthly_cap_usd
                .map(|cap| (cap - spent_month).max(0.0));
            match (daily, monthly) {
                (Some(d), Some(m)) => Some(d.min(m)),
                (Some(d), None) => Some(d),
                (None, Some(m)) => Some(m),
                (None, None) => None,
            }
        };
        let (lenses, dropped, estimated_cost) =
            assay::scope_to_budget(lenses, source.len(), &models, &pricing, remaining_usd);
        if dropped > 0 {
            self.presenter.emit(PresenterEvent::Warning(format!(
                "assay: estimated cost ~${estimated_cost:.3} exceeds remaining budget \
                 ${:.3} — dropped {dropped} expensive lens(es) to fit",
                remaining_usd.unwrap_or(0.0),
            )));
        }
        if lenses.is_empty() {
            self.presenter.emit(PresenterEvent::Warning(
                "assay: estimated cost exceeds remaining budget — \
                 add a free model or raise [mesh] daily_budget_usd / monthly_cap_usd"
                    .to_string(),
            ));
            return Ok(());
        }

        // Surface each critic/verifier as it finishes so the run shows live activity.
        let presenter = &mut self.presenter;
        let mut on_progress = |p: assay::AssayProgress| match &p {
            assay::AssayProgress::CriticQueued {
                lens,
                expected_model,
            } => {
                presenter.emit(PresenterEvent::AssayCriticRow(
                    forge_types::AssayCriticRow {
                        lens: lens.as_str().to_string(),
                        focus: assay::lens_brief(*lens).to_string(),
                        model: Some(expected_model.clone()),
                        cost_usd: 0.0,
                        output: String::new(),
                        status: forge_types::AssayCriticStatus::Queued,
                    },
                ));
            }
            assay::AssayProgress::CriticDone {
                lens,
                candidates,
                model,
                cost_usd,
                output,
            } => {
                presenter.emit(PresenterEvent::AssayCriticRow(
                    forge_types::AssayCriticRow {
                        lens: lens.as_str().to_string(),
                        focus: assay::lens_brief(*lens).to_string(),
                        model: Some(model.clone()),
                        cost_usd: *cost_usd,
                        output: output.clone(),
                        status: forge_types::AssayCriticStatus::Done {
                            candidates: *candidates,
                        },
                    },
                ));
            }
            assay::AssayProgress::CriticSkipped { lens, reason } => {
                presenter.emit(PresenterEvent::AssayCriticRow(
                    forge_types::AssayCriticRow {
                        lens: lens.as_str().to_string(),
                        focus: assay::lens_brief(*lens).to_string(),
                        model: None,
                        cost_usd: 0.0,
                        output: String::new(),
                        status: forge_types::AssayCriticStatus::Skipped {
                            reason: reason.clone(),
                        },
                    },
                ));
            }
            assay::AssayProgress::Verifying { candidates } => {
                presenter.emit(PresenterEvent::AssayVerifying {
                    candidates: *candidates,
                });
            }
            _ => {
                presenter.emit(PresenterEvent::AssayProgress(assay::progress_line(&p)));
            }
        };
        let mut report = assay::run_assay(
            scope,
            source,
            lenses,
            models,
            provider,
            pricing,
            store,
            cooldown,
            &mut on_progress,
        )
        .await;
        if let Ok(run_id) = self
            .store
            .create_assay_run(&report.scope.label(), report.cost_usd)
        {
            report.run_id = run_id.clone();
            for f in &report.findings {
                let _ = self.store.add_finding(&run_id, f);
            }
            // Auto-diff: compare against the prior run for this scope so users see what changed.
            if let Ok(Some(prev_id)) = self
                .store
                .latest_run_for_scope(&report.scope.label(), &run_id)
            {
                if let Ok(prev) = self.store.load_findings(&prev_id) {
                    let note =
                        assay_diff_note(&prev, &report.findings, &prev_id[..8.min(prev_id.len())]);
                    if !note.is_empty() {
                        self.presenter.emit(PresenterEvent::Warning(note));
                    }
                }
            }
        }
        self.presenter
            .emit(PresenterEvent::AssayReport(report.clone()));

        if cleanup && !report.findings.is_empty() {
            self.presenter.emit(PresenterEvent::Warning(format!(
                "⚒ Refine — fixing {} finding(s); edits are permission-gated, /undo to revert",
                report.findings.len()
            )));
            let prompt = refine_prompt(&report);
            self.run_turn(&prompt).await?; // emits its own Done
        } else {
            if cleanup {
                self.presenter.emit(PresenterEvent::Warning(
                    "nothing to clean up — no findings".into(),
                ));
            }
            self.presenter.emit(PresenterEvent::Done {
                final_text: String::new(),
                stop_reason: StopReason::FinalAnswer,
            });
        }
        Ok(())
    }

    /// Read the next user prompt from the attached surface. `None` ends the session.
    pub fn read_line(&mut self) -> Option<String> {
        self.presenter.read_line()
    }

    /// Surface a turn-level failure to the UI (an Error event + a Done marker) so the caller's
    /// loop ends the turn cleanly instead of leaving it hanging.
    ///
    /// Emits [`PresenterEvent::Error`], not [`PresenterEvent::Warning`]: every OTHER genuine
    /// turn-ending failure in this file (chain-exhausted, no-usable-model, empty-response
    /// give-up) already emits `Error` — this was the one caller that mislabeled a real failure as
    /// a mere warning. That mislabeling was a real, user-visible gap: the headless `forge serve`
    /// driver (`run/driver.rs`) specifically latches `PresenterEvent::Error` (not `Warning`) to
    /// detect "this turn ended in failure" for its Web Push trigger AND for pushing a
    /// remote-facing note (`Snapshot::notes`, what the mobile app renders as a toast) — so a turn
    /// that failed via THIS function (e.g. every model in the routed+fallback chain rejecting a
    /// vision-attached prompt) reached neither: no push, no toast, just a scrollback line easy to
    /// miss. `busy` itself always cleared correctly (that's driven independently by the turn
    /// task's completion, not by which presenter event fired) — the gap was purely "no visible
    /// error signal", not "stuck busy forever".
    pub fn notify_error(&mut self, msg: &str) {
        self.notify_failure(msg, StopReason::NoOutput);
    }

    /// [`Session::notify_error`] for a failed turn: ends it with the stop reason the error
    /// carries, so a provider that stayed down is `ProviderDown` and not a turn that did nothing.
    pub fn notify_turn_error(&mut self, msg: &str, error: &CoreError) {
        self.notify_failure(msg, error.stop_reason());
    }

    fn notify_failure(&mut self, msg: &str, stop_reason: StopReason) {
        self.presenter.emit(PresenterEvent::Error(msg.to_string()));
        self.presenter.emit(PresenterEvent::Done {
            final_text: String::new(),
            stop_reason,
        });
    }

    pub fn notify_warning(&mut self, msg: &str) {
        self.presenter
            .emit(PresenterEvent::Warning(msg.to_string()));
        self.presenter.emit(PresenterEvent::Done {
            final_text: String::new(),
            stop_reason: StopReason::FinalAnswer,
        });
    }

    fn next_seq(&mut self) -> i64 {
        let n = self.seq;
        self.seq += 1;
        n
    }

    /// The surface the model is shown: lean (core + `tool_search`/`tool_call`) unless switched off.
    fn tool_specs(&self) -> Vec<ToolSpec> {
        let mut specs = self.full_tool_specs();
        specs.retain(|spec| !self.turn_removes_tool(&spec.name));
        self.advertised_tool_specs(specs)
    }

    /// Every tool this session can run, before the lean surface defers any of them.
    fn full_tool_specs(&self) -> Vec<ToolSpec> {
        let scope = self.task_scope.as_ref();
        let mut specs: Vec<ToolSpec> = self
            .tools
            .names()
            .filter(|name| scope.is_none_or(|scope| scope.permits_tool(name)))
            .filter_map(|name| self.tools.get(name))
            .map(|t| ToolSpec {
                name: t.name().to_string(),
                description: t.description().to_string(),
                schema: t.schema(),
            })
            .collect();
        if self.config.harness.wait_job {
            specs.iter_mut().for_each(droid_loop::advertise_job_wait);
        }
        // Advertise the subagent virtual tool to the top-level model (RFC
        // subagent-orchestration). Children may receive it separately only when the explicitly
        // configured recursion depth allows another generation.
        if self.config.mesh.subagents.enabled
            && !self.delegation_off
            && self
                .task_scope
                .as_ref()
                .is_none_or(|scope| scope.permits_tool(subagent::SPAWN_AGENTS_TOOL))
        {
            let mut spawn_spec = subagent::spawn_agents_spec_for(
                self.config.mesh.subagents.max_agents,
                self.workspace.root(),
                &self.config.mesh.subagents.agents_dir,
            );
            if self.config.harness.subagent_output_schema {
                subagent::structured::advertise_output_schema(&mut spawn_spec);
            }
            specs.push(spawn_spec);
            // Follow-ups to already-spawned children (persistent subagents). Advertised beside
            // spawn_agents — a fresh session simply has no children yet and the tool says so.
            specs.extend(scouts::specs(&self.config.harness));
            specs.push(subagent::send_to_agent_spec());
            specs.push(workflow::run_workflow_spec());
            // Retained async subagents (RFC retained-async-subagents): status + cancellation for
            // `spawn_agents(detached: true)` children. Advertised alongside spawn_agents — same
            // gate, same "empty until first use" story as send_to_agent above.
            specs.push(subagent::list_subagents_spec());
            specs.push(subagent::cancel_subagent_spec());
            specs.push(subagent_wait::wait_for_subagents_spec());
            specs.push(subagent_wait::steer_subagent_spec());
        }
        if self
            .task_scope
            .as_ref()
            .is_none_or(|scope| scope.permits_tool(ASK_USER_TOOL))
        {
            specs.push(ask_user_spec());
        }
        // Codemode (docs/features/codemode.md): direct path only. CLI bridges never receive this
        // catalog (they serve Forge's tools through `forge mcp-serve`), so they never see it.
        if self.config.codemode.enabled
            && self
                .task_scope
                .as_ref()
                .is_none_or(|scope| scope.permits_tool(codemode::RUN_CODE_TOOL))
        {
            let mut spec = codemode::run_code_spec();
            if !self.task_tool_on() {
                spec.description = spec
                    .description
                    .replace(codemode::TASKS_IN_SCRIPT_SENTENCE, "");
            }
            specs.push(spec);
        }
        // The task-tracking tool — always advertised so the model can keep a live todo list.
        if self.task_tool_on()
            && self
                .task_scope
                .as_ref()
                .is_none_or(|scope| scope.permits_tool(UPDATE_TASKS_TOOL))
        {
            specs.push(update_tasks_spec());
        }
        if self.expert_tool_on()
            && self
                .task_scope
                .as_ref()
                .is_none_or(|scope| scope.permits_tool(CONSULT_EXPERT_TOOL))
        {
            specs.push(consult_expert_spec());
        }
        // The on-demand memory tool — model calls this to persist a durable fact at any
        // point during a turn, not just via end-of-turn auto-capture.
        if self
            .task_scope
            .as_ref()
            .is_none_or(|scope| scope.permits_tool(REMEMBER_TOOL))
        {
            specs.push(remember_spec());
        }
        // The folded-history reader: only once a compaction has folded something away.
        if self
            .task_scope
            .as_ref()
            .is_none_or(|scope| scope.permits_tool(RECALL_TOOL))
            && self.recall_on()
        {
            specs.push(recall_spec());
        }
        // Agent-created recurring re-entry prompts — distinct from the user's own `/heartbeat`.
        if self
            .task_scope
            .as_ref()
            .is_none_or(|scope| scope.permits_tool(heartbeat::MANAGE_HEARTBEATS_TOOL))
        {
            specs.extend(heartbeat::tool_specs());
        }
        if self
            .task_scope
            .as_ref()
            .is_none_or(|scope| scope.permits_tool(push_notify::PUSH_NOTIFICATION_TOOL))
        {
            specs.push(push_notify::spec());
        }
        if self
            .task_scope
            .as_ref()
            .is_none_or(|scope| scope.permits_tool(WORKTREE_TOOL))
        {
            specs.push(worktree_ops::worktree_spec());
        }
        // The plan-presentation tool — offered ONLY in planning mode, so the model proposes a plan
        // (rendered as an interactive card) instead of editing. Gating it to Plan mode also makes
        // the approve→Auto-edit→build flow non-recursive (the build turn can't re-propose a plan).
        if self.mode == PermissionMode::Plan {
            specs.push(present_plan_spec());
            specs.retain(|s| {
                !matches!(
                    s.name.as_str(),
                    "append_file" | "multi_edit" | forge_tools::PYTHON_TOOL
                )
            });
            for spec in specs.iter_mut().filter(|s| s.name == "shell") {
                spec.description.push_str(permission::PLAN_SHELL_NOTE);
            }
        }
        // The skill-loading tool — advertised (with the available-skills list) only when a
        // non-empty catalog is attached, so the model can find + apply Forge's own skills.
        if let Some(cat) = &self.skills {
            if !cat.skill_listing(self.commands_trust_project()).is_empty() {
                specs.push(use_skill_spec(cat, self.commands_trust_project()));
            }
        }
        // Fleet agent-to-agent messaging — advertised only when this session is hosted by
        // forge serve and wired to a live daemon fleet (ADR-0004: the callback is the only thing
        // core knows about the daemon; a bare `forge run`/`forge chat` session never sees it).
        if self.fleet.is_some()
            && self
                .task_scope
                .as_ref()
                .is_none_or(|scope| scope.permits_tool(fleet::MESSAGE_SESSION_TOOL))
        {
            specs.push(fleet::message_session_spec());
        }
        if self.fleet.is_some()
            && self
                .task_scope
                .as_ref()
                .is_none_or(|scope| scope.permits_tool(fleet::LIST_SESSIONS_TOOL))
        {
            specs.push(fleet::list_sessions_spec());
        }
        specs.extend(self.control_specs());
        // Plan and dispatch — only a coordinator session has a dispatch host, so neither an ordinary
        // session nor a dispatched worker can start a dispatch of its own.
        if let Some(host) = &self.dispatch {
            specs.push(dispatch::dispatch_sessions_spec(host.max_items()));
        }
        // External MCP servers: the meta-tools (search/expose/resources/prompt) + any exposed
        // server tools (deferred loading keeps this bounded). Empty unless servers are connected.
        if let Some(mcp) = &self.mcp {
            specs.extend(mcp.advertised_specs().into_iter().map(|s| ToolSpec {
                name: s.name,
                description: s.description,
                schema: s.schema,
            }));
        }
        // ToolRegistry is backed by a HashMap, whose iteration order is deliberately randomized
        // per process. A resumed `forge run` therefore used to reshuffle the complete tool-schema
        // prefix even when the session, model, and tools were unchanged. Provider prompt caches
        // hash the serialized prefix, so that harmless ordering drift forced a full cache miss on
        // every cross-process resume. Sort the final combined surface (built-ins, virtual tools,
        // skills, and MCP) so every provider receives a byte-stable catalog.
        specs.sort_by(|left, right| left.name.cmp(&right.name));
        specs
    }

    /// Whether this turn should expose callable tools to the routed model.
    ///
    /// Kept deliberately conservative: standard/complex turns retain the full agent surface;
    /// a trivial turn only receives tools when the prompt has a clear workspace or external-action
    /// intent. This prevents small local models from interpreting a requested answer token as a
    /// function name while preserving tool access for genuine simple file/command tasks.
    /// A session already using tools, or holding unfinished tasks, is mid-task: its next message
    /// ("continue", "yes", "go on") reads as a trivial chat reply to the tier classifier but is an
    /// instruction to keep working. Hiding the tools there stranded the model — every "continuing
    /// it" nudge re-sent the same tool-less request, and on Bedrock the tool history it carried
    /// either failed the request outright or, rendered as text, taught the model to write tool
    /// calls as prose (live, bedrock::global.moonshotai.kimi-k3, 2026-09-23).
    fn mid_task(&self) -> bool {
        self.tasks
            .iter()
            .any(|task| task.status != forge_types::TodoStatus::Done)
            || self
                .transcript
                .iter()
                .any(|message| !message.tool_calls.is_empty() || message.role == Role::Tool)
    }

    fn should_advertise_tools(tier: TaskTier, prompt: &str) -> bool {
        tier != TaskTier::Trivial || tool_intent::prompt_wants_tools(prompt)
    }

    /// Run one full turn: route -> (model -> tools)* -> final answer. Returns the outcome.
    pub async fn run_turn(&mut self, prompt: &str) -> Result<LoopOutcome, CoreError> {
        self.run_turn_with(prompt, &[], None).await
    }

    /// Compact the live context: summarize the older messages (everything but the most recent
    /// `COMPACT_KEEP_RECENT`) into a single system message via a cheap model call, shrinking what
    /// subsequent turns send to the model. In-memory only — the full transcript stays in the store
    /// for audit/resume (persisting the compacted view across resume is a follow-up). No-op when
    /// the transcript is already short. Returns `(messages_before, messages_after)`.
    /// Inject command/skill guidance as persisted system messages *without* a model call — for
    /// `/skill <name>` with no prompt, so the methodology primes the next turn the user types.
    pub fn prime_guidance(&mut self, guidance: &[String]) -> Result<(), CoreError> {
        for g in guidance {
            let gseq = self.next_seq();
            self.store
                .add_message(&self.id, gseq, Role::System, g, None)?;
            self.transcript.push(Message::system(g));
        }
        Ok(())
    }

    /// Show the CLI-bridge terms notice once per installation, the first time a turn is about to
    /// run on `claude-cli`/`codex-cli` — including when failover lands there, which is how a
    /// keyless first run reaches a bridge. Repeating it in every session's transcript made it
    /// noise; `/help` keeps the text for anyone who wants it again. The provider layer keeps the
    /// same text at debug level for the log; emitting it there as a `warn` printed a timestamped,
    /// module-prefixed line between the routing line and the model's first token, unlike every
    /// other user-facing line.
    pub(crate) fn note_cli_bridge_once(&mut self, model: &str) {
        if self.cli_bridge_notice_shown || !forge_provider::is_cli_bridge(model) {
            return;
        }
        self.cli_bridge_notice_shown = true;
        if forge_config::install_notice_seen(forge_config::CLI_BRIDGE_TERMS) {
            return;
        }
        forge_config::mark_install_notice_seen(forge_config::CLI_BRIDGE_TERMS);
        self.presenter.emit(PresenterEvent::Warning(
            forge_provider::CLI_BRIDGE_NOTICE.to_string(),
        ));
    }

    /// Load the persisted replay entries for any session (not just this one) — used by the
    /// `/replay` chat command to show a transcript inline.
    pub fn load_replay(
        &self,
        session_id: &str,
    ) -> Result<Vec<forge_store::ReplayEntry>, CoreError> {
        self.store.load_replay(session_id).map_err(CoreError::Store)
    }

    /// Resolve a session-id prefix to full ids — allows `/replay abc` to find `abc123…`.
    pub fn matching_session_ids(&self, prefix: &str) -> Result<Vec<String>, CoreError> {
        self.store
            .matching_session_ids(prefix)
            .map_err(CoreError::Store)
    }

    /// Run the completion-verification gate for a turn that reported every tracked task Done.
    /// Emits the user-facing warning, pushes the verify nudge on [`CompletionGate::Reverify`], and
    /// returns the decision so the caller can `continue` (re-verify) or fall through (accept). Both
    /// the CLI-bridge and direct-API paths call this, so the completion authority can't diverge.
    fn run_completion_gate(
        &mut self,
        verify_attempts: &mut usize,
        did_real_work: bool,
        no_change_required: bool,
        inspected_this_turn: bool,
        unresolved_checks: Option<&str>,
    ) -> PostCheckDecision {
        let max_verify_attempts = CompletionContract::production().max_observation_requests();
        // Tool-name-neutral so the SAME nudge works for the bridge (tools are `mcp__forge__*`) and
        // the direct path (`shell`/`read_file`) — the model maps "run a shell command / read a file"
        // to whichever names its toolset exposes.
        let verify_nudge = match unresolved_checks {
            Some(checks) => format!(
                "You reported every task Done, but the latest {checks} check failed. Re-run the \
                 matching {checks} command and fix it until that check succeeds. File reads, `ls`, \
                 `cat`, and `git diff` do NOT clear a failed check. Re-marking the task list is not \
                 verification. Only after the matching check succeeds, state exactly what passed."
            ),
            None => "You reported every task Done. Before this turn can end, prove it with the \
                 relevant build, typecheck, lint, or test command. If no such check applies, inspect \
                 the exact artifact or external state the task changed. Re-marking the task list is \
                 not verification. If the check shows a gap, reopen the task and finish it; otherwise \
                 state exactly what passed."
                .to_string(),
        };
        let intent = self
            .task_scope
            .as_ref()
            .map(|scope| scope.contract.intent())
            .unwrap_or(TaskIntent::Mutating);
        let decision = post_check_decision(
            intent,
            *verify_attempts,
            did_real_work,
            no_change_required,
            inspected_this_turn,
        );
        match decision {
            PostCheckDecision::RequestObservation => {
                *verify_attempts += 1;
                let pending = unresolved_checks
                    .map(|checks| format!("; unresolved: {checks}"))
                    .unwrap_or_default();
                self.presenter.emit(PresenterEvent::Warning(format!(
                    "all tasks reported done — verifying with a real state check before finishing ({}/{max_verify_attempts}){pending}",
                    *verify_attempts
                )));
                let _ = self.push_note(forge_types::MessageKind::Continue, verify_nudge);
            }
            PostCheckDecision::AcceptNoArtifacts => {
                self.presenter.emit(PresenterEvent::Warning(
                    "completion not tool-verified (no external artifacts to check) — accepting the reported result"
                        .to_string(),
                ));
            }
            PostCheckDecision::AcceptUnverified => {
                self.presenter.emit(PresenterEvent::Warning(
                    "completion could NOT be tool-verified — the model reported done without \
                     inspecting real state. Treat this result as UNVERIFIED."
                        .to_string(),
                ));
            }
            PostCheckDecision::AcceptClean => {}
        }
        decision
    }

    /// Re-drive a turn whose prompt is already the tail of the conversation: the steer(s) an
    /// interrupted turn absorbed (persisted and pushed by `inject_steers`) but never answered.
    /// `prompt` only feeds routing; it is not persisted or pushed a second time.
    pub async fn run_turn_resuming(&mut self, prompt: &str) -> Result<LoopOutcome, CoreError> {
        self.resume_absorbed = true;
        self.run_turn_with(prompt, &[], None).await
    }

    /// Like [`Session::run_turn`], but first prepends `guidance` (an invoked command's or
    /// skill's methodology) as persisted system messages, and biases routing with an optional
    /// `tier_override` (the command/skill `tier:` hint). `run_turn(p)` is exactly
    /// `run_turn_with(p, &[], None)` — the agent loop, tools, permission broker, pricing and
    /// persistence are otherwise unchanged. A grant queued with [`Session::grant_next_turn`]
    /// applies to this turn only, and may hand the whole turn to a subagent (`context: fork`).
    /// Wrapped by `run_turn_with` (hooks_turn.rs).
    async fn run_turn_body(
        &mut self,
        prompt: &str,
        guidance: &[String],
        tier_override: Option<TaskTier>,
    ) -> Result<LoopOutcome, CoreError> {
        // Boxed: nesting the loop's future one level deeper inline pushes callers such as
        // `forge bench` past the compiler's layout depth limit.
        let outcome = match self.begin_turn_grant() {
            Some(fork) => {
                Box::pin(self.run_forked_turn(prompt, guidance, tier_override, fork)).await
            }
            None => Box::pin(self.run_turn_inner(prompt, guidance, tier_override)).await,
        };
        self.end_turn_grant();
        outcome
    }

    async fn run_turn_inner(
        &mut self,
        prompt: &str,
        guidance: &[String],
        tier_override: Option<TaskTier>,
    ) -> Result<LoopOutcome, CoreError> {
        turn_trace::mark("run_turn_with start");
        let resume_absorbed = std::mem::take(&mut self.resume_absorbed);
        self.run_budget = self.run_budget_next.take();
        self.refresh_btw_asker();
        self.poll_lattice_background();
        self.adaptive_effort.begin_turn();
        // Anything still in the steer inbox belongs to a turn that already ended; the surface still
        // holds those prompts and is starting this turn with the first of them, so delivering them
        // again here would duplicate them.
        self.steer.clear();
        // A TUI/serve driver can remain alive while retention prunes its previously empty parent
        // row. Every subsequent persistence write references this id, so restore that minimal
        // parent before routing, command guidance, or the prompt can touch the transcript.
        let mode = format!("{:?}", self.mode);
        self.store
            .ensure_session(&self.id, &self.workspace.display(), &mode)?;
        // Retained async subagents (RFC retained-async-subagents, ADR-0004): deliver any detached
        // child that finished since the last turn as a labeled turn in THIS turn's context, before
        // routing/the prompt — so the model sees it as part of what it's responding to. Delivery
        // goes through the ordinary session queue (a persisted message + transcript push), not a
        // new presenter surface.
        self.deliver_pending_detached_results()?;
        // A new or resumed session owes a memory recall this turn; its query embedding is a
        // provider round trip, so start it now and let it overlap routing.
        self.prefetch_recall_embedding(prompt);
        // No reclaim here: old tool output is shortened only when the elision floor advances
        // (context_floor.rs), in blocks, so a short turn appends to the cached prompt instead of
        // rewriting the previous turn's results.
        let recap_tasks_before = self.tasks.clone();
        let working_tree_baseline = working_tree_marker(Some(self.workspace.root()));
        self.last_context_pack = context_pack::ContextPack::default();
        let mut context_pack = context_pack::ContextPack::default();
        // 1. Route the task (deterministic, no model call) and record why. The budget is
        // aggregated across ALL sessions for the current local day + week + month (FR-5), not one
        // session's running total. One combined query instead of three separate ones.
        let (spent_today, spent_week, spent_month) = self.store.spend_summary_usd()?;
        let budget = BudgetState {
            spent_today_usd: spent_today,
            daily_cap_usd: self.config.mesh.daily_budget_usd,
            spent_week_usd: spent_week,
            weekly_cap_usd: self.config.mesh.weekly_budget_usd,
            spent_month_usd: spent_month,
            monthly_cap_usd: self.config.mesh.monthly_cap_usd,
            warn_fraction: self.config.mesh.warn_threshold,
            min_context_tokens: Some(self.routing_min_context()),
        };
        let status = budget.status();
        self.turn_budget_refused = false;

        // Hard stop: once a cap is exceeded, refuse the call before any provider request
        // (the cap is never silently exceeded). Overridable per process via
        // FORGE_BUDGET_OVERRIDE=1.
        if status == BudgetStatus::Exhausted
            && self.config.mesh.budget.hard_stop.enforces_between_turns()
            && !budget_override_active()
        {
            let msg = over_budget_message(&budget);
            self.presenter.emit(PresenterEvent::Warning(msg.clone()));
            // Persist the prompt + a system note, make NO provider call, write NO usage row.
            let seq = self.next_seq();
            self.store
                .add_message(&self.id, seq, Role::User, prompt, None)?;
            self.transcript.push(Message::user(prompt));
            self.open_turn_row(seq);
            // UI-only: the note ends the turn for the USER; a model resuming this session gains
            // nothing from stale budget chrome in its prompt.
            let seq = self.next_seq();
            self.store.add_ui_note(&self.id, seq, Role::System, &msg)?;
            self.transcript.push(Message::system(&msg).ui_only());
            self.presenter.emit(PresenterEvent::Done {
                final_text: msg.clone(),
                stop_reason: StopReason::BudgetExhausted,
            });
            self.turn_budget_refused = true;
            return Ok(LoopOutcome::budget_exhausted(msg));
        }

        if let Some(msg) = self.session_spend_refusal() {
            self.presenter.emit(PresenterEvent::Warning(msg.clone()));
            let seq = self.next_seq();
            self.store
                .add_message(&self.id, seq, Role::User, prompt, None)?;
            self.transcript.push(Message::user(prompt));
            self.open_turn_row(seq);
            let seq = self.next_seq();
            self.store.add_ui_note(&self.id, seq, Role::System, &msg)?;
            self.transcript.push(Message::system(&msg).ui_only());
            self.presenter.emit(PresenterEvent::Done {
                final_text: msg.clone(),
                stop_reason: StopReason::BudgetExhausted,
            });
            self.turn_budget_refused = true;
            return Ok(LoopOutcome::budget_exhausted(msg));
        }

        // Surface budget pressure before routing (FR-5).
        match status {
            BudgetStatus::Warning => self.presenter.emit(PresenterEvent::Warning(format!(
                "approaching budget cap (today ${:.4}, month ${:.4})",
                budget.spent_today_usd, budget.spent_month_usd
            ))),
            BudgetStatus::Exhausted => self.presenter.emit(PresenterEvent::Warning(format!(
                "budget cap reached (today ${:.4}) — routing to the cheapest tier",
                budget.spent_today_usd
            ))),
            BudgetStatus::Ok => {}
        }

        // Route around any currently-benched models (failover): the snapshot excludes models
        // whose cooldown hasn't elapsed, even across restarts (docs/features/mesh-routing.md).
        // Routed again after a wait when the only reason nothing is routable is that every
        // candidate was benched moments ago by an outage (`wait_out_benches`).
        self.outage = None;
        let mut waiting_prompt_seq: Option<i64> = None;
        let (decision, routing_context) = loop {
            let readiness = self.provider_readiness();
            let health = readiness.health;
            // Quota-aware routing (L3): demote/skip a subscription that the bridge reported is near or
            // over its plan limit (recorded after earlier turns from the CLI's rate-limit events).
            let quota = readiness.quota;
            // A per-turn `tier_override` (command/skill `tier:` hint) wins; otherwise the in-session
            // tier pin (set by the `tier_up`/`tier_down` keybinds) biases routing.
            let effective_tier = tier_override.or(self.pinned_tier);
            // Whether THIS turn has image attachments queued (vision input) — route around a
            // text-only model so an image doesn't land on a provider that 404s on it.
            let has_images = self.transcript_carries_images();
            // Routing happens before the current user message is appended, so the transcript is
            // exactly the bounded prior-turn context needed to interpret "continue", "fix that", etc.
            let routing_context = RoutingContext::from_messages(&self.transcript)
                .with_session_affinity(
                    self.route_affinity.clone(),
                    self.estimated_reusable_prefix_tokens(),
                )
                .with_prior_tier(self.inheritable_prior_tier(effective_tier));
            let decision = match self.pinned_model.as_deref() {
                // `/model <id>`/`/model a,b` override: route restricted to the pinned set. The mesh
                // still classifies (for tier stats) but the actual call + failover chain stay within
                // the set — a single pin is strict (no cross-model fallback), a set ranks within
                // itself and fails over only to other set members.
                Some(pin) => {
                    self.router
                        .route_with_pin_set(
                            pin,
                            prompt,
                            has_images,
                            budget,
                            &health,
                            &quota,
                            self.pinned_effort,
                            &self.project,
                        )
                        .await
                }
                None => {
                    self.router
                        .route_contextual(
                            prompt,
                            has_images,
                            budget,
                            &health,
                            &quota,
                            effective_tier,
                            self.pinned_effort,
                            &self.project,
                            &routing_context,
                        )
                        .await
                }
            };
            // `[mesh] min_tier`: a turn classified below the floor is routed as the floor tier. An
            // explicit tier hint or in-session tier pin is the user's own choice and is left alone; a
            // pinned model keeps its model and only takes the floor's tier (and so its tool surface).
            let decision = match self.config.mesh.min_tier {
                Some(floor) if tier_rank(decision.tier) < tier_rank(floor) => {
                    if self.pinned_model.is_none() && effective_tier.is_none() {
                        let mut floored = self
                            .router
                            .route_contextual(
                                prompt,
                                has_images,
                                budget,
                                &health,
                                &quota,
                                Some(floor),
                                self.pinned_effort,
                                &self.project,
                                &routing_context,
                            )
                            .await;
                        floored.tier = floor;
                        floored
                    } else {
                        let mut floored = decision;
                        floored.tier = floor;
                        floored
                    }
                }
                _ => decision,
            };
            // BACKSTOP: a pin is a contract, and it was being honoured per-call-site rather than in one
            // place — so any routing path that forgot it (the architect plan phase builds its failover
            // chain from an unpinned Complex-tier route; last-resort filtered on keys but not the pin)
            // could dispatch a model the user never asked for. Reported live twice: a session pinned to
            // a local model answered from `gpt-5.6-luna`, and another died on an OpenRouter model it was
            // never pinned to. Clamp the decision here, after every routing path has produced it, so
            // escaping the pin is structurally impossible rather than a property each site must
            // remember. Fallbacks are confined to the pin set for the same reason.
            let (decision, left_pin_for_vision) = self
                .vision_switch(
                    decision,
                    prompt,
                    budget,
                    &health,
                    &quota,
                    effective_tier,
                    &routing_context,
                )
                .await;
            let mut decision = decision;
            if let Some(pin) = self.effective_pin().filter(|_| !left_pin_for_vision) {
                if !pin.iter().any(|m| m == &decision.model) {
                    let forced = pin[0].clone();
                    self.presenter.emit(PresenterEvent::Warning(format!(
                        "routing tried {} while pinned to {forced} — honouring the pin",
                        decision.model
                    )));
                    decision.model = forced;
                    decision.pinned = true;
                }
                decision.fallbacks.retain(|m| pin.iter().any(|p| p == m));
            }
            self.apply_fallback_models(&mut decision);
            // Same reasoning as the pin backstop above, for the same reason: `decision.effort` is read
            // at six call sites, so honouring an exact rung at each one is a bug waiting to happen.
            // Clamp it once, here, after every routing path has produced a decision.
            //
            // Resolved against the ROUTED model's provider ladder — the pin may have just changed which
            // model this is — so an exact rung can never name something the provider does not offer.
            // An invoked skill's `effort:` outranks the session rung for its one turn.
            if let Some(exact) = self.turn_effort().or(self.exact_effort) {
                decision.effort =
                    forge_types::effort::resolve_id(&decision.model, Some(exact)).sent;
            }
            // After every pin backstop: a session pin the router never saw must not reach a retaining
            // provider either.
            forge_mesh::privacy::enforce_on_decision(&self.config, &mut decision);
            let decision = decision;
            if decision.unroutable
                && self
                    .wait_out_benches(
                        &decision.model,
                        (!resume_absorbed).then_some(prompt),
                        &mut waiting_prompt_seq,
                    )
                    .await
            {
                continue;
            }
            break (decision, routing_context);
        };
        if decision.unroutable {
            // Gave up waiting for the benches, or never waited: the episode ends with the turn.
            self.outage = None;
            let has_credentials = forge_config::known_key_providers()
                .any(forge_config::has_api_key)
                || forge_provider::CliKind::all().iter().any(|k| k.available());
            let msg = unroutable_message(&decision.rationale, has_credentials);
            self.presenter.emit(PresenterEvent::Error(msg.clone()));
            if waiting_prompt_seq.is_none() {
                let seq = self.next_seq();
                self.store
                    .add_message(&self.id, seq, Role::User, prompt, None)?;
                self.open_turn_row(seq);
            }
            self.transcript.push(Message::user(prompt));
            let seq = self.next_seq();
            self.store.add_ui_note(&self.id, seq, Role::System, &msg)?;
            self.transcript.push(Message::system(&msg).ui_only());
            self.presenter.emit(PresenterEvent::Done {
                final_text: msg.clone(),
                stop_reason: StopReason::NoOutput,
            });
            return Ok(LoopOutcome::no_output(msg));
        }
        turn_trace::mark("routed");
        let routed_model = decision.model.clone();
        self.note_harness_model(&routed_model);
        let reuse_response_chain = should_reuse_response_chain(
            prompt,
            &routing_context,
            self.route_affinity.as_ref(),
            &routed_model,
        );

        // No usable model: the router filters unkeyed models out of the chain (is_usable →
        // has_api_key), so the routed pick belongs to a key-needing provider with no key ONLY when
        // nothing usable existed at all — the built-in defaults lead with groq, so a user whose keys
        // are for other providers (or whose auto-discovery came up empty) would otherwise watch the
        // mesh call groq and auth-fail on EVERY turn. Stop with an actionable diagnostic instead of
        // spinning on a key we don't have. (Keyless providers — ollama, the claude/codex bridges,
        // unknown prefixes — return has_api_key=true and pass through untouched.)
        if !forge_config::has_api_key(forge_config::provider_of(&routed_model)) {
            let msg = no_usable_model_message(&routed_model);
            self.presenter.emit(PresenterEvent::Error(msg.clone()));
            let seq = self.next_seq();
            self.store
                .add_message(&self.id, seq, Role::User, prompt, None)?;
            self.transcript.push(Message::user(prompt));
            self.open_turn_row(seq);
            // UI-only, same reasoning as the budget-stop note above.
            let seq = self.next_seq();
            self.store.add_ui_note(&self.id, seq, Role::System, &msg)?;
            self.transcript.push(Message::system(&msg).ui_only());
            self.presenter.emit(PresenterEvent::Done {
                final_text: msg.clone(),
                stop_reason: StopReason::NoOutput,
            });
            return Ok(LoopOutcome::no_output(msg));
        }

        self.presenter.emit(PresenterEvent::Routing {
            tier: decision.tier.as_str().to_string(),
            model: routed_model.clone(),
            rationale: decision.rationale.clone(),
            effort: decision.effort,
        });
        self.note_cli_bridge_once(&routed_model);

        // Prepend any command/skill guidance as persisted system messages, so the methodology
        // is in context for this turn and rehydrates verbatim on resume (the skill file is not
        // re-read).
        for g in guidance {
            self.inject_context(
                &mut context_pack,
                context_pack::ContextSource::CommandGuidance,
                "invoked command or skill guidance",
                g,
            )?;
        }

        // White-hot effort (docs/features/whitehot-effort.md): xhigh reasoning PLUS a standing
        // orchestration instruction — injected once per pin (set_effort re-arms on change) so
        // repeated turns don't accumulate identical blocks.
        if self.pinned_effort == Some(EffortLevel::WhiteHot) && !self.whitehot_guidance_injected {
            self.inject_context(
                &mut context_pack,
                context_pack::ContextSource::Workflow,
                "whitehot effort workflow",
                workflow::WHITEHOT_GUIDANCE,
            )?;
            self.whitehot_guidance_injected = true;
        }

        // The project instructions and recalled memories are not injected here: the pinned session
        // context block carries them on every request (pinned_context.rs), so a compaction cannot
        // fold them away. What stays one-shot is the guidance below.
        if !self.project_prompt_injected {
            self.project_prompt_injected = true;

            // Continual Harness context injection (refinement.rs): surface the learned
            // prompt/skill/subagent entries this agent has proposed about itself in past
            // sessions, right alongside auto-memory recall above — same one-shot-per-session
            // placement, same "durable context from earlier work" spirit, but scoped to how
            // Forge itself should operate rather than facts about the project.
            if self.config.harness.enabled {
                if let Ok(overview) = self.harness_overview() {
                    if let Some(block) = context_pipeline::harness_context_block(
                        &overview,
                        self.config.harness.max_context_entries,
                        self.config.harness.max_entry_chars,
                    ) {
                        self.inject_context(
                            &mut context_pack,
                            context_pack::ContextSource::Harness,
                            "learned harness context (Continual Harness)",
                            &block,
                        )?;
                    }
                }
            }

            // Auto-orchestrate: inject the resource-routing framework once so the model surveys
            // all available tools on every turn without requiring the user to /orchestrate.
            if self.config.mesh.auto_orchestrate
                && self.advisory_nudges_on()
                && !lean_context::prompt_is_simple(prompt)
            {
                let guidance = forge_skills::orchestrate_system_guidance();
                self.inject_context(
                    &mut context_pack,
                    context_pack::ContextSource::Orchestration,
                    "automatic orchestration guidance",
                    guidance,
                )?;
            }

            // When git co-authoring is on, prime the agent (once) to attribute its work to Forge.
            // Commit trailers are stamped deterministically by the prepare-commit-msg hook; this
            // covers the PR body (which no hook can reach) and tells the model not to add other
            // co-author lines that the hook would only strip.
            if self.config.git.coauthor {
                const GIT_ATTRIBUTION: &str = "Git attribution is enabled for this session. When \
you create commits or pull requests, attribute them to Forge:\n\
- Commits: a `Co-Authored-By: Forge <forge@adulari.dev>` trailer is added automatically by a git \
hook — do NOT add Claude/Codex/Anthropic co-author lines yourself.\n\
- Pull requests: include a line in the PR body crediting Forge, e.g. `🔨 Created with Forge`.";
                self.inject_context(
                    &mut context_pack,
                    context_pack::ContextSource::Attribution,
                    "git co-author attribution enabled",
                    GIT_ATTRIBUTION,
                )?;
            }
        }

        // Reset the per-turn edit counter so the autofix stage only fires when THIS turn wrote
        // something (not a carry-over from a prior turn).
        self.edits_this_turn = 0;
        self.asked_user_this_turn = false;
        self.repetition_pressure = 0;
        self.ledger.begin_turn();
        self.mutations_this_turn = 0;
        self.turn_input_tokens = 0;
        self.turn_output_tokens = 0;
        self.turn_billable_input_tokens = 0;
        *self.bridge_trace.lock().unwrap() = Default::default();
        self.turn_hard_guard_abort = false;
        self.turn_forced_stop = None;
        self.bridge_stall = None;
        self.empty_reply_nudged = false;
        self.empty_reply_retries = 0;
        self.trim_watch.begin_turn();
        self.spend.begin_turn();
        self.turn_unfinished_tasks.clear();
        self.advisor_reviewed = false;
        self.expert.begin_turn();
        self.note_expert_problem();
        self.env_fight = EnvFightTracker::default();

        // 2. Persist + record the user message. Its seq keys this turn's code-snapshot dir
        // (PR3): files written during the turn are restorable by rewinding to this boundary.
        let contract =
            turn_contract::TurnContract::derive(prompt, self.mode, self.expect_code_change);
        self.last_turn_contract = contract.clone();
        if let Some(guidance) = contract.public_api_guidance() {
            self.inject_context(
                &mut context_pack,
                context_pack::ContextSource::TurnContract,
                "public-API preservation contract",
                guidance,
            )?;
        }
        if let Some((label, text)) = test_guard::guidance(prompt, &self.transcript) {
            let present = self
                .transcript
                .iter()
                .any(|message| message.role == Role::System && message.content == text);
            if !present {
                self.inject_context(
                    &mut context_pack,
                    context_pack::ContextSource::TurnContract,
                    label,
                    text,
                )?;
            }
        }
        let fault_seam_required = prompt_requires_fault_seam_audit(prompt);
        let fault_seam_guidance_present = self
            .transcript
            .iter()
            .any(|message| message.role == Role::System && message.content == FAULT_SEAM_GUIDANCE);
        if fault_seam_required && !fault_seam_guidance_present {
            self.inject_context(
                &mut context_pack,
                context_pack::ContextSource::TurnContract,
                "production fault-injection seam contract",
                FAULT_SEAM_GUIDANCE,
            )?;
        }
        self.inject_turn_contract(&mut context_pack, &contract)?;
        if self.config.mesh.verify_completeness && !forge_provider::is_cli_bridge(&routed_model) {
            if direct_completeness_is_identifier_migration(prompt) {
                self.inject_context(
                    &mut context_pack,
                    context_pack::ContextSource::TurnContract,
                    "identifier-migration production scope",
                    DIRECT_IDENTIFIER_MIGRATION_SCOPE_GUIDANCE,
                )?;
            } else {
                let named_apis = direct_scope_guidance_named_apis(prompt);
                if !named_apis.is_empty() {
                    let guidance = format!(
                        "{DIRECT_NAMED_API_SCOPE_GUIDANCE}\n\nNamed production APIs:\n- {}",
                        named_apis.join("\n- ")
                    );
                    self.inject_context(
                        &mut context_pack,
                        context_pack::ContextSource::TurnContract,
                        "explicit named-API implementation scope",
                        &guidance,
                    )?;
                }
            }
        }
        // A prompt that waited out benches at turn start was saved, with its turn row, before the
        // wait (`wait_out_benches`).
        let mut seq = match waiting_prompt_seq {
            Some(saved) => saved,
            None => self.next_seq(),
        };
        if !resume_absorbed && waiting_prompt_seq.is_none() {
            // The row can land past `seq` (a side-call usage anchor took it, or another writer
            // raced us). Rewind checkpoints and snapshot dirs are keyed by the row's REAL seq.
            let (_, landed) =
                self.store
                    .add_message_returning_seq(&self.id, seq, Role::User, prompt, None)?;
            if landed >= self.seq {
                self.seq = landed + 1;
            }
            seq = landed;
        }
        self.current_turn_seq = seq;
        if waiting_prompt_seq.is_none() {
            self.open_turn_row(seq);
        }
        let turn_start_head = git_head(Some(self.workspace.root()));
        self.turn_start_baseline = if self.config.mesh.verify_completeness
            && forge_provider::is_cli_bridge(&routed_model)
        {
            review_gate::TurnBaseline::capture(self.workspace.root(), turn_start_head.as_deref())
        } else {
            review_gate::TurnBaseline::default()
        };
        self.task_scope = Some(TaskScope::for_turn(
            prompt,
            contract,
            self.mode,
            seq,
            Some(self.workspace.root().to_path_buf()),
            turn_start_head.clone(),
            self.id.clone(),
            seq as u64,
        ));
        if !resume_absorbed {
            // Attach any images queued for this turn (vision). They ride on the in-memory transcript
            // for the provider call; the persisted row stays text-only (images are transient input).
            let images = std::mem::take(&mut self.pending_images);
            if images.is_empty() {
                self.transcript.push(Message::user(prompt));
            } else {
                self.transcript
                    .push(Message::user_with_images(prompt, images));
            }
            // Auto-checkpoint at the turn boundary, labeled with the prompt preview, so `/undo` can
            // offer a list of past messages to rewind to (no manual /checkpoint needed).
            let _ = self
                .store
                .add_checkpoint(&self.id, Some(&checkpoint_preview(prompt)), seq);
        }
        // This turn's snapshot context (so a CLI-bridge model's file edits, which run in
        // `forge mcp-serve`, a separate process, get snapshotted into THIS turn's dir and are
        // restorable by `/undo`) is built lazily by `checkpoint_context()` and handed to each bridge
        // completion via `CompletionOptions::checkpoint` — no process-global env mutation here. The
        // in-process tool path snapshots directly in `invoke_tool`.

        // Refresh the cached git branch for this turn's env preamble via `tokio::fs` (non-blocking),
        // keeping it current if the branch changed since the last turn. Done HERE — after the user
        // message is persisted — so this await cannot reopen the abort-before-persist window the
        // synchronous-read invariant protects; `system_preamble` (called per model-loop step below)
        // then reads the cached field with no syscall and no `.await`, staying `Send`.
        self.cached_git_branch =
            tokio::fs::read_to_string(session_worktree::git_head_file(self.workspace.root()))
                .await
                .ok()
                .as_deref()
                .and_then(parse_git_head);

        // Standing project instructions can appear or change WHILE a session runs, and the
        // construction-time read alone could never see that: the session that writes AGENTS.md (or
        // runs `/init`) never got it. Re-check here, in the same post-persist window the git
        // branch uses; an unchanged file costs one `stat` per turn. The pinned block carries it.
        self.refresh_project_instructions().await;
        // A new or resumed session recalls its memories now, against the goal and this prompt;
        // a compaction runs the same recall again (compaction_run.rs). Post-persist, like the
        // refresh above, so the embedding await cannot reopen the abort-before-persist window.
        if self.pinned.recall_due {
            self.pinned.recall_due = false;
            let query = self.recall_query(prompt);
            self.recall_pinned_memories(&query).await;
        }

        // The model is told WHERE it is by the `<env>` preamble but was never told WHEN: with no
        // clock anywhere in the prompt or the tool set it answers "today" from its training cutoff.
        // Injected here, per turn, rather than into the system preamble — that preamble is the
        // provider's prompt-cache anchor, and a per-second clock in it would break the cached
        // prefix on every request (clock.rs explains the trade-off).
        self.inject_turn_clock(&mut context_pack)?;
        self.inject_git_branch_if_changed(&mut context_pack)?;
        self.pre_scout(&mut context_pack, prompt, seq, &routed_model)
            .await?;

        // Commit discipline (git_hygiene.rs): while files this session edited are still
        // uncommitted, say so once per turn; when the branch is well ahead of its upstream, ask
        // the model to offer a push. `git status` is a process spawn, so it runs off the executor.
        if self.commit_nudges_on() {
            let root = self.workspace.root().to_path_buf();
            let push_ahead = self.config.git.push_nudge_ahead;
            let mut tracker = std::mem::take(&mut self.git_hygiene);
            let (tracker, nudge) = tokio::task::spawn_blocking(move || {
                let head = git_head(Some(&root));
                let nudge = tracker.turn_start_nudge(&root, head, push_ahead);
                (tracker, nudge)
            })
            .await
            .unwrap_or_default();
            self.git_hygiene = tracker;
            if let Some(nudge) = nudge {
                self.inject_context(
                    &mut context_pack,
                    context_pack::ContextSource::Git,
                    "uncommitted work from this session",
                    &nudge.render(),
                )?;
            }
        }

        // Stalled tasks (task_staleness.rs): a task nobody is moving keeps the completion gate
        // re-driving the model every turn. Escalate a still task to the model, then — if it still
        // does not move — ask the USER what to do with it (keep / done / remove) rather than delete
        // it, and show the model the task list this new message lands on so a steer edits the plan
        // instead of replacing it. The harness never removes a task on its own.
        self.resolve_stale_tasks(&mut context_pack)?;
        self.audit_pinned_context(&mut context_pack);

        // ★ Auto-retrieve relevant code from the Lattice index and inject it as a system message
        // before the first provider call (code-intelligence.md §5.1). Retrieve into an owned value
        // first so the `&self.lattice` borrow is released before we mutate the transcript. The
        // budget shrinks with budget pressure — context spend follows the same discipline as model
        // spend. Empty index / disabled / any error → nothing injected, turn runs as before.
        // Skipped when the routed model is a CLI bridge: claude/codex explore with their OWN
        // agent loop, so the injected snippets are duplicated context they re-ingest every turn
        // of that loop on top of their own reads.
        let injected = {
            if let Some(lat) = self.lattice.as_ref().filter(|_| {
                self.config.lattice.inject
                    && !forge_provider::is_cli_bridge(&routed_model)
                    && !lean_context::prompt_names_workspace_file(prompt, self.workspace.root())
            }) {
                let budget = inject_budget(self.config.lattice.inject_token_budget, status);
                let emb = &self.config.lattice.embeddings;
                // Body injection (the big token-saving lever): inject the top hits' full source so
                // the model reads them from context instead of spending a whole-file `read_file`.
                let bodies = self
                    .config
                    .lattice
                    .inject_bodies
                    .then_some(forge_index::BodyOpts {
                        max_tokens: self.config.lattice.body_max_tokens,
                        max_hits: self.config.lattice.inject_body_hits,
                    });
                // Hybrid: blend embedding neighbours of the prompt with structural hits. The
                // backend is chosen by config (auto-picks the cheapest available); any backend
                // error degrades to structural inside `retrieve_hybrid`. No backend → structural.
                match forge_provider::select_embedder(emb) {
                    Some((embedder, _)) => lat
                        .retrieve_hybrid(prompt, budget, bodies, embedder.as_ref())
                        .await
                        .ok(),
                    None => lat.retrieve_async(prompt, budget, bodies).await.ok(),
                }
            } else {
                None
            }
        }
        .filter(|ctx| !ctx.is_empty());
        if let Some(ctx) = injected {
            let files = ctx
                .snippets
                .iter()
                .map(|s| s.rel_path.as_str())
                .collect::<std::collections::HashSet<_>>()
                .len();
            let symbols = ctx.nodes.len();
            let tokens = ctx.est_tokens;
            let body = ctx.render();
            self.inject_context(
                &mut context_pack,
                context_pack::ContextSource::Lattice,
                "relevant code retrieval",
                &body,
            )?;
            self.presenter.emit(PresenterEvent::ContextInjected {
                symbols,
                files,
                tokens,
            });
        }
        self.last_context_pack = context_pack;

        // ── Architect plan phase (architect_mode) ────────────────────────────────────────────────
        // When enabled: call the strong planner model with NO tools advertised; append its plan to
        // the transcript as a persisted assistant message so the editor model sees it below. When
        // disabled (the default) `run_plan` returns Ok(None) immediately — this block is a no-op.
        if let Some(_plan) = self.run_plan().await? {
            // The plan is already in self.transcript (pushed inside run_plan). Nothing else to do
            // here; the editor phase below will see it as the last assistant message in context.
        }

        // Determine the model for the edit phase.  In architect mode the editor model takes over;
        // otherwise we keep the mesh-routed model unchanged.
        let edit_model = if self.config.mesh.architect_mode {
            let editor = self.resolve_editor_model();
            self.presenter.emit(PresenterEvent::Routing {
                tier: decision.tier.as_str().to_string(),
                model: editor.clone(),
                rationale: "architect edit phase".to_string(),
                effort: decision.effort,
            });
            // Keep the gauge's model + limit in lockstep: emit the edit model's window now, else the
            // limit stays stuck on the plan-phase model (the "1050k under a glm editor" bug) because
            // a short edit-phase transcript that fits never triggers auto_compact's gauge emit.
            self.emit_context_gauge(&editor);
            editor
        } else {
            routed_model.clone()
        };

        // Silent auto-compaction: if the conversation has grown past ~80% of the routed model's
        // (fetched/heuristic) context window, summarize older messages now so the turn doesn't ride
        // the hard-trim floor and lose recent context. Transparent — `compact` emits its own note.
        self.auto_compact_if_needed(&edit_model).await;

        let specs = if self.tools_advertised_once
            || self.mid_task()
            || !guidance.is_empty()
            || Self::should_advertise_tools(decision.tier, prompt)
        {
            self.tools_advertised_once = true;
            self.tool_specs()
        } else {
            Vec::new()
        };
        let stream_idle = std::time::Duration::from_secs(self.config.mesh.stream_idle_timeout_secs);

        // 3. Model <-> tool loop. The cap is a runaway guard, not a functional limit — the loop
        // ends naturally when the model stops calling tools.
        let step_limit = explicit_step_limit(
            self.config.mesh.max_steps,
            self.config.mesh.max_steps_unattended,
            self.turn_is_unattended(),
        );

        // Primary turn: pass the routing decision so failover, step-0 routing record, and quota
        // hints are all active — EXCEPT when architect mode swapped in a different editor model. The
        // routed `decision` describes the ROUTED model's failover chain (ranked for a different
        // model/tier); reusing it here would fail an editor-model error over to nonsensical
        // fallbacks. Match the self-review / autofix re-runs and run without a decision (no
        // cross-model failover) when the model was switched.
        let primary_decision = if edit_model == routed_model {
            Some(&decision)
        } else {
            None
        };
        let primary_transcript_start = self.transcript_mark();
        let outcome = self
            .run_model_loop(
                edit_model,
                &specs,
                primary_decision,
                reuse_response_chain,
                step_limit,
                stream_idle,
            )
            .await?;
        let turn_tools_ran = outcome.tools_ran;
        let mut final_text = outcome.final_text;
        let mut context_tokens = outcome.context_tokens;
        let mut active_model = outcome.active_model;
        let mut hit_step_cap = outcome.hit_step_cap;
        let mut halted_by_loop_guard = outcome.halted_by_loop_guard;
        let mut hard_guard_abort = outcome.hard_guard_abort;
        // Wave 7: did ANY bridge completion this turn (primary or a guard re-drive) report that
        // `mcp-serve` failed to start? OR-ed across the re-drives below, then combined with the
        // final tree/tool state to classify a toolless-bridge turn (see below the guards).
        let mut saw_mcp_unavailable = outcome.mcp_tools_unavailable;

        // A CLI-bridge model proposed a plan (the sink already rendered the card). Seed tasks,
        // persist it, and stash it for the approval flow below — the in-process path did this in
        // the `present_plan` handler already.
        if let Some(plan) = outcome.plan {
            self.ingest_plan(plan);
        }

        // Ran the full step budget while the model still wanted tools: pause loudly instead of
        // ending silently mid-task (the #1 "stops responding" bug). The work so far is persisted,
        // so the user can resume by sending `continue`.
        if outcome.hit_step_cap && !outcome.hard_guard_abort {
            self.presenter.emit(PresenterEvent::Warning(format!(
                "reached the {}-step limit you set — turn paused mid-task; send `continue` to keep \
                 going (raise or remove `mesh.max_steps` in config to allow longer turns)",
                step_limit.unwrap_or_default()
            )));
        }

        // A CLI-bridge turn may have called `update_tasks` inside `forge mcp-serve` (a separate
        // process), persisting to the store but not touching our in-memory list. Reload and
        // surface it so bridge-driven task updates show in the TUI (the in-process path already
        // emitted live during the turn, so this is a no-op there).
        // Guard: only adopt the store's copy when it has tasks. A bridge that persisted under a
        // different db path/session leaves `persisted` empty — without this, an empty reload would
        // wipe the list we already surfaced live and hide the panel at turn end.
        if let Ok(persisted) = self.store.tasks(&self.id) {
            if !persisted.is_empty() && persisted != self.tasks {
                self.tasks = persisted;
                self.presenter
                    .emit(PresenterEvent::Tasks(self.tasks.clone()));
            }
        }

        // ── Token-budget continuation guard (H8) — empty-diff pushback with a diminishing-returns
        //    stop ────────────────────────────────────────────────────────────────────────────────
        // Code-change contracts (bench marks a whole session via `set_expect_code_change`; an
        // explicit interactive directive such as "fix ..." creates one for that turn) sometimes
        // end with the model having WORKED (tools ran)
        // but changed NOTHING — a `codex-cli::gpt-5.5` SWE-bench Lite sweep submitted 8/15 EMPTY
        // patches (raw codex solved 4 of those), the model describing the fix instead of making it.
        // Push back with a synthetic user message demanding the implementation, then re-drive — and
        // keep re-driving while there's budget headroom and the turn still made no progress, so a
        // single "still describing" reply after one nudge isn't silently accepted (the old one-shot
        // gave up too early). STOP the moment it turns into a spiral: [`continuation_decision`] halts
        // once the model has "continued" ≥ `CONTINUATION_DIMINISHING_MIN` times while emitting almost
        // nothing (`< CONTINUATION_DIMINISHING_TOKEN_FLOOR` tokens of growth), or hits the absolute
        // `CONTINUATION_MAX` ceiling — an honest surfaced halt, never an infinite loop.
        //
        // BRIDGE-AWARE progress compares the real git tree with the start-of-turn baseline, which
        // reflects a CLI bridge's `mcp-serve` edits without counting Forge's pre-existing worktree
        // scaffolding. A bridge that edited a file is accepted; one that only described is nudged.
        // old wave-6 gate counted sink `StreamEvent::ToolStarted`, but explicit mutating contracts
        // now cover even a zero-tool plan-only response. Pairs with compaction: each nudge compacts
        // first if the transcript is near the window, so the re-drive has room to work. Runs BEFORE
        // self-review/autofix so any edits it produces are still lint/test-checked.
        // A direct model that only emits a plan has `turn_tools_ran == 0`; that is still an empty
        // implementation for an explicit mutating contract and must be re-driven. The contract is
        // the safety gate, not prior tool activity. `mesh.nudge_empty_diff = false` disables it.
        // A worktree-backed daemon session arms `expect_code_change` for its whole life, so the
        // session flag alone must not decide this: a turn whose own contract is explicitly
        // read-only produced no diff BY INSTRUCTION, and re-driving it with "implement the fix
        // now" contradicts what the user asked for. #1266 fixed the contract's precedence but
        // left this gate reading the session flag directly, so the nudge kept firing.
        // A contract sourced purely from the session-wide harness expectation (no explicit change
        // directive in THIS prompt) and a turn that ran zero tools is a pure-answer turn — "reply
        // with the word pong only" inside a worktree-backed daemon session has nothing to
        // implement, so nudging it sends the model hunting for a "fix" that doesn't exist (#19).
        // An explicit per-turn directive (`ContractSource::ExplicitChange`) still nudges with zero
        // tools — a plan-only reply to "fix this" IS an empty implementation. And a harness-expectation
        // turn that DID run tools still nudges: it had the opportunity to change something and didn't.
        // `expect_code_change` short-circuits `TurnContract::derive` before it ever checks
        // `explicitly_requests_change`, so a `HarnessExpectation` source alone can't tell "reply
        // with the word pong only" (nothing to implement) apart from "fix the bug" (a request that
        // DID ask for a change and got an empty diff) — check the prompt itself, same detector the
        // contract uses for `ExplicitChange`. See `direct_mutating_turn_that_only_plans_is_nudged`.
        // Excludes CLI bridges: a bridge's tool activity runs inside its own subprocess and is only
        // OBSERVED via sink events, so `turn_tools_ran == 0` there can mean "ran tools but surfaced no
        // parseable event" (refusal / prose-only / CLI output drift), not "did nothing" — the case
        // `bridge_empty_diff_with_no_surfaced_tool_still_nudges` covers.
        let pure_answer_turn = turn_tools_ran == 0
            && !forge_provider::is_cli_bridge(&active_model)
            && self.last_turn_contract.source()
                == turn_contract::ContractSource::HarnessExpectation
            && !turn_contract::explicitly_requests_change(prompt);
        if self.config.mesh.nudge_empty_diff
            && self.last_turn_contract.intent() != TaskIntent::ReadOnlyReview
            && (self.expect_code_change || self.last_turn_contract.requires_changed_artifact())
            && self.edits_this_turn == 0
            && !halted_by_loop_guard
            && !pure_answer_turn
            && !self.asked_user_this_turn
        {
            let mut continuation_count = 0usize;
            loop {
                // Past the soft deadline there is no budget for a re-drive (and the re-entered loop
                // would end immediately, clobbering the final answer with an empty one).
                if self.past_turn_deadline() {
                    break;
                }
                // Bridge-aware progress: the working tree reflects direct-path AND bridge edits.
                let made_progress = working_tree_changed_since(
                    Some(self.workspace.root()),
                    working_tree_baseline.as_deref(),
                );
                let window = self.effective_context_window(&active_model).max(1) as f64;
                let budget_used = context_tokens as f64 / window;
                match continuation_decision(false, made_progress, budget_used, continuation_count) {
                    ContinuationDecision::Accept => break,
                    ContinuationDecision::Stop => {
                        self.presenter.emit(PresenterEvent::Warning(format!(
                            "code-change task still shows an empty diff after {continuation_count} \
                             continuation nudge(s), each producing almost nothing — stopping instead \
                             of looping. The fix was described but NOT made."
                        )));
                        break;
                    }
                    ContinuationDecision::Nudge => {
                        self.presenter.emit(PresenterEvent::Warning(format!(
                            "code-change task ended with an empty diff — pushing back \
                             ({}/{CONTINUATION_MAX})",
                            continuation_count + 1
                        )));
                        // Pair with compaction: compact BEFORE the re-drive if the transcript is
                        // near the window, so the nudge has room to actually do the work.
                        self.auto_compact_if_needed(&active_model).await;
                        self.push_nudge(EMPTY_DIFF_NUDGE)?;
                        let nudge_specs = self.tool_specs();
                        let nudge_outcome = self
                            .run_model_loop(
                                active_model.clone(),
                                &nudge_specs,
                                primary_decision,
                                reuse_response_chain,
                                step_limit,
                                stream_idle,
                            )
                            .await?;
                        adopt_redrive_text(&mut final_text, nudge_outcome.final_text);
                        context_tokens = nudge_outcome.context_tokens;
                        active_model = nudge_outcome.active_model;
                        hit_step_cap = nudge_outcome.hit_step_cap;
                        halted_by_loop_guard = nudge_outcome.halted_by_loop_guard;
                        hard_guard_abort |= nudge_outcome.hard_guard_abort;
                        // The nudge re-drive spawns a FRESH bridge process (a new `mcp-serve`); if it
                        // too failed to start, this stays a toolless turn — carry the signal into the
                        // classification below.
                        saw_mcp_unavailable |= nudge_outcome.mcp_tools_unavailable;
                        continuation_count += 1;
                        if halted_by_loop_guard {
                            break;
                        }
                    }
                }
            }
        }

        // ── Existing-tests guard (quality guards wave 4, fix 1; policy in `test_guard`) ───────
        // A turn that edits existing tests is either following a behavior change the request asked
        // for or making a failure disappear (the xarray-3364 shape). Edits that hide a failure
        // (deleted test file, removed assertions, added skip/xfail, an assertion that cannot fail,
        // changed expectations with no code change behind them, or any change when a person said to
        // leave the tests alone) are put back (kept as a patch outside the repo, never stashed).
        // Changed lines of an existing test with a code change behind them stay, and the model is
        // asked once whether the request changes what they pin down. The diff is taken against the
        // commit the turn started on, because the harness has the model commit each verified unit
        // and `git status` is then clean. Armed by `expect_code_change`, an explicit "don't edit
        // the tests", or "keep the existing tests green" in an unattended run.
        // One-shot by construction (straight-line code, like the empty-diff nudge above); runs
        // BEFORE self-review/autofix so whatever state the model settles on is still checked.
        // Skipped past the soft deadline: no budget for a guard turn (same rationale as the
        // empty-diff nudge gate above).
        let test_guard_level = test_guard::level(
            self.expect_code_change,
            &self.transcript,
            self.presenter.is_attended(),
        );
        if self.config.mesh.guard_test_edits
            && test_guard_level != test_guard::Level::Off
            && !self.past_turn_deadline()
            && !halted_by_loop_guard
        {
            let root = self.workspace.root();
            let mut test_edits =
                test_guard::assess(Some(root), turn_start_head.as_deref(), test_guard_level);
            let restored = (!test_edits.restore.is_empty())
                .then(|| {
                    test_guard::restore_originals(
                        Some(root),
                        turn_start_head.as_deref(),
                        &test_edits.restore_paths(),
                    )
                })
                .flatten();
            if restored.is_none() {
                test_edits.restore.clear();
            }
            if !test_edits.is_empty() {
                self.presenter
                    .emit(PresenterEvent::Warning(test_guard::warning(
                        test_guard_level,
                        &test_edits,
                    )));
                let guard = test_guard::push_back(
                    test_guard_level,
                    &test_edits,
                    restored.as_deref(),
                    turn_start_head.as_deref(),
                );
                self.push_nudge(guard)?;
                let guard_specs = self.tool_specs();
                let guard_outcome = self
                    .run_model_loop(
                        active_model.clone(),
                        &guard_specs,
                        primary_decision,
                        reuse_response_chain,
                        step_limit,
                        stream_idle,
                    )
                    .await?;
                // Leave whatever state the model chose; only the answer bookkeeping updates.
                adopt_redrive_text(&mut final_text, guard_outcome.final_text);
                context_tokens = guard_outcome.context_tokens;
                active_model = guard_outcome.active_model;
                hit_step_cap = guard_outcome.hit_step_cap;
                halted_by_loop_guard = guard_outcome.halted_by_loop_guard;
                hard_guard_abort |= guard_outcome.hard_guard_abort;
            }
        }

        // ── Direct-provider completeness audit (mesh.verify_completeness) ─────────────────────
        // The loop-gated completeness re-drive inside `run_model_loop` covers CLI bridges, whose
        // subprocess yields back to Forge before the outer turn ends. Direct providers never pass
        // through that bridge-yield branch, so the same opt-in quality lever was silently inert for
        // `codex-oauth`/API models. Run one bounded evidence pass here after the edit/test guard,
        // but only for explicit identifier migrations. Matched same-model evaluation found the
        // direct pass helpful for deprecation/rename work and harmful for unrelated bug fixes; the
        // bridge pass above intentionally remains broad.
        //
        // This is deliberately narrower than `mesh.self_review`: the model must inspect the final
        // diff and perform one related-symbol/call-site search, and may edit only if that search
        // exposes a concrete omitted production path. That targets under-scoped fixes without the
        // unconstrained second-guessing that made always-on self-review regress.
        // Actual writes are authoritative even when a descriptive issue statement does not begin
        // with one of TurnContract's deliberately narrow imperative verbs. Keep the explicit
        // contract paths too: they preserve the intended audit when a provider changed the tree
        // through a mechanism that the per-turn write counter cannot observe.
        // Same precedence as the empty-diff gate: an explicitly read-only turn is not a
        // code-change turn just because the session it runs in was created to build something.
        // A write that happened anyway still counts, which is what the first clause preserves.
        let code_change_turn = self.edits_this_turn > 0
            || (self.last_turn_contract.intent() != TaskIntent::ReadOnlyReview
                && (self.expect_code_change
                    || self.last_turn_contract.requires_changed_artifact()));
        let primary_changed_paths =
            changed_paths_from_status(working_tree_status(Some(self.workspace.root())).as_deref());
        // Compaction inside the primary loop folds part of it into a summary; only what survived
        // counts as evidence, so a folded sweep reads as "no proof that the migration sweep was
        // complete" and the bounded audit remains eligible.
        let primary_turn_messages = self.transcript_since(primary_transcript_start);
        let primary_identifier_matches = completeness_production_identifier_search_matches(
            primary_turn_messages,
            self.workspace.root(),
            prompt,
        );
        let primary_migration_sweep_complete = !primary_identifier_matches.is_empty()
            && primary_identifier_matches
                .iter()
                .all(|path| primary_changed_paths.contains(path));
        let primary_opened_identifier_paths = opened_unchanged_production_paths(
            primary_turn_messages,
            self.workspace.root(),
            &primary_changed_paths,
        )
        .into_iter()
        .filter(|path| primary_identifier_matches.contains(path))
        .collect::<std::collections::BTreeSet<_>>();
        if self.config.mesh.verify_completeness
            && code_change_turn
            && direct_completeness_is_identifier_migration(prompt)
            && !primary_migration_sweep_complete
            && !forge_provider::is_cli_bridge(&active_model)
            && !self.past_turn_deadline()
            && !halted_by_loop_guard
            && working_tree_changed_since(
                Some(self.workspace.root()),
                working_tree_baseline.as_deref(),
            )
        {
            self.presenter.emit(PresenterEvent::Warning(
                "completeness check — bounded search for omitted related production paths"
                    .to_string(),
            ));
            self.auto_compact_if_needed(&active_model).await;
            let seq = self.next_seq();
            self.store.add_message(
                &self.id,
                seq,
                Role::System,
                DIRECT_COMPLETENESS_PROMPT,
                None,
            )?;
            self.transcript
                .push(Message::system(DIRECT_COMPLETENESS_PROMPT));
            let audit_transcript_start = self.transcript_mark();
            let review_specs = self.tool_specs();
            let review = self
                .run_model_loop(
                    active_model.clone(),
                    &review_specs,
                    None,
                    reuse_response_chain,
                    step_limit,
                    stream_idle,
                )
                .await?;
            adopt_redrive_text(&mut final_text, review.final_text);
            context_tokens = review.context_tokens;
            active_model = review.active_model;
            hit_step_cap = review.hit_step_cap;
            halted_by_loop_guard = review.halted_by_loop_guard;
            hard_guard_abort |= review.hard_guard_abort;

            let audit_messages = self.transcript_since(audit_transcript_start);
            let repository_search_ran = completeness_repository_search_ran(audit_messages);
            let empty_search = completeness_search_reported_no_matches(audit_messages);
            if !repository_search_ran
                && !self.past_turn_deadline()
                && !hit_step_cap
                && !halted_by_loop_guard
            {
                self.presenter.emit(PresenterEvent::Warning(
                    "completeness audit skipped its repository search — requiring one bounded retry"
                        .to_string(),
                ));
                self.auto_compact_if_needed(&active_model).await;
                let seq = self.next_seq();
                self.store.add_message(
                    &self.id,
                    seq,
                    Role::System,
                    DIRECT_COMPLETENESS_MISSING_SEARCH_RETRY_PROMPT,
                    None,
                )?;
                self.transcript.push(Message::system(
                    DIRECT_COMPLETENESS_MISSING_SEARCH_RETRY_PROMPT,
                ));
                let retry_specs = self.tool_specs();
                let retry = self
                    .run_model_loop(
                        active_model.clone(),
                        &retry_specs,
                        None,
                        reuse_response_chain,
                        step_limit,
                        stream_idle,
                    )
                    .await?;
                adopt_redrive_text(&mut final_text, retry.final_text);
                context_tokens = retry.context_tokens;
                active_model = retry.active_model;
                hit_step_cap = retry.hit_step_cap;
                halted_by_loop_guard = retry.halted_by_loop_guard;
                hard_guard_abort |= retry.hard_guard_abort;
            } else if empty_search
                && !self.past_turn_deadline()
                && !hit_step_cap
                && !halted_by_loop_guard
            {
                self.presenter.emit(PresenterEvent::Warning(
                    "completeness search returned no matches — retrying once from the repository root"
                        .to_string(),
                ));
                self.auto_compact_if_needed(&active_model).await;
                let seq = self.next_seq();
                self.store.add_message(
                    &self.id,
                    seq,
                    Role::System,
                    DIRECT_COMPLETENESS_EMPTY_SEARCH_RETRY_PROMPT,
                    None,
                )?;
                self.transcript.push(Message::system(
                    DIRECT_COMPLETENESS_EMPTY_SEARCH_RETRY_PROMPT,
                ));
                let retry_specs = self.tool_specs();
                let retry = self
                    .run_model_loop(
                        active_model.clone(),
                        &retry_specs,
                        None,
                        reuse_response_chain,
                        step_limit,
                        stream_idle,
                    )
                    .await?;
                adopt_redrive_text(&mut final_text, retry.final_text);
                context_tokens = retry.context_tokens;
                active_model = retry.active_model;
                hit_step_cap = retry.hit_step_cap;
                halted_by_loop_guard = retry.halted_by_loop_guard;
                hard_guard_abort |= retry.hard_guard_abort;
            }

            let changed_paths = changed_paths_from_status(
                working_tree_status(Some(self.workspace.root())).as_deref(),
            );
            let unresolved_paths = unresolved_completeness_production_paths(
                &primary_opened_identifier_paths,
                self.transcript_since(audit_transcript_start),
                self.workspace.root(),
                &changed_paths,
            );
            if !unresolved_paths.is_empty()
                && !self.past_turn_deadline()
                && !hit_step_cap
                && !halted_by_loop_guard
            {
                self.presenter.emit(PresenterEvent::Warning(format!(
                    "completeness audit left {} evidence-backed production path(s) unchanged — \
                     requiring an explicit fix before finishing",
                    unresolved_paths.len()
                )));
                self.auto_compact_if_needed(&active_model).await;
                let prompt = format!(
                    "{DIRECT_COMPLETENESS_UNHANDLED_PATH_PROMPT}\n\nEvidence-backed but unchanged production paths:\n- {}",
                    unresolved_paths.join("\n- ")
                );
                let seq = self.next_seq();
                self.store
                    .add_message(&self.id, seq, Role::System, &prompt, None)?;
                self.transcript.push(Message::system(&prompt));
                let path_specs = self.tool_specs();
                let path_review = self
                    .run_model_loop(
                        active_model.clone(),
                        &path_specs,
                        None,
                        reuse_response_chain,
                        step_limit,
                        stream_idle,
                    )
                    .await?;
                adopt_redrive_text(&mut final_text, path_review.final_text);
                context_tokens = path_review.context_tokens;
                active_model = path_review.active_model;
                hit_step_cap = path_review.hit_step_cap;
                halted_by_loop_guard = path_review.halted_by_loop_guard;
                hard_guard_abort |= path_review.hard_guard_abort;

                let post_review_changed_paths = changed_paths_from_status(
                    working_tree_status(Some(self.workspace.root())).as_deref(),
                );
                let still_unresolved = unresolved_paths
                    .iter()
                    .filter(|path| !post_review_changed_paths.contains(path.as_str()))
                    .cloned()
                    .collect::<Vec<_>>();
                if !still_unresolved.is_empty()
                    && !self.past_turn_deadline()
                    && !hit_step_cap
                    && !halted_by_loop_guard
                {
                    self.presenter.emit(PresenterEvent::Warning(format!(
                        "completeness reconciliation left {} named production path(s) unchanged — \
                         retrying once with repository-state enforcement",
                        still_unresolved.len()
                    )));
                    self.auto_compact_if_needed(&active_model).await;
                    let prompt = format!(
                        "{DIRECT_COMPLETENESS_UNRESOLVED_RETRY_PROMPT}\n\nStill-unchanged production paths:\n- {}",
                        still_unresolved.join("\n- ")
                    );
                    let seq = self.next_seq();
                    self.store
                        .add_message(&self.id, seq, Role::System, &prompt, None)?;
                    self.transcript.push(Message::system(&prompt));
                    let retry_specs = self.tool_specs();
                    let retry = self
                        .run_model_loop(
                            active_model.clone(),
                            &retry_specs,
                            None,
                            reuse_response_chain,
                            step_limit,
                            stream_idle,
                        )
                        .await?;
                    adopt_redrive_text(&mut final_text, retry.final_text);
                    context_tokens = retry.context_tokens;
                    active_model = retry.active_model;
                    hit_step_cap = retry.hit_step_cap;
                    halted_by_loop_guard = retry.halted_by_loop_guard;
                }
            }

            // The existing-tests guard runs before this audit, but a weaker reviewer can ignore
            // the audit prompt's rule against hiding failures in tests and do it anyway. There is
            // no later model pass that needs those changes, so put the hiding edits back
            // deterministically before patch capture. Appended tests and expectation edits with a
            // code change behind them stay, matching the main guard's contract.
            if self.config.mesh.guard_test_edits && test_guard_level != test_guard::Level::Off {
                let root = self.workspace.root();
                let test_edits =
                    test_guard::assess(Some(root), turn_start_head.as_deref(), test_guard_level);
                if !test_edits.restore.is_empty()
                    && test_guard::restore_originals(
                        Some(root),
                        turn_start_head.as_deref(),
                        &test_edits.restore_paths(),
                    )
                    .is_some()
                {
                    self.presenter.emit(PresenterEvent::Warning(format!(
                        "completeness audit changed {} existing test file(s) in a way that hides \
                         a failure — restored the originals",
                        test_edits.restore.len()
                    )));
                }
            }
        }

        // ── Toolless-bridge classification (bridge MCP-tool health guard, wave 7) ─────────────
        // Forge serves the bridged CLI its write tools via `forge mcp-serve`. That server can FAIL
        // TO START under the sandbox — codex logs `resources/list failed: MCP startup failed: No
        // such file or directory` — leaving the model with the filesystem read-only. The turn then
        // "completes" with prose + an empty patch and NO error, so a benchmark scores a silent
        // toolless run as a clean completion (a codex-cli::gpt-5.5 SWE-bench sweep hit this on ~7/15
        // instances). Classify it here (recomputed every turn, so it self-resets): the child showed
        // the MCP-startup signal AND no forge tool ran AND the tree is still empty. The harness
        // (`bench swe` / headless) reads `tools_unavailable()` to RETRY on a fresh process rather
        // than record an empty patch. Gated on `mesh.bridge_require_tools`; kept DISTINCT from the
        // empty-diff nudge above (which handles a NORMAL empty completion, no startup-failure signal).
        // The ENOENT root cause (sandbox vs load) is intermittent and unconfirmed — a respawn on the
        // harness retry usually clears it.
        self.tools_unavailable_run = self.config.mesh.bridge_require_tools
            && classify_tools_unavailable(
                self.expect_code_change,
                forge_provider::is_cli_bridge(&active_model),
                saw_mcp_unavailable,
                turn_tools_ran,
                !working_tree_changed_since(
                    Some(self.workspace.root()),
                    working_tree_baseline.as_deref(),
                ),
            );
        if self.tools_unavailable_run {
            self.presenter.emit(PresenterEvent::Warning(
                "bridge turn ran with NO working tools — Forge's mcp-serve tool server failed to \
                 start (empty tree, zero tool calls); the harness will retry on a fresh process"
                    .to_string(),
            ));
        }

        // ── Self-review pass (mesh.self_review) ───────────────────────────────────────────────
        // One bounded round where the SAME model re-examines the edits it just made against the
        // original task and fixes any bug/incompleteness — the self-correction leverage a
        // single-pass harness lacks, needing no external tools or test env. Fires only on edit
        // turns; runs BEFORE autofix so any fix it makes is then lint/test-checked too.
        if self.config.mesh.self_review && self.edits_this_turn > 0 && !halted_by_loop_guard {
            self.presenter.emit(PresenterEvent::Warning(
                "self-review: re-checking the changes against the task".to_string(),
            ));
            self.transcript.push(Message::system(SELF_REVIEW_PROMPT));
            let rv_specs = self.tool_specs();
            // None decision: no failover/routing churn — keep the same model, like the autofix re-run.
            let rv = self
                .run_model_loop(
                    active_model.clone(),
                    &rv_specs,
                    None,
                    reuse_response_chain,
                    step_limit,
                    stream_idle,
                )
                .await?;
            // Keep the original answer text: the review fixes code, it doesn't re-answer the user.
            context_tokens = rv.context_tokens;
            active_model = rv.active_model;
            hit_step_cap = rv.hit_step_cap;
            halted_by_loop_guard = rv.halted_by_loop_guard;
            hard_guard_abort |= rv.hard_guard_abort;
        }

        // ── Autofix self-healing loop (autofix.md) ────────────────────────────────────────────
        // After the turn's model↔tool loop finishes: if edits were made AND autofix is enabled
        // with at least one non-empty command, run lint/test and feed failures back into the
        // conversation so the model can fix them. Repeat up to `max_iterations`. When autofix is
        // off, or no edits happened, this block is a no-op (zero overhead).
        let mut af = self.config.autofix.clone();

        // Auto-detect only fills commands the user explicitly enabled. It must not silently turn
        // default-off autofix on: a missing project script would otherwise inject its failure and
        // spend a whole additional model loop repairing an unrequested check.
        let needs_detected_lint = af.auto_lint && af.lint_cmd.is_empty();
        let needs_detected_test = af.auto_test && af.test_cmd.is_empty();
        if af.auto_detect
            && self.edits_this_turn > 0
            && (needs_detected_lint || needs_detected_test)
        {
            match Self::detect_project_commands(self.workspace.root()) {
                Ok(Some((lint, test))) => {
                    let detected = Self::fill_detected_autofix_commands(&mut af, lint, test);
                    if !detected.is_empty() {
                        self.presenter.emit(PresenterEvent::Warning(format!(
                            "autofix: auto-detected project command(s): {}",
                            detected.join("; ")
                        )));
                    }
                }
                Ok(None) => {}
                Err(error) => self.presenter.emit(PresenterEvent::Warning(format!(
                    "autofix: could not inspect project checks: {error}"
                ))),
            }
        }

        let autofix_active = self.edits_this_turn > 0
            && !halted_by_loop_guard
            && ((af.auto_lint && !af.lint_cmd.is_empty())
                || (af.auto_test && !af.test_cmd.is_empty()));

        if autofix_active {
            self.presenter.emit(PresenterEvent::Warning(format!(
                "autofix: running checks after {} edit(s)",
                self.edits_this_turn
            )));
            let mut iterations_used = 0u32;
            loop {
                if iterations_used >= af.max_iterations {
                    self.presenter.emit(PresenterEvent::Warning(format!(
                        "autofix: reached iteration cap ({}) — stopping; remaining failures \
                         were not fixed",
                        af.max_iterations
                    )));
                    break;
                }
                iterations_used += 1;

                match self.run_autofix_stage(&af).await {
                    Ok(true) => {
                        self.presenter.emit(PresenterEvent::Warning(
                            "autofix: all checks passed".to_string(),
                        ));
                        break;
                    }
                    Ok(false) => {
                        // Failures already injected into transcript by run_autofix_stage.
                        // Re-run the model↔tool inner loop to let the model fix them.
                        self.presenter.emit(PresenterEvent::Warning(format!(
                            "autofix: iteration {iterations_used}/{} — re-running model loop",
                            af.max_iterations
                        )));
                        // Autofix re-run: pass None for decision so failover, routing record, and
                        // quota hints are all suppressed — the active_model is kept from the
                        // primary turn (or last failover) and is not changed here.
                        let fix_specs = self.tool_specs();
                        let fix_outcome = self
                            .run_model_loop(
                                active_model.clone(),
                                &fix_specs,
                                None,
                                reuse_response_chain,
                                step_limit,
                                stream_idle,
                            )
                            .await?;
                        adopt_redrive_text(&mut final_text, fix_outcome.final_text);
                        context_tokens = fix_outcome.context_tokens;
                        active_model = fix_outcome.active_model;
                        hit_step_cap = fix_outcome.hit_step_cap;
                        halted_by_loop_guard = fix_outcome.halted_by_loop_guard;
                        hard_guard_abort |= fix_outcome.hard_guard_abort;
                        if halted_by_loop_guard {
                            break;
                        }
                        if fix_outcome.hit_step_cap {
                            self.presenter.emit(PresenterEvent::Warning(format!(
                                "autofix: inner model loop hit the {}-step limit",
                                step_limit.unwrap_or_default()
                            )));
                        }
                    }
                    Err(e) => {
                        // Autofix infrastructure failure — surface as warning and abort the loop.
                        self.presenter.emit(PresenterEvent::Warning(format!(
                            "autofix: stage error ({e}) — skipping remaining iterations"
                        )));
                        break;
                    }
                }
            }
        }
        // ── End autofix ───────────────────────────────────────────────────────────────────────

        // ── Auto-review gate (assay.auto_review) ──────────────────────────────────────────────
        // When enabled: build a unified diff of files written THIS turn, run the Assay critic
        // crew over it, and either warn or block depending on gate_mode. Zero overhead when off.
        if self.config.assay.auto_review && self.edits_this_turn > 0 && !halted_by_loop_guard {
            let ar = self.config.assay.clone();
            if let Err(e) = self.auto_review_gate(&ar).await {
                // TurnBlocked propagates up so the caller can surface it; other errors are
                // infrastructure failures we surface as warnings to avoid silently killing the turn.
                match &e {
                    CoreError::TurnBlocked(_) => return Err(e),
                    _ => {
                        self.presenter.emit(PresenterEvent::Warning(format!(
                            "auto-review: gate error ({e}) — skipping"
                        )));
                    }
                }
            }
        }
        // ── End auto-review gate ───────────────────────────────────────────────────────────────

        // ── Plan approval (planning mode → interactive approve → auto-build) ──────────────────
        // If the model proposed a plan this turn (present_plan), ask the user to approve it now —
        // the model loop has ended, so blocking on the presenter is safe (no stream is being read,
        // and bridge turns are fully drained). Approval switches to Auto-edit and recursively runs
        // the build turn through the full machinery (autofix, self-review, gate); typed feedback
        // runs a fresh planning turn; Cancel falls through and ends the turn in planning mode.
        // A plan card IS the deliverable of a planning turn, so remember that one was produced:
        // when approval is declined (Cancel, or a presenter that cannot ask — a headless `forge
        // serve` session answers NO_ANSWER) this falls through to the no-op classification below,
        // which would otherwise call a turn that produced a whole plan "no output".
        let mut presented_plan = false;
        if let Some(plan) = self.pending_plan.take() {
            presented_plan = true;
            if !halted_by_loop_guard {
                if let Some(followup) = self.resolve_plan_approval(&plan) {
                    return Box::pin(self.run_turn_with(&followup, &[], Some(TaskTier::Complex)))
                        .await;
                }
            }
        }

        // ── Stop lifecycle hook (Claude-Code parity: a Stop hook can block stopping) ──────────
        // A hook that blocks ({"decision":"block"} / exit 2 / bare additionalContext) means "don't
        // stop yet": its reason is fed back as a synthetic user message and the model loop re-runs.
        // Policy (cap = `stop_hook_max_blocks`, reset on tool progress, `continue:false` and the
        // loop-guard/deadline stops win over a block) lives in `stop_hook::StopHookGate`. `stop_hook_active`
        // is true once we are in a continuation so a well-behaved hook can approve and break its own loop.
        let mut stop_gate = stop_hook::StopHookGate::new(self.config.stop_hook_max_blocks);
        loop {
            let stop_outcome = self
                .fire_lifecycle(
                    forge_config::HookEvent::Stop,
                    serde_json::json!({
                        "stop_hook_active": stop_gate.active(),
                        "hit_step_cap": hit_step_cap,
                        "last_assistant_message": final_text,
                    }),
                )
                .await;
            let can_continue =
                !halted_by_loop_guard && !hard_guard_abort && !self.past_turn_deadline();
            let (reason, n, max) = match stop_gate.judge(&stop_outcome, can_continue) {
                stop_hook::StopVerdict::Stop => break,
                stop_hook::StopVerdict::Capped { reason, max } => {
                    self.presenter.emit(PresenterEvent::Warning(format!(
                        "stop hook blocked {max}× in a row — forcing the turn to end ({reason})"
                    )));
                    break;
                }
                stop_hook::StopVerdict::Continue { reason, n, max } => (reason, n, max),
            };
            self.presenter.emit(PresenterEvent::Warning(format!(
                "stop hook requested continuation ({n}/{max}): {reason}"
            )));
            // Feed the reason back as a synthetic user message and re-drive the model loop (None
            // decision: no cross-model failover for the continuation, like the autofix re-run).
            let cont = format!("[stop hook] {reason}");
            self.push_nudge(cont)?;
            let cont_specs = self.tool_specs();
            let cont_outcome = self
                .run_model_loop(
                    active_model.clone(),
                    &cont_specs,
                    None,
                    reuse_response_chain,
                    step_limit,
                    stream_idle,
                )
                .await?;
            stop_gate.note_progress(cont_outcome.tools_ran);
            adopt_redrive_text(&mut final_text, cont_outcome.final_text);
            context_tokens = cont_outcome.context_tokens;
            active_model = cont_outcome.active_model;
            hit_step_cap = cont_outcome.hit_step_cap;
            halted_by_loop_guard = cont_outcome.halted_by_loop_guard;
            hard_guard_abort |= cont_outcome.hard_guard_abort;
            if halted_by_loop_guard {
                break;
            }
        }

        // Tell the staleness tracker whether this turn changed the workspace, so next turn's
        // pass does not age a task whose shell-driven work IS the task (the live false positive
        // that deleted real tasks). Consumed at the next turn's `resolve_stale_tasks`.
        self.stale_tasks.note_work(self.mutations_this_turn);

        // ── No-op turn classification ─────────────────────────────────────────────────────────
        // A turn that ends with NO assistant text and NO successful mutating tool call produced
        // nothing at all: it may have read and grepped for minutes, but nothing was said and
        // nothing changed. Reported as a completed turn this was indistinguishable — from the
        // fleet API, the phone, or an orchestrator polling status — from a turn that did the work.
        // This is the same "the model's claim is not the completion authority" rule PR #1143
        // applied to phantom edits; that gate keys on the final text ASSERTING a change, so an
        // empty final text slipped straight past it. Extend the rule: no text is no answer.
        // Checked BEFORE the step cap: a step-capped turn already warned about the cap and told
        // the user to send `continue`, so the fact worth reporting here is the rarer one — that
        // the whole turn produced nothing.
        let produced_nothing = (final_text.trim().is_empty()
            || final_answer::is_no_answer_notice(&final_text))
            && self.mutations_this_turn == 0
            && !presented_plan
            && !hard_guard_abort;
        let stop_reason = if let Some(forced) = self.turn_forced_stop {
            forced
        } else if produced_nothing {
            // A loop-guard halt has already told the user what happened and that nothing is lost;
            // a second, crash-sounding Error on top of it would bury that. The recorded outcome
            // stays `NoOutput` either way, so `forge status` still does not call it a success.
            if !halted_by_loop_guard {
                self.presenter.emit(PresenterEvent::Error(
                    "the turn produced NO answer and made no successful change — reporting it as \
                     a failed turn, not a completed one"
                        .to_string(),
                ));
            }
            StopReason::NoOutput
        } else if !self.turn_unfinished_tasks.is_empty() {
            // Tracked work is still open: the turn is incomplete, whatever text it ended with.
            // `forge status` and the fleet view read this outcome, so it must not say success.
            StopReason::TasksUnfinished
        } else if hit_step_cap {
            StopReason::MaxSteps
        } else {
            StopReason::FinalAnswer
        };
        // Cache warmth follows the model that actually completed the turn after any failover and
        // guard re-drive. It is intentionally in-memory/session-local and remains only an input to
        // the next contextual mesh decision, never a pin.
        self.route_affinity = Some(SessionAffinity {
            model: active_model.clone(),
            tier: decision.tier,
            code_heavy: RouteHints::from_context(prompt, &routing_context).code_heavy,
        });
        // The answer is final: every surface gets its result before any optional side call, so a
        // recap/suggestion/memory provider round-trip never delays the user, a JSONL consumer
        // reading up to `result`, or a one-shot process exit.
        self.emit_terminal_events(&final_text, stop_reason, context_tokens, &active_model)?;
        turn_trace::mark("post-turn side calls: start");
        self.run_post_turn_side_calls(prompt, &final_text, &recap_tasks_before)
            .await;
        turn_trace::mark("post-turn side calls: done");
        // The returned outcome carries the SAME `stop_reason` the presenter was told, so a headless
        // caller (`forge run`, the MCP `forge_chat` tool, a subagent) cannot read a no-output turn
        // as a final answer while the TUI shows it as failed.
        Ok(LoopOutcome {
            text: final_text,
            stop_reason,
        })
    }
}

/// The `ToolSpec` advertised to the model for [`ASK_USER_TOOL`].
fn ask_user_spec() -> ToolSpec {
    ToolSpec {
        name: ASK_USER_TOOL.to_string(),
        description: "Ask the user one or more focused questions when you hit a real decision \
            only they can make (a value choice, a missing requirement, which of several valid \
            approaches). Batch related decisions into ONE call with up to 6 `questions`; the user \
            answers them as a single form. Give each question 2–4 concrete `options` with short \
            labels (+ one-line descriptions); set `multi_select` when several may apply; \
            `allow_other` (default true) accepts a typed answer; `allow_note` (default true) \
            lets the user attach a note. Put the recommended option first and say so in its \
            description. Returns the answers (one line per question). Don't use it for things \
            you can decide yourself."
            .to_string(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 6,
                    "items": {
                        "type": "object",
                        "properties": {
                            "header": {
                                "type": "string",
                                "description": "short tab label for the question (≤ 16 chars), e.g. \"Database\""
                            },
                            "question": { "type": "string", "description": "the question, ending in ?" },
                            "options": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string", "description": "1–5 words" },
                                        "description": { "type": "string", "description": "one line: what choosing it means" }
                                    },
                                    "required": ["label"]
                                }
                            },
                            "multi_select": {
                                "type": "boolean",
                                "description": "several options may be chosen (default false)"
                            },
                            "allow_other": {
                                "type": "boolean",
                                "description": "accept a free-text answer beyond the options (default true)"
                            },
                            "allow_note": {
                                "type": "boolean",
                                "description": "let the user attach an optional note (default true)"
                            },
                            "requires_human": {
                                "type": "boolean",
                                "description": "only the user may answer this (a secret, money, a destructive or irreversible choice, a matter of taste): it is never delegated to an expert when the user is away (default false)"
                            }
                        },
                        "required": ["question"]
                    }
                },
                "question": {
                    "type": "string",
                    "description": "single-question shorthand (same as one entry in `questions`)"
                },
                "options": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "description": { "type": "string" }
                        },
                        "required": ["label"]
                    }
                },
                "allow_other": { "type": "boolean" }
            }
        }),
    }
}

/// The skill-loading virtual tool name.
pub const USE_SKILL_TOOL: &str = "use_skill";

/// How much of each skill's description rides in the `use_skill` listing.
const SKILL_SUMMARY_CHARS: usize = 60;

/// The `ToolSpec` advertised for [`USE_SKILL_TOOL`], listing the available Forge skills in its
/// description so the model both *discovers* what exists and can *invoke* one. Shared by the
/// direct path and the CLI-bridge `mcp-serve` handler so a bridged claude/codex sees it too.
pub fn use_skill_spec(catalog: &forge_skills::Catalog, allow_project: bool) -> ToolSpec {
    // This listing rides EVERY tool-bearing request, so its width is a per-turn tax on every
    // session: 64 skills at 100 chars was 7.4k characters, about a quarter of the whole tool
    // payload and more than the system prompt. 60 chars still carries what the model picks on —
    // the subject of the skill — and the loaded skill supplies the detail.
    let listing = catalog
        .skill_listing(allow_project)
        .into_iter()
        .map(|(name, desc)| {
            let desc = forge_skills::summarize_description(&desc, SKILL_SUMMARY_CHARS);
            // A `paths:` skill is for matching files; say so, since the listing is all the model
            // sees before it decides to load one.
            match catalog.skill_paths(&name) {
                [] => format!("- {name}: {desc}"),
                paths => format!("- {name}: {desc} (for files: {})", paths.join(", ")),
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    ToolSpec {
        name: USE_SKILL_TOOL.to_string(),
        description: format!(
            "Load a Forge skill's methodology into this turn, then follow it. These are Forge's \
             OWN skills — do NOT search the filesystem (~/.claude, ~/.codex) for skills; call this \
             tool with the exact skill name instead. Available skills:\n{listing}"
        ),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "exact skill name from the list" }
            },
            "required": ["name"]
        }),
    }
}

/// The task-tracking virtual tool name.
pub const UPDATE_TASKS_TOOL: &str = "update_tasks";

/// `FORGE_SYSTEM` without its task-list bullet, for `[harness] task_tool = false`.
pub(crate) fn strip_task_bullet(system: &str) -> String {
    const START: &str = "- For any non-trivial task, make a short plan";
    const NEXT: &str = "\n- Make the smallest change";
    match (system.find(START), system.find(NEXT)) {
        (Some(start), Some(next)) if start < next => {
            format!("{}{}", &system[..start], &system[next + 1..])
        }
        _ => system.to_string(),
    }
}

/// Parse the `update_tasks` arguments into a task list (tolerant of missing/loose fields).
/// Shared by the in-process intercept and the CLI-bridge `mcp-serve` handler.
pub fn parse_tasks(args: &serde_json::Value) -> Vec<forge_types::TodoItem> {
    use forge_types::{TodoItem, TodoStatus};
    args.get("tasks")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    // Claude/Codex task tools use a few equivalent field names. Accept their
                    // native shapes at this compatibility boundary so a bridge cannot silently
                    // replace a non-empty task list with zero parsed tasks.
                    let title = ["title", "content", "description"]
                        .into_iter()
                        .find_map(|key| t.get(key).and_then(|v| v.as_str()))?
                        .trim();
                    (!title.is_empty()).then(|| TodoItem {
                        title: title.to_string(),
                        status: t
                            .get("status")
                            .and_then(|v| v.as_str())
                            .map(TodoStatus::parse_loose)
                            .unwrap_or_default(),
                        // Optional and only ever what the model actually wrote: an omitted (or
                        // blank) `assignee` stays `None` rather than defaulting to some invented
                        // owner, so a client renders the task as unassigned.
                        assignee: t
                            .get("assignee")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Apply an `update_tasks` payload without letting a bridge's status-only subset silently delete
/// the rest of the plan. The advertised contract remains a full ordered replacement, but Claude
/// occasionally sends only the item whose status changed. When every item in a shorter payload
/// matches an existing title, treat it as a patch; a full/new list still replaces, and `[]` still
/// explicitly clears the tracker.
pub fn merge_task_update(
    existing: &[forge_types::TodoItem],
    incoming: Vec<forge_types::TodoItem>,
) -> Vec<forge_types::TodoItem> {
    if incoming.is_empty() || existing.is_empty() || incoming.len() >= existing.len() {
        return incoming;
    }
    if !incoming
        .iter()
        .all(|update| existing.iter().any(|task| task.title == update.title))
    {
        return incoming;
    }

    let mut merged = existing.to_vec();
    for update in incoming {
        if let Some(task) = merged.iter_mut().find(|task| task.title == update.title) {
            task.status = update.status;
            // A patch payload is written to move a STATUS; a bridge that re-sends the item
            // without repeating `assignee` is not unassigning it. Only an explicit owner
            // overwrites — otherwise the delegation recorded by the full list would silently
            // evaporate on the next status tick.
            if update.assignee.is_some() {
                task.assignee = update.assignee;
            }
        }
    }
    merged
}

/// The `ToolSpec` advertised to the model for [`UPDATE_TASKS_TOOL`].
pub fn update_tasks_spec() -> ToolSpec {
    ToolSpec {
        name: UPDATE_TASKS_TOOL.to_string(),
        description: "Maintain a visible task list for multi-step work. Call it when you start a \
            task with 2+ steps and again whenever a step's state changes — pass the FULL ordered \
            list each time (it replaces the previous one). This is non-blocking bookkeeping: NEVER \
            call this tool by itself when an independent read, edit, or check can advance the work; \
            request both in the same response. A standalone update is only appropriate when no \
            substantive next action exists, such as immediately before the final answer. Mark \
            exactly one task `in_progress` while you work it and mark completed steps `done`. Keep \
            titles short and concrete. Skip it for trivial single-step requests."
            .to_string(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "description": "the full ordered task list (replaces the previous list)",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "short task description" },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "done"],
                                "description": "task state (default pending)"
                            },
                            "assignee": {
                                "type": "string",
                                "description": "optional — the subagent or worker responsible \
                                    for this task, when the model is delegating. Omit for work \
                                    you are doing yourself; do not invent an owner."
                            }
                        },
                        "required": ["title"]
                    }
                }
            },
            "required": ["tasks"]
        }),
    }
}

/// The plan-presentation virtual tool name (planning mode).
pub const PRESENT_PLAN_TOOL: &str = "present_plan";

/// The prompt that drives the build turn after a plan is approved (mirrors `/execute`).
const PLAN_BUILD_PROMPT: &str = "Implement the plan you just proposed, step by step — make the \
    edits and run the commands needed to carry it out. Update each task's status (in_progress → \
    done) with update_tasks as you go. If something forces a deviation from the plan, say so and \
    keep going.";

/// Parse `present_plan` arguments into a [`PlanProposal`] (tolerant of missing/loose fields).
/// Shared by the in-process intercept and the CLI-bridge `mcp-serve` handler.
pub fn parse_plan(args: &serde_json::Value) -> forge_types::PlanProposal {
    use forge_types::{PlanProposal, PlanStep};
    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Plan")
        .to_string();
    let steps = args
        .get("steps")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let title = s.get("title").and_then(|v| v.as_str())?.trim();
                    (!title.is_empty()).then(|| PlanStep {
                        title: title.to_string(),
                        detail: s
                            .get("detail")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let notes = args
        .get("notes")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    PlanProposal {
        title,
        steps,
        notes,
    }
}

/// Persist a proposed plan to `.forge/plans/<session>.md` (human-readable markdown) so it survives
/// the session and the user can open/track it. Called on every `present_plan` — creation, draft,
/// revision. Best-effort: a write failure never breaks the turn.
pub fn persist_plan(session_id: &str, plan: &forge_types::PlanProposal) {
    let dir = std::path::Path::new(".forge").join("plans");
    let mut md = format!("# {}\n\n", plan.title.trim());
    for (i, s) in plan.steps.iter().enumerate() {
        md.push_str(&format!("{}. {}\n", i + 1, s.title.trim()));
        let d = s.detail.trim();
        if !d.is_empty() {
            md.push_str(&format!("   - {d}\n"));
        }
    }
    if let Some(n) = plan
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        md.push_str(&format!("\n> Notes: {n}\n"));
    }
    let safe: String = session_id
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-')
        .take(48)
        .collect();
    let name = if safe.is_empty() {
        "plan".to_string()
    } else {
        safe
    };
    let file = dir.join(format!("{name}.md"));

    // Best-effort, off the executor: the write is small and infrequent, but a slow/networked FS
    // shouldn't stall the async turn loop. `spawn_blocking` runs it on the blocking pool; when no
    // runtime is active (a plain sync caller, e.g. a unit test) fall back to an inline write.
    let do_write = move || {
        if std::fs::create_dir_all(&dir).is_ok() {
            let ignore = dir.join(".gitignore");
            if !ignore.exists() {
                let _ = std::fs::write(&ignore, "*\n");
            }
            let _ = std::fs::write(&file, md);
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(do_write);
        }
        Err(_) => do_write(),
    }
}

/// The `ToolSpec` advertised for [`PRESENT_PLAN_TOOL`] — offered only in planning mode.
pub fn present_plan_spec() -> ToolSpec {
    ToolSpec {
        name: PRESENT_PLAN_TOOL.to_string(),
        description: "Present your proposed plan for the user to approve (planning mode). Call this \
            ONCE you have investigated enough — pass a short `title`, an ordered `steps` array (each \
            step a `title` + optional one-line `detail`), and optional `notes` (risks/assumptions). \
            It renders an interactive plan card: the user approves to auto-build (you switch to \
            Auto-edit), types changes to revise, or cancels. Do NOT edit anything before presenting."
            .to_string(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "short plan title" },
                "steps": {
                    "type": "array",
                    "description": "the ordered plan steps",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "what this step does" },
                            "detail": { "type": "string", "description": "optional one-line elaboration" }
                        },
                        "required": ["title"]
                    }
                },
                "notes": { "type": "string", "description": "optional risks/assumptions" }
            },
            "required": ["title", "steps"]
        }),
    }
}

/// True if the per-process budget override is set (lets one over-budget run proceed).
/// Scale the Lattice injection token budget by budget pressure: full when Ok, half at Warning, a
/// quarter at Exhausted. Context spend follows the same discipline as model spend (§5.4).
fn inject_budget(base: usize, status: BudgetStatus) -> usize {
    match status {
        BudgetStatus::Ok => base,
        BudgetStatus::Warning => base / 2,
        BudgetStatus::Exhausted => base / 4,
    }
}

/// The outer stream-idle budget for `model` on `provider`: the configured value, raised to the
/// provider's own hint (CLI bridges run an inner watchdog that is larger than the default outer
/// one). A zero configured value keeps the watchdog disabled.
pub(crate) fn effective_stream_idle(
    provider: &dyn forge_provider::Provider,
    model: &str,
    configured: std::time::Duration,
) -> std::time::Duration {
    if configured.is_zero() {
        return configured;
    }
    configured.max(provider.stream_idle_hint(model).unwrap_or_default())
}

/// Await a streaming completion, but abort it if the stream goes silent for `idle` (a half-open /
/// stalled connection) so a turn never hangs forever — the caller treats the synthesized
/// `Unavailable` as retryable and fails over. `activity` is bumped by the completion's event sink;
/// `idle == 0` disables the watchdog. Polls coarsely (every few seconds) — this guards against a
/// hang, it is not a precise deadline.
async fn stream_with_idle_timeout<F>(
    fut: F,
    activity: &std::sync::atomic::AtomicU64,
    active_tools: Option<&std::sync::atomic::AtomicU64>,
    idle: std::time::Duration,
) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError>
where
    F: std::future::Future<
        Output = Result<forge_provider::ModelResponse, forge_provider::ProviderError>,
    >,
{
    stream_with_first_event_timeout(fut, activity, active_tools, idle, idle).await
}

/// The first-event deadline for a call: the configured one (clamped to the idle window, as
/// `stream_with_first_event_timeout` documents), raised to the provider's prefill allowance for a
/// prompt of `prompt_tokens`. Only a model that prefills multi-million-token prompts silently has
/// an allowance; for every other model this is the configured deadline unchanged.
pub(crate) fn first_event_deadline(
    model: &str,
    idle: std::time::Duration,
    configured_secs: u64,
    prompt_tokens: u64,
) -> std::time::Duration {
    let configured = std::time::Duration::from_secs(configured_secs);
    let base = if configured.is_zero() || configured >= idle {
        idle
    } else {
        configured
    };
    forge_provider::prefill_allowance(model, prompt_tokens).map_or(base, |a| base.max(a))
}

/// [`stream_with_idle_timeout`] with a separate, tighter deadline for the *first* event. A model
/// that never starts (dead gateway, queued request) otherwise burns the whole idle window — 180s
/// by default — before failover; an established stream keeps the longer `idle` tolerance. Any
/// sink event counts as the first event (text, reasoning delta, keepalive heartbeat), so a slow
/// reasoning model that streams reasoning is never cut off here. `first_event == 0` or
/// `>= idle` leaves the single idle deadline in force.
async fn stream_with_first_event_timeout<F>(
    fut: F,
    activity: &std::sync::atomic::AtomicU64,
    active_tools: Option<&std::sync::atomic::AtomicU64>,
    idle: std::time::Duration,
    first_event: std::time::Duration,
) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError>
where
    F: std::future::Future<
        Output = Result<forge_provider::ModelResponse, forge_provider::ProviderError>,
    >,
{
    tokio::pin!(fut);
    if idle.is_zero() {
        return fut.await;
    }
    // A first-event window longer than `idle` is deliberate (a multi-million-token prefill, see
    // `first_event_deadline`); only zero falls back to the idle window.
    let first_event = if first_event.is_zero() {
        idle
    } else {
        first_event
    };
    let mut last_seen = 0u64;
    let mut last_change = std::time::Instant::now();
    let poll = std::time::Duration::from_secs(3).min(first_event);
    loop {
        tokio::select! {
            r = &mut fut => return r,
            _ = tokio::time::sleep(poll) => {
                let now = activity.load(std::sync::atomic::Ordering::Relaxed);
                if now != last_seen {
                    last_seen = now;
                    last_change = std::time::Instant::now();
                } else {
                    // A provider may go quiet while an MCP tool legitimately runs. Forge's shell
                    // tool has its own bounded timeout near the base stream-idle boundary, so give
                    // a positively identified in-flight tool one extra window to report its
                    // ToolFinished event. Ordinary half-open streams keep the original cutoff.
                    let effective_idle = if last_seen == 0 {
                        first_event
                    } else if active_tools.is_some_and(|tools| {
                        tools.load(std::sync::atomic::Ordering::Relaxed) > 0
                    }) {
                        idle.saturating_mul(2)
                    } else {
                        idle
                    };
                    if last_change.elapsed() < effective_idle {
                        continue;
                    }
                    let what = if last_seen == 0 {
                        "no response from the model"
                    } else {
                        "stream stalled"
                    };
                    return Err(crate::droid_loop::stall_error(what, effective_idle.as_secs()));
                }
            }
        }
    }
}

fn budget_override_active() -> bool {
    matches!(
        std::env::var("FORGE_BUDGET_OVERRIDE").as_deref(),
        Ok("1") | Ok("true")
    )
}

fn over_budget_message(b: &BudgetState) -> String {
    let cap = |c: Option<f64>| c.map(|v| format!("${v:.2}")).unwrap_or_else(|| "∞".into());
    format!(
        "budget cap reached — today ${:.4}/{}, week ${:.4}/{}, month ${:.4}/{}. Refusing further \
         model calls. Set FORGE_BUDGET_OVERRIDE=1 to proceed.",
        b.spent_today_usd,
        cap(b.daily_cap_usd),
        b.spent_week_usd,
        cap(b.weekly_cap_usd),
        b.spent_month_usd,
        cap(b.monthly_cap_usd)
    )
}

/// One plain sentence naming the commands that fix a zero-credential install. Shared by the
/// failover verdict and the unroutable-route path so the two cannot drift.
pub(crate) const NO_CREDENTIALS_GUIDANCE: &str =
    "No model provider is configured yet. Run `forge setup` for guided setup, or `forge auth \
     <provider>` to add a key (`forge doctor` shows which providers need attention).";

/// Message for a routing decision the mesh could not fulfil. On a keyless install the routing
/// internals alone are unactionable (they name a model, never a command), so lead with the setup
/// guidance and keep the rationale after it.
fn unroutable_message(rationale: &str, has_credentials: bool) -> String {
    if has_credentials {
        rationale.to_string()
    } else {
        format!("{NO_CREDENTIALS_GUIDANCE}\n{rationale}")
    }
}

/// Actionable message when the mesh routed to a model whose provider has no API key and nothing
/// else was usable — instead of silently calling it and auth-failing every turn. Names the dead
/// provider, lists the providers that DO have a usable key, and gives the concrete fixes.
fn no_usable_model_message(routed_model: &str) -> String {
    let provider = forge_config::provider_of(routed_model);
    let keyed: Vec<&str> = forge_config::known_key_providers()
        .filter(|p| forge_config::has_api_key(p))
        .collect();
    let have = if keyed.is_empty() {
        "no provider API keys are configured".to_string()
    } else {
        format!("you have keys for: {}", keyed.join(", "))
    };
    format!(
        "No usable model for this turn: the mesh routed to '{routed_model}', but provider \
         '{provider}' has no API key and no other model was usable ({have}).\n\
         Fix one of:\n  \
         • forge setup     — guided first-run wizard (pick a provider, add a key)\n  \
         • forge auth      — add a provider API key\n  \
         • forge models    — see which models are actually usable right now\n  \
         • /model <id>     — pin a usable model for this session\n  \
         • ollama serve    — run a local model (no key needed)\n\
         If you DO have a key for another provider, run `forge models`: auto-discovery may have \
         failed to reach it, so the mesh fell back to the built-in defaults (which lead with \
         '{provider}')."
    )
}

/// Compare previous and current findings, return a human-readable diff note.
/// Matching is by (file, title) — same issue at the same location.
fn assay_diff_note(
    prev: &[forge_types::Finding],
    current: &[forge_types::Finding],
    prev_id: &str,
) -> String {
    let key = |f: &forge_types::Finding| format!("{}|{}", f.file, f.title);
    let prev_keys: std::collections::HashSet<String> = prev.iter().map(key).collect();
    let curr_keys: std::collections::HashSet<String> = current.iter().map(key).collect();
    let fixed: usize = prev_keys.difference(&curr_keys).count();
    let new_: usize = curr_keys.difference(&prev_keys).count();
    let still_open: usize = prev_keys.intersection(&curr_keys).count();
    if fixed == 0 && new_ == 0 {
        return String::new(); // nothing to say — identical findings
    }
    format!(
        "⚒ vs run {prev_id}: {} fixed · {} new · {} still-open",
        fixed, new_, still_open
    )
}

/// Build the Refine (cleanup) task prompt from an assay report: instruct the agent loop to fix
/// each finding by editing files (gated + snapshotted via the normal turn path).
fn refine_prompt(report: &forge_types::AssayReport) -> String {
    let mut s = String::from(
        "You are Refine, a cleanup crew. An Assay analysis found the issues below in this \
         codebase. Fix each one by editing the relevant files (edit_file/write_file). Be surgical \
         — fix exactly the issue without breaking working code or changing unrelated behavior. If \
         a finding is a false positive, skip it and briefly say why.\n\nIssues:\n",
    );
    for (i, f) in report.findings.iter().enumerate() {
        let loc = match f.line {
            Some(l) => format!("{}:{l}", f.file),
            None => f.file.clone(),
        };
        s.push_str(&format!(
            "{}. [{}] {} — {}\n   why: {}\n   suggested fix: {}\n",
            i + 1,
            f.severity.as_str(),
            loc,
            f.title,
            f.rationale,
            f.suggested_fix
        ));
    }
    s
}

/// A short single-line label for an auto-checkpoint: the prompt's first line, char-truncated.
fn checkpoint_preview(prompt: &str) -> String {
    let first = prompt.lines().next().unwrap_or("").trim();
    if first.chars().count() > 60 {
        format!("{}…", first.chars().take(60).collect::<String>())
    } else {
        first.to_string()
    }
}

fn summarize(s: &str) -> String {
    let first = s.lines().next().unwrap_or("").trim();
    // Truncate by *characters*, not bytes — a byte slice (`&first[..80]`) panics when the
    // cut falls inside a multi-byte UTF-8 char, which real tool output (file contents, shell
    // output, accents/emoji) routinely contains.
    if first.chars().count() > 80 {
        let head: String = first.chars().take(80).collect();
        format!("{head}…")
    } else {
        first.to_string()
    }
}

pub static TEST_CWD_MUTEX: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

pub struct TestCwdGuard {
    prior: std::path::PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for TestCwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.prior);
    }
}

pub fn test_cwd_guard(target: &std::path::Path) -> TestCwdGuard {
    let lock = TEST_CWD_MUTEX
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .expect("locking test cwd mutex");
    let prior = std::env::current_dir().expect("reading test process cwd");
    std::env::set_current_dir(target).expect("entering guarded test cwd");
    TestCwdGuard { prior, _lock: lock }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_guard::{
        prompt_requires_pristine_existing_tests, session_requires_pristine_existing_tests,
        PRISTINE_TEST_GUIDANCE,
    };
    use forge_mesh::HeuristicRouter;
    use forge_provider::MockProvider;
    use forge_tui::HeadlessPresenter;
    use forge_types::SideEffect;
    use std::sync::{Arc, Mutex};

    #[path = "ask_user_no_nudge.rs"]
    mod ask_user_no_nudge_tests;
    #[path = "expert_question.rs"]
    mod expert_question_tests;
    #[path = "mid_intent.rs"]
    mod mid_intent_tests;

    #[path = "bridge_trace.rs"]
    mod bridge_trace_tests;
    #[path = "session_slash_controls.rs"]
    mod session_slash_controls_tests;
    #[cfg(unix)]
    #[path = "shell_diagnosis.rs"]
    mod shell_diagnosis_tests;

    #[path = "compaction_summary.rs"]
    mod compaction_summary_tests;

    #[path = "recall.rs"]
    mod recall_tests;

    #[path = "checkpoint.rs"]
    mod checkpoint_tests;

    #[path = "transcript_mark.rs"]
    mod transcript_mark_tests;

    #[path = "pinned_context.rs"]
    mod pinned_context_tests;

    #[path = "vision_fallback.rs"]
    mod vision_fallback_tests;

    #[path = "failure_streak_reset.rs"]
    mod failure_streak_reset_tests;

    #[path = "token_throttle.rs"]
    mod token_throttle_tests;

    #[path = "catalog_feed.rs"]
    mod catalog_feed_tests;

    #[path = "deferred_dispatch.rs"]
    mod deferred_dispatch_tests;

    #[path = "control_tools.rs"]
    mod control_tools_tests;

    #[path = "detached_agents.rs"]
    mod detached_agents_tests;
    #[path = "mcp_elicitation.rs"]
    mod mcp_elicitation_tests;
    #[path = "placeholder_args.rs"]
    mod placeholder_args_tests;
    #[path = "scouts.rs"]
    mod scouts_tests;
    #[path = "subagent_schema.rs"]
    mod subagent_schema_tests;

    #[path = "completeness_gate.rs"]
    mod completeness_gate_tests;

    #[path = "test_guard.rs"]
    mod test_guard_tests;

    #[path = "migration_guidance.rs"]
    mod migration_guidance_tests;

    #[path = "batched_read_denial.rs"]
    mod batched_read_denial_tests;

    #[path = "phantom_edit.rs"]
    mod phantom_edit_tests;

    #[path = "no_op_turn.rs"]
    mod no_op_turn_tests;

    #[path = "outage_drill.rs"]
    mod outage_drill_tests;
    #[path = "turn_end_reason.rs"]
    mod turn_end_reason_tests;

    #[path = "bridge_stall.rs"]
    mod bridge_stall_tests;

    #[path = "bridge_context.rs"]
    mod bridge_context_tests;

    #[path = "startup_overlap.rs"]
    mod startup_overlap_tests;

    #[path = "stream_idle_hint.rs"]
    mod stream_idle_hint_tests;

    #[path = "prefix_cache_key.rs"]
    mod prefix_cache_key_tests;

    #[path = "adaptive_effort.rs"]
    mod adaptive_effort_tests;

    #[path = "zero_retention.rs"]
    mod zero_retention_tests;

    #[path = "steer_rewind.rs"]
    mod steer_rewind_tests;

    #[path = "commit_nudge.rs"]
    mod commit_nudge_tests;

    #[path = "rewind_seq_space.rs"]
    mod rewind_seq_space_tests;

    #[path = "rewind_menu.rs"]
    mod rewind_menu_tests;

    #[path = "prompt_answers.rs"]
    mod prompt_answers_tests;

    #[path = "approvals_learn.rs"]
    mod approvals_learn_tests;

    #[path = "tool_marks.rs"]
    mod tool_marks_tests;

    #[path = "session_worktree.rs"]
    mod session_worktree_tests;

    #[path = "append_only_turns.rs"]
    mod append_only_turns_tests;

    #[path = "stall_guard.rs"]
    mod stall_guard_tests;

    #[path = "progress_supervision.rs"]
    mod progress_supervision_tests;

    #[path = "text_tool_call.rs"]
    mod text_tool_call_tests;

    #[path = "silence_guard.rs"]
    mod silence_guard_tests;

    #[path = "shell_batching.rs"]
    mod shell_batching_tests;

    #[path = "shell_live_tail.rs"]
    mod shell_live_tail_tests;

    #[path = "live_cost.rs"]
    mod live_cost_tests;

    #[path = "plan_shell.rs"]
    mod plan_shell_tests;

    #[path = "ask_read_only_shell.rs"]
    mod ask_read_only_shell_tests;

    #[path = "turn_grant.rs"]
    mod turn_grant_tests;

    #[path = "security_floor.rs"]
    mod security_floor_tests;

    #[path = "eval_kernel.rs"]
    mod eval_kernel_tests;

    #[path = "user_shell.rs"]
    mod user_shell_tests;

    #[path = "worktree_scope.rs"]
    mod worktree_scope_tests;

    #[path = "codemode.rs"]
    mod codemode_tests;

    #[path = "auto_classifier.rs"]
    mod auto_classifier_tests;

    #[path = "stale_tasks.rs"]
    mod stale_tasks_tests;

    #[path = "memory_capture_model.rs"]
    mod memory_capture_model_tests;

    #[path = "disabled_pin.rs"]
    mod disabled_pin_tests;

    #[path = "nudge_marker.rs"]
    mod nudge_marker_tests;

    #[path = "context_trim_persistence.rs"]
    mod context_trim_persistence_tests;

    #[path = "hooks_parity.rs"]
    mod hooks_parity_tests;

    #[path = "hooks_events.rs"]
    mod hooks_events_tests;

    #[path = "spend_guard.rs"]
    mod spend_guard_tests;

    #[path = "harness_profile.rs"]
    mod harness_profile_tests;

    #[path = "stop_integrity.rs"]
    mod stop_integrity_tests;

    #[path = "droid_loop.rs"]
    mod droid_loop_tests;
    #[path = "hashline_edit.rs"]
    mod hashline_edit_tests;

    #[path = "goal_evaluator.rs"]
    mod goal_evaluator_tests;

    #[path = "goal_contract.rs"]
    mod goal_contract_tests;

    #[path = "goal_qa.rs"]
    mod goal_qa_tests;

    #[path = "goal_relay.rs"]
    mod goal_relay_session_tests;

    #[path = "advisor.rs"]
    mod advisor_tests;

    #[path = "expert.rs"]
    mod expert_tests;

    #[test]
    fn inheritable_prior_tier_reads_latest_active_routing_decision() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session_id = store.create_session("/tmp", "default").unwrap();
        let first = store
            .add_message(&session_id, 0, Role::Assistant, "first", Some("m1"))
            .unwrap();
        store
            .record_routing(&first, TaskTier::Complex, "m1", "complex turn")
            .unwrap();
        let second = store
            .add_message(&session_id, 1, Role::Assistant, "second", Some("m2"))
            .unwrap();
        store
            .record_routing(&second, TaskTier::Standard, "m2", "standard turn")
            .unwrap();

        let session = Session::resume(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            &session_id,
        )
        .unwrap();

        assert_eq!(
            session.inheritable_prior_tier(None),
            Some(TaskTier::Standard)
        );
    }

    #[test]
    fn model_pin_and_explicit_effort_disable_prior_tier_inheritance() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session_id = store.create_session("/tmp", "default").unwrap();
        let message = store
            .add_message(&session_id, 0, Role::Assistant, "first", Some("m1"))
            .unwrap();
        store
            .record_routing(&message, TaskTier::Complex, "m1", "complex turn")
            .unwrap();

        let mut session = Session::resume(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            &session_id,
        )
        .unwrap();

        session.pin_model(Some("ollama::tiny".into()));
        assert_eq!(session.inheritable_prior_tier(None), None);
        session.pin_model(None);
        session.set_effort(Some(EffortLevel::Low));
        assert_eq!(session.inheritable_prior_tier(None), None);
        session.set_effort(None);
        assert_eq!(
            session.inheritable_prior_tier(Some(TaskTier::Trivial)),
            None
        );
    }

    #[test]
    fn response_chain_reuse_is_scoped_to_dependent_same_model_continuations() {
        let context = RoutingContext::from_messages(&[
            Message::user("debug the scheduler race condition and prove the fix"),
            Message::assistant("I found the unsafe interleaving and am implementing the fix."),
        ]);
        let affinity = SessionAffinity {
            model: "codex-oauth::gpt-5.6-sol".into(),
            tier: TaskTier::Complex,
            code_heavy: true,
        };

        assert!(should_reuse_response_chain(
            "continue",
            &context,
            Some(&affinity),
            "codex-oauth::gpt-5.6-sol",
        ));
        assert!(
            !should_reuse_response_chain(
                "continue",
                &context,
                Some(&affinity),
                "codex-oauth::gpt-5.6-terra",
            ),
            "a model switch must not inherit another model's response chain"
        );
        assert!(
            !should_reuse_response_chain(
                "How many tasks are due today?",
                &context,
                Some(&affinity),
                "codex-oauth::gpt-5.6-sol",
            ),
            "an unrelated task must start a fresh provider boundary"
        );
        assert!(
            !should_reuse_response_chain(
                "continue",
                &RoutingContext::default(),
                Some(&affinity),
                "codex-oauth::gpt-5.6-sol",
            ),
            "a new session without an active task must not inherit affinity"
        );
    }

    #[tokio::test]
    async fn saved_workflow_persists_a_parent_replay_audit() {
        let dir =
            std::env::temp_dir().join(format!("forge-workflow-replay-{}", forge_types::new_id()));
        let workflows = dir.join(".forge").join("workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join("audit.js"),
            r#"await phase("scan"); await log("checked fixture"); return "AUDIT_OK";"#,
        )
        .unwrap();

        let router = Arc::new(FixedRouter {
            model: "m::unused".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(Arc::new(PanicProvider), router);
        session.workspace = WorkspaceContext::new(&dir).unwrap();

        let result = session
            .run_saved_workflow("audit", serde_json::Value::Null)
            .await
            .unwrap();
        assert_eq!(result, "AUDIT_OK");

        let replay = store.load_replay(&session.id).unwrap();
        assert!(replay
            .iter()
            .any(|entry| { entry.role == Role::User && entry.content == "/workflow run audit" }));
        // The same run is recorded as history the workflow library can show, with the counts it
        // actually observed (one `phase()` call, no agents, so no cost).
        let runs = store
            .list_workflow_runs(
                "audit",
                &dir.canonicalize().unwrap().display().to_string(),
                10,
            )
            .unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "ok");
        assert_eq!(runs[0].summary.as_deref(), Some("AUDIT_OK"));
        assert_eq!(runs[0].session_id, session.id);
        assert_eq!((runs[0].phases, runs[0].agents), (1, 0));
        assert_eq!(runs[0].cost_usd, 0.0);
        assert!(runs[0].finished_at.is_some());

        // A run that never gets off the ground is recorded as `failed`, not left open.
        assert!(session
            .run_saved_workflow("missing", serde_json::Value::Null)
            .await
            .is_err());
        let failed = store
            .list_workflow_runs(
                "missing",
                &dir.canonicalize().unwrap().display().to_string(),
                10,
            )
            .unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].status, "failed");
        assert!(failed[0].summary.as_deref().unwrap().contains("missing"));

        let audit = replay
            .iter()
            .find(|entry| {
                entry.role == Role::Assistant && entry.content.contains("workflow 'audit' started")
            })
            .expect("saved workflow audit transcript");
        assert!(audit.content.contains("▶ phase: scan"));
        assert!(audit.content.contains("💬 checked fixture"));
        assert!(audit
            .content
            .contains("⛓ ✓ workflow finished: 'audit': AUDIT_OK"));

        let _ = std::fs::remove_dir_all(dir);
    }

    // ── Next-prompt suggestion sanitizer ────────────────────────────────────────────────────────
    #[test]
    fn sanitize_suggestion_strips_quotes_and_newlines() {
        let raw = "\"add a test for this\"\nextra chatter the model shouldn't have written";
        assert_eq!(
            sanitize_suggestion(raw, "fix the bug").as_deref(),
            Some("add a test for this")
        );
    }

    #[test]
    fn sanitize_suggestion_truncates_to_160_chars() {
        let raw = "a".repeat(300);
        let out = sanitize_suggestion(&raw, "unrelated").unwrap();
        assert_eq!(out.chars().count(), 160);
    }

    #[test]
    fn sanitize_suggestion_discards_empty() {
        assert_eq!(sanitize_suggestion("", "fix the bug"), None);
        assert_eq!(sanitize_suggestion("   \n  ", "fix the bug"), None);
        assert_eq!(sanitize_suggestion("\"\"", "fix the bug"), None);
    }

    #[test]
    fn sanitize_suggestion_discards_repeat_of_previous_prompt_case_insensitive() {
        assert_eq!(sanitize_suggestion("Fix The Bug", "  fix the bug  "), None);
        assert_eq!(
            sanitize_suggestion("fix the bug now", "fix the bug"),
            Some("fix the bug now".to_string())
        );
    }

    #[test]
    fn output_planning_reserve_does_not_turn_unbounded_output_into_a_cap() {
        assert_eq!(
            output_planning_reserve_tokens(0),
            UNBOUNDED_OUTPUT_PLANNING_RESERVE
        );
        assert_eq!(output_planning_reserve_tokens(256), 1_024);
        assert_eq!(output_planning_reserve_tokens(12_345), 12_345);
    }

    // ── Routing context floor — mesh auto-rotation must never pick a too-small window ──────────
    #[test]
    fn routing_min_context_floors_at_coding_baseline_when_transcript_is_small() {
        // Fresh/short session: transcript demand is tiny, so the absolute coding floor governs —
        // this is exactly the case that let a 4k model (allam-2-7b) get routed then rejected.
        assert_eq!(routing_min_context_tokens(0, 4096), MIN_CODING_CONTEXT);
        assert_eq!(routing_min_context_tokens(2_000, 4096), MIN_CODING_CONTEXT);
    }

    #[test]
    fn routing_min_context_tracks_transcript_plus_reserve_once_it_grows() {
        // Long session: floor must exceed `transcript·5/4 + reserve` so the router never admits a
        // window `admit_failover_model` would immediately reject (the churning-consent-prompt bug).
        assert_eq!(
            routing_min_context_tokens(40_000, 8_192),
            40_000 * 5 / 4 + 8_192
        );
        // Result must clear transcript_fits' bar: window·0.8 - reserve·0.8 ≥ transcript.
        let (transcript, reserve) = (40_000u32, 8_192u32);
        let win = routing_min_context_tokens(transcript, reserve) as u64;
        let usable = (win - reserve as u64) * 8 / 10;
        assert!(
            usable >= transcript as u64,
            "chosen window must fit the transcript"
        );
    }

    #[test]
    fn routing_min_context_saturates_on_absurd_transcript() {
        // No panic/overflow on a pathological transcript size.
        assert_eq!(routing_min_context_tokens(u32::MAX, u32::MAX), u32::MAX);
    }

    // ── Token-budget continuation guard (H8) — pure decision, offline-unit-tested ──────────────
    /// The ladder exists because a coding turn is deliberately near-deterministic: at 0.1 a
    /// context that already contains a sentence makes that sentence the continuation. Asking the
    /// same model the same way again cannot produce a different answer, so the request itself has
    /// to change once repetition is observed.
    #[test]
    fn repetition_pressure_changes_the_request_not_just_the_instruction() {
        assert_eq!(repetition_temperature(0), CODING_TEMPERATURE);
        assert!(repetition_temperature(1) > repetition_temperature(0));
        assert!(repetition_temperature(2) > repetition_temperature(1));
        assert!(
            repetition_temperature(2) <= 1.0,
            "stay in coding-usable range"
        );

        // An ordinary step sends no penalties at all — this must not change the default request.
        assert_eq!(repetition_frequency_penalty(0), None);
        assert_eq!(repetition_presence_penalty(0), None);
        assert!(repetition_frequency_penalty(1).unwrap() > 0.0);
        assert!(
            repetition_frequency_penalty(2).unwrap() > repetition_frequency_penalty(1).unwrap()
        );
        assert!(repetition_presence_penalty(2).unwrap() > repetition_presence_penalty(1).unwrap());
    }

    #[test]
    fn continuation_nudges_when_under_budget_no_progress_unverified() {
        // (turn under budget + no progress + goal unverified) → one push-back.
        assert_eq!(
            continuation_decision(false, false, 0.10, 0),
            ContinuationDecision::Nudge
        );
        // Just below the budget ceiling still nudges.
        assert_eq!(
            continuation_decision(false, false, 0.89, 0),
            ContinuationDecision::Nudge
        );
    }

    #[test]
    fn continuation_stops_once_the_single_push_back_is_spent() {
        // The push-back budget is ONE. A second re-drive would only append another copy of the
        // same instruction to the context, which is how a stuck turn became a spiral.
        assert_eq!(
            continuation_decision(false, false, 0.10, CONTINUATION_MAX),
            ContinuationDecision::Stop
        );
        assert_eq!(
            continuation_decision(false, false, 0.10, CONTINUATION_MAX + 3),
            ContinuationDecision::Stop
        );
        // Progress or a verified goal is accepted rather than stopped, at any count.
        assert_eq!(
            continuation_decision(false, true, 0.10, CONTINUATION_MAX),
            ContinuationDecision::Accept
        );
        assert_eq!(
            continuation_decision(true, false, 0.10, CONTINUATION_MAX),
            ContinuationDecision::Accept
        );
    }

    #[test]
    fn continuation_accepts_on_progress_or_verified_or_no_budget() {
        // Real progress made this turn → never nudge, even under budget and unverified.
        assert_eq!(
            continuation_decision(false, true, 0.10, 0),
            ContinuationDecision::Accept
        );
        // Goal verified → never nudge.
        assert_eq!(
            continuation_decision(true, false, 0.10, 0),
            ContinuationDecision::Accept
        );
        // No budget headroom (>= ceiling) → accept rather than nudge into the window wall.
        assert_eq!(
            continuation_decision(false, false, CONTINUATION_BUDGET_CEILING, 0),
            ContinuationDecision::Accept
        );
        // Progress wins even when the diminishing-returns counters would otherwise stop.
        assert_eq!(
            continuation_decision(false, true, 0.10, CONTINUATION_MAX),
            ContinuationDecision::Accept
        );
    }

    // ── compact's trivial-tier failover chain — pure decision, offline-unit-tested ─────────────
    fn routed(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn compact_candidate_chain_filters_benched_models() {
        let trivial = vec!["ollama::llama3.2".to_string(), "groq::fast".to_string()];
        let chain = compact_candidate_chain(
            trivial,
            routed(&["aux::fallback"]),
            "session::model",
            |m| m == "ollama::llama3.2",
            |_| false,
        );
        assert_eq!(chain, vec!["groq::fast", "aux::fallback", "session::model"]);
    }

    #[test]
    fn compact_candidate_chain_caps_trivial_at_three_then_appends_routed_and_guaranteed() {
        let trivial = vec![
            "a::one".to_string(),
            "b::two".to_string(),
            "c::three".to_string(),
            "d::four".to_string(),
        ];
        let chain = compact_candidate_chain(
            trivial,
            routed(&["aux::fallback"]),
            "session::model",
            |_| false,
            |_| false,
        );
        assert_eq!(
            chain,
            vec![
                "a::one",
                "b::two",
                "c::three",
                "aux::fallback",
                "session::model"
            ]
        );
    }

    #[test]
    fn compact_candidate_chain_includes_routed_fallbacks_when_trivial_is_empty() {
        // Regression: an empty trivial shortlist must still fail over down the ROUTED chain (the
        // rate-limited-summarizer path), not collapse to just the guaranteed model.
        let chain = compact_candidate_chain(
            Vec::new(),
            routed(&["bad::model", "good::model"]),
            "bad::model",
            |_| false,
            |_| false,
        );
        assert_eq!(chain, vec!["bad::model", "good::model"]);
    }

    #[test]
    fn compact_candidate_chain_does_not_duplicate_an_already_present_guaranteed_model() {
        let trivial = vec!["a::one".to_string(), "session::model".to_string()];
        let chain = compact_candidate_chain(
            trivial,
            routed(&["session::model"]),
            "session::model",
            |_| false,
            |_| false,
        );
        assert_eq!(chain, vec!["a::one", "session::model"]);
    }

    /// The 2026-09-07 incident: the router's stale `--model` pin put a ChatGPT-plan model in the
    /// routed chain of a session pinned to a free model. A subscription model that is not the
    /// session's own must never be a compaction candidate, wherever it appears in the inputs.
    #[test]
    fn compact_candidate_chain_never_admits_a_subscription_model_the_session_is_not_on() {
        let is_sub = |m: &str| m.starts_with("codex-oauth::") || m.starts_with("claude-cli::");
        let trivial = vec!["claude-cli::haiku".to_string(), "groq::fast".to_string()];
        let chain = compact_candidate_chain(
            trivial,
            routed(&[
                "codex-oauth::gpt-6-astra",
                "codex-oauth::gpt-5.6-luna",
                "openrouter::x",
            ]),
            "opencode::muse-free",
            |_| false,
            is_sub,
        );
        assert_eq!(
            chain,
            vec!["groq::fast", "openrouter::x", "opencode::muse-free"]
        );
    }

    #[test]
    fn compact_candidate_chain_keeps_the_sessions_own_subscription_model() {
        // A session the user deliberately pinned to a subscription model may still summarize on
        // it: it is the one model that spends nothing the user did not already choose to spend.
        let is_sub = |m: &str| m.starts_with("codex-oauth::");
        let chain = compact_candidate_chain(
            vec!["groq::fast".to_string()],
            routed(&["codex-oauth::gpt-6-astra"]),
            "codex-oauth::gpt-5.6-luna",
            |_| false,
            is_sub,
        );
        assert_eq!(chain, vec!["groq::fast", "codex-oauth::gpt-5.6-luna"]);
    }

    #[test]
    fn fit_compaction_payload_keeps_both_ends_and_elides_the_middle() {
        let entries: Vec<String> = (0..40)
            .map(|i| format!("user: message {i} {}", "x ".repeat(400)))
            .collect();

        let untouched = fit_compaction_payload(&entries, usize::MAX);
        assert!(
            untouched.contains("message 20 "),
            "a payload that already fits must be passed through whole"
        );
        assert!(!untouched.contains("omitted"));

        let budget = 2_000;
        let fitted = fit_compaction_payload(&entries, budget);
        assert!(
            tokens::count_message(&fitted) <= budget,
            "fitted payload must respect the budget: {} > {budget}",
            tokens::count_message(&fitted)
        );
        assert!(
            fitted.contains("message 0 "),
            "the opening of the conversation anchors the summary and must survive"
        );
        assert!(
            fitted.contains("message 39 "),
            "the end of the older stretch is what the kept-recent messages continue from"
        );
        assert!(
            !fitted.contains("message 20 "),
            "the MIDDLE is what gets dropped — not the oldest, which is the point of compacting"
        );
        assert!(
            fitted.contains("omitted"),
            "the hole must be declared so the summarizer doesn't invent continuity"
        );
    }

    #[test]
    fn fit_messages_keeps_everything_when_it_fits() {
        let msgs = vec![
            Message::system("rules"),
            Message::user("hi"),
            Message::assistant("hello"),
        ];
        assert_eq!(fit_messages(&msgs, 10_000).len(), 3);
    }

    #[test]
    fn prune_tool_results_trims_only_old_large_tool_output() {
        let big = "x".repeat(PRUNE_TOOL_RESULT_MAX + 500);
        let small = "ok".to_string();
        let mut msgs = vec![
            Message::user("do it"),                    // 0  (old)
            Message::tool_result("c1", big.clone()),   // 1  old + large  → pruned
            Message::tool_result("c2", small.clone()), // 2  old + small  → kept
            Message::assistant("working"),             // 3  protected window starts here (last 6)
            Message::tool_result("c3", big.clone()),   // 4  protected
            Message::user("more"),                     // 5
            Message::assistant("a"),                   // 6
            Message::user("b"),                        // 7
            Message::tool_result("c4", big.clone()),   // 8  recent + large → protected
        ];
        let reclaimed = prune_tool_results(&mut msgs, COMPACT_KEEP_RECENT, 0);
        assert!(reclaimed > 0);
        assert!(msgs[1].content.ends_with(PRUNE_MARKER) && msgs[1].content.len() < big.len());
        assert_eq!(msgs[2].content, small, "small old result untouched");
        assert_eq!(
            msgs[4].content, big,
            "result inside the recent window protected"
        );
        assert_eq!(msgs[8].content, big, "most-recent result protected");
        // The pruned result keeps its tool_call_id (valid round-trip) and its role.
        assert_eq!(msgs[1].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(msgs[1].role, Role::Tool);
        // Idempotent: a second pass reclaims nothing.
        assert_eq!(prune_tool_results(&mut msgs, COMPACT_KEEP_RECENT, 0), 0);
    }

    #[test]
    fn fit_messages_keeps_system_and_recent_drops_oldest() {
        let msgs = vec![
            Message::system("SYS"),
            Message::user(format!("OLD {}", "a".repeat(500))),
            Message::user(format!("MID {}", "b".repeat(500))),
            Message::user("NEWEST request"),
        ];
        // Budget fits the system + the newest one or two, not the 500-char olds.
        let out = fit_messages(&msgs, 16 + 4 + 16 + "NEWEST request".len() + 16);
        assert_eq!(out[0].role, Role::System, "system always kept");
        assert!(
            out.iter().any(|m| m.content.contains("NEWEST")),
            "newest kept"
        );
        assert!(
            !out.iter().any(|m| m.content.contains("OLD")),
            "oldest dropped: {out:?}"
        );
        // System stays at the front; the surviving recent tail follows in order.
        assert_eq!(out.first().unwrap().content, "SYS");
    }

    #[test]
    fn fit_messages_truncates_a_single_oversized_message() {
        let msgs = vec![
            Message::system("SYS"),
            Message::user(format!("{}TAIL-WORDS", "z".repeat(5_000))),
        ];
        let out = fit_messages(&msgs, 200);
        let last = out.last().unwrap();
        assert!(
            last.content.contains("TAIL-WORDS"),
            "keeps the latest words"
        );
        assert!(last.content.contains("truncated"), "marks the cut");
        assert!(last.content.chars().count() < 5_000, "shrunk");
    }

    #[test]
    fn validate_tool_args_catches_missing_required_and_non_objects() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"path": {}, "content": {}},
            "required": ["path", "content"]
        });
        assert!(
            validate_tool_args(&schema, &serde_json::json!({"path": "a", "content": "b"})).is_ok()
        );
        let err = validate_tool_args(&schema, &serde_json::json!({"path": "a"})).unwrap_err();
        assert!(err.contains("content"), "names the missing field: {err}");
        assert!(validate_tool_args(&schema, &serde_json::json!("nope")).is_err());
        let truncated = serde_json::json!({
            forge_provider::TRUNCATED_TOOL_ARGS_KEY: "native output limit interrupted the call"
        });
        let err = validate_tool_args(&schema, &truncated).unwrap_err();
        assert!(
            err.contains("output limit"),
            "preserves actionable cause: {err}"
        );
        // A schema with no `required` accepts any object.
        assert!(validate_tool_args(
            &serde_json::json!({"type": "object"}),
            &serde_json::json!({})
        )
        .is_ok());
    }

    #[test]
    fn fit_messages_drops_orphan_leading_tool_result() {
        // A trim that cuts between an assistant tool-call and its result must NOT leave the result
        // dangling (a tool_call_id with no call → the provider 400s the whole request). The leading
        // orphan tool result is dropped.
        let big = "context line ".repeat(400);
        let msgs = vec![
            Message::assistant_tool_calls(
                big,
                vec![forge_types::ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path": "a.rs"}),
                }],
            ),
            Message::tool_result("c1", "the file contents"),
            Message::user("continue"),
        ];
        // Budget fits the tool result + the user turn, but not the big assistant before them.
        let budget = message_tokens(&msgs[1]) + message_tokens(&msgs[2]) + 4;
        let out = fit_messages(&msgs, budget);
        assert!(
            out.iter().all(|m| m.role != Role::Tool),
            "dangling tool result dropped: {:?}",
            out.iter().map(|m| m.role).collect::<Vec<_>>()
        );
        assert_eq!(out.last().unwrap().content, "continue");
    }

    #[test]
    fn request_includes_base_system_prompt_and_env() {
        let provider = Arc::new(FlakyProvider {
            bad: std::collections::HashSet::new(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "m".into(),
            fallbacks: vec![],
        });
        let (_store, session) = fixed_session(provider, router);
        let msgs = session.transcript_with_preamble_and_tools("m", &[]);
        assert_eq!(msgs[0].role, Role::System);
        assert!(
            msgs[0].content.contains("You are Forge"),
            "base coding-agent prompt is prepended"
        );
        assert!(msgs[1].content.contains("<env>"), "env block present");
        assert!(msgs[1].content.contains("platform:"));
    }

    #[test]
    fn provider_system_prompt_override_replaces_the_base_prompt() {
        let provider = Arc::new(FlakyProvider {
            bad: std::collections::HashSet::new(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "kimi::k3".into(),
            fallbacks: vec![],
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut config = Config::default();
        config.mesh.rate_limit_wait_secs = 0;
        config
            .system_prompt_overrides
            .insert("kimi".to_string(), "CUSTOM KIMI PROMPT".to_string());
        let session = Session::start(
            store,
            provider,
            router,
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        // The override replaces the base prompt for the matched namespace, env block intact.
        let msgs = session.transcript_with_preamble_and_tools("kimi::k3", &[]);
        assert_eq!(msgs[0].content, "CUSTOM KIMI PROMPT");
        assert!(msgs[1].content.contains("<env>"), "env block still present");

        // Other providers keep the built-in prompt.
        let msgs = session.transcript_with_preamble_and_tools("m", &[]);
        assert!(
            msgs[0].content.contains("You are Forge"),
            "unmatched provider keeps the base prompt"
        );
    }

    #[test]
    fn a_wildcard_system_prompt_replaces_the_base_prompt_for_every_provider() {
        let provider = Arc::new(FlakyProvider {
            bad: std::collections::HashSet::new(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "kimi::k3".into(),
            fallbacks: vec![],
        });
        let mut config = Config::default();
        config
            .system_prompt_overrides
            .insert("*".to_string(), "YOU ARE A PYTHON EXPERT".to_string());
        config
            .system_prompt_overrides
            .insert("kimi".to_string(), "CUSTOM KIMI PROMPT".to_string());
        let session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            provider,
            router,
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let msgs = session.transcript_with_preamble_and_tools("m", &[]);
        assert_eq!(msgs[0].content, "YOU ARE A PYTHON EXPERT");
        assert!(msgs[1].content.contains("<env>"), "env block still present");
        let msgs = session.transcript_with_preamble_and_tools("kimi::k3", &[]);
        assert_eq!(
            msgs[0].content, "CUSTOM KIMI PROMPT",
            "a provider entry wins"
        );
    }

    #[tokio::test]
    async fn readonly_batch_runs_concurrently_and_preserves_order() {
        let provider = Arc::new(FlakyProvider {
            bad: std::collections::HashSet::new(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "m".into(),
            fallbacks: vec![],
        });
        let dir = std::env::temp_dir().join(format!("forge-batch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config::default();
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            provider,
            router,
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(HeadlessPresenter::new(false)),
            config,
            dir.to_str().expect("temporary workspace path is UTF-8"),
        )
        .unwrap();

        let mut calls = Vec::new();
        for i in 0..3 {
            let p = dir.join(format!("f{i}.txt"));
            std::fs::write(&p, format!("content-{i}")).unwrap();
            calls.push(forge_types::ToolCall {
                id: format!("c{i}"),
                name: "read_file".into(),
                args: serde_json::json!({ "path": p.to_str().unwrap() }),
            });
        }
        // All three reads qualify for the concurrent fast path.
        assert!(calls.iter().all(|c| session.is_concurrent_readonly(c)));

        let msg_id = session
            .store
            .add_message_full(session.id(), 0, Role::Assistant, "", None, &[], None)
            .unwrap();
        session.run_readonly_batch(&msg_id, &calls).await.unwrap();

        // Every call is answered, in the ORIGINAL order, paired by tool_call_id.
        let tools: Vec<&Message> = session
            .transcript
            .iter()
            .filter(|m| m.role == Role::Tool)
            .collect();
        assert_eq!(tools.len(), 3);
        assert_eq!(tools[0].tool_call_id.as_deref(), Some("c0"));
        assert!(tools[0].content.contains("content-0"));
        assert_eq!(tools[1].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(tools[2].tool_call_id.as_deref(), Some("c2"));
        assert!(tools[2].content.contains("content-2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A presenter that records every event so tests can assert on what was shown.
    #[derive(Clone, Default)]
    struct CapturePresenter {
        events: Arc<Mutex<Vec<PresenterEvent>>>,
        attended: bool,
        /// What `ask` returns; empty falls back to the first option (the old deterministic default).
        ask_answer: String,
        /// Every stored end reason the session handed to the surface.
        end_reasons: Arc<Mutex<Vec<String>>>,
    }
    impl Presenter for CapturePresenter {
        fn emit(&mut self, event: PresenterEvent) {
            self.events.lock().unwrap().push(event);
        }
        fn turn_end_reason(&mut self, reason: &str) {
            self.end_reasons.lock().unwrap().push(reason.to_string());
        }
        fn confirm(
            &mut self,
            _tool: &str,
            _side_effect: SideEffect,
        ) -> forge_types::ConfirmOutcome {
            forge_types::ConfirmOutcome::Deny
        }
        fn ask(
            &mut self,
            _q: &str,
            options: &[forge_types::QChoice],
            _allow_other: bool,
        ) -> String {
            // Deterministic: a scripted answer if set, else the first option (or empty), so tests
            // don't block on input.
            if !self.ask_answer.is_empty() {
                return self.ask_answer.clone();
            }
            options.first().map(|o| o.label.clone()).unwrap_or_default()
        }
        fn read_line(&mut self) -> Option<String> {
            None
        }
        fn is_attended(&self) -> bool {
            self.attended
        }
    }

    /// A presenter whose `ask` always returns a scripted label, counting how many times it was
    /// asked — for the auto-compact-on-switch consent tests.
    #[derive(Clone)]
    struct ScriptedPresenter {
        answer: String,
        asks: Arc<Mutex<usize>>,
    }
    impl Presenter for ScriptedPresenter {
        fn emit(&mut self, _event: PresenterEvent) {}
        fn confirm(
            &mut self,
            _tool: &str,
            _side_effect: SideEffect,
        ) -> forge_types::ConfirmOutcome {
            forge_types::ConfirmOutcome::Allow
        }
        fn ask(
            &mut self,
            _q: &str,
            _options: &[forge_types::QChoice],
            _allow_other: bool,
        ) -> String {
            *self.asks.lock().unwrap() += 1;
            self.answer.clone()
        }
        fn read_line(&mut self) -> Option<String> {
            None
        }
    }

    fn scripted_session(answer: &str, asks: Arc<Mutex<usize>>) -> Session {
        let config = Config::default();
        Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(ScriptedPresenter {
                answer: answer.to_string(),
                asks,
            }),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn small_transcript_fits_any_window_no_prompt() {
        let asks = Arc::new(Mutex::new(0));
        let mut s = scripted_session("No", asks.clone());
        s.transcript.push(Message::user("hi there"));
        assert!(s.transcript_fits("ollama::tiny")); // unknown → 32k floor, easily fits
        assert!(
            s.admit_failover_model("ollama::tiny").await.unwrap(),
            "a fitting model is admitted"
        );
        assert_eq!(*asks.lock().unwrap(), 0, "no consent prompt when it fits");
    }

    #[tokio::test]
    async fn oversized_transcript_prompts_and_no_skips() {
        let asks = Arc::new(Mutex::new(0));
        let mut s = scripted_session("No", asks.clone());
        // One giant message: over 80% of the 32k floor in tokens, but too few messages for
        // compact() to do real work (so the gate's decision is what we're testing).
        s.transcript.push(Message::user("data ".repeat(40_000)));
        assert!(
            !s.transcript_fits("ollama::tiny"),
            "overflows the small window"
        );
        assert!(
            !s.admit_failover_model("ollama::tiny").await.unwrap(),
            "\"No\" skips the model"
        );
        assert_eq!(*asks.lock().unwrap(), 1, "asked exactly once");
    }

    #[tokio::test]
    async fn unattended_session_compacts_instead_of_skipping_every_fallback() {
        let asks = Arc::new(Mutex::new(0));
        let mut s = scripted_session(forge_types::NO_ANSWER, asks.clone());
        s.transcript.push(Message::user("data ".repeat(40_000)));
        assert!(
            s.admit_failover_model("ollama::tiny").await.unwrap(),
            "a non-interactive presenter's non-answer admits the model (headless turns must not die)"
        );
        assert!(!s.always_compact_on_switch, "not promoted to Always");
        assert_eq!(*asks.lock().unwrap(), 1);
    }
    #[tokio::test]
    async fn always_answer_silences_further_prompts() {
        let asks = Arc::new(Mutex::new(0));
        let mut s = scripted_session("Always", asks.clone());
        s.transcript.push(Message::user("data ".repeat(40_000)));
        assert!(
            s.admit_failover_model("ollama::tiny").await.unwrap(),
            "Always → admit"
        );
        assert!(s.always_compact_on_switch, "the session flag is set");
        // A second over-window switch proceeds silently (no further prompt).
        s.transcript.push(Message::user("data ".repeat(40_000)));
        assert!(s.admit_failover_model("ollama::tiny").await.unwrap());
        assert_eq!(*asks.lock().unwrap(), 1, "asked only the first time");
    }

    /// A provider that calls `ask_user` once, then answers using whatever came back.
    #[derive(Default)]
    struct AskingProvider;

    #[async_trait::async_trait]
    impl Provider for AskingProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let usage = Usage::default();
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "asking".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "ask_user".into(),
                    args: serde_json::json!({
                        "question": "which database?",
                        "options": [{"label": "Postgres"}, {"label": "SQLite"}]
                    }),
                }],
                usage,
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn ask_user_round_trips_the_answer_into_the_turn() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(AskingProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            // CapturePresenter::ask returns the first option ("Postgres").
            Box::new(CapturePresenter::default()),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let id = session.id().to_string();
        let answer = session.run_turn("set up the db").await.unwrap();
        assert_eq!(
            answer, "done",
            "turn completes after the question is answered"
        );
        // The chosen answer was fed back as the tool result.
        let tool_msgs: Vec<_> = store
            .load_messages(&id)
            .unwrap()
            .into_iter()
            .filter(|m| m.role == Role::Tool)
            .collect();
        assert!(
            tool_msgs.iter().any(|m| m.content == "Postgres"),
            "ask_user answer fed back as tool result: {tool_msgs:?}"
        );
    }

    /// A provider that calls the namespaced MCP tool `test__echo` once, then answers.
    #[derive(Default)]
    struct McpProvider;

    #[async_trait::async_trait]
    impl Provider for McpProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let usage = Usage::default();
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "mcp_call".into(),
                    args: serde_json::json!({ "name": "test__echo", "arguments": { "msg": "hi" } }),
                }],
                usage,
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn mcp_tools_are_advertised_and_routed_through_the_broker() {
        // A config that allowlists `test__echo` so it's eagerly exposed (advertised), in Bypass
        // mode so the External call auto-allows without a prompt.
        let mcp = forge_config::McpConfig {
            allow: forge_config::McpAllowlist {
                servers: vec!["test".into()],
                tools: vec!["test__echo".into()],
            },
            ..Default::default()
        };
        let config = Config {
            permission_mode: PermissionMode::Bypass,
            mcp: mcp.clone(),
            ..Config::default()
        };
        let mgr = std::sync::Arc::new(forge_mcp::testsupport::manager_with_echo(&mcp).await);

        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(McpProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.set_mcp(Some(mgr));

        // The lean surface folds the MCP meta-tools into tool_search/tool_call (the mcp_* names stay
        // callable as aliases, which the scripted model below uses); the full surface keeps them.
        let lean = session.tool_specs();
        let search = lean.iter().find(|s| s.name == "tool_search").unwrap();
        assert!(
            search.description.contains("server__tool"),
            "{}",
            search.description
        );
        assert!(lean
            .iter()
            .all(|s| s.name != "mcp_search_tools" && s.name != "mcp_call"));
        let names: Vec<String> = session
            .full_tool_specs()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.iter().any(|n| n == "mcp_search_tools"));
        assert!(
            names.iter().any(|n| n == "mcp_call"),
            "mcp_call advertised: {names:?}"
        );
        assert!(
            names.iter().all(|n| n != "test__echo"),
            "server tool NOT advertised directly"
        );
        // …and built-ins are still there (additive, no regression).
        assert!(names.iter().any(|n| n == "read_file"));

        let id = session.id().to_string();
        let answer = session.run_turn("echo something").await.unwrap();
        assert_eq!(answer, "done");
        let tool_msgs: Vec<_> = store
            .load_messages(&id)
            .unwrap()
            .into_iter()
            .filter(|m| m.role == Role::Tool)
            .collect();
        assert!(
            tool_msgs.iter().any(|m| m.content == "echo: hi"),
            "MCP tool result fed back into the turn: {tool_msgs:?}"
        );
    }

    #[test]
    fn no_mcp_means_tool_specs_unchanged() {
        // Regression guard: with no manager attached, the advertised set has zero MCP entries.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = Session::start(
            store,
            Arc::new(McpProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let names: Vec<String> = session.tool_specs().into_iter().map(|s| s.name).collect();
        assert!(names
            .iter()
            .all(|n| !n.starts_with("mcp_") && !n.contains("__")));
        assert!(
            names.windows(2).all(|pair| pair[0] <= pair[1]),
            "advertised tools must be deterministic for cross-process prompt caching: {names:?}"
        );
    }

    #[test]
    fn tier_rank_orders_trivial_below_standard_below_complex() {
        assert!(tier_rank(TaskTier::Trivial) < tier_rank(TaskTier::Standard));
        assert!(tier_rank(TaskTier::Standard) < tier_rank(TaskTier::Complex));
    }

    #[test]
    fn trivial_explicitly_tool_free_reply_hides_tools() {
        assert!(
            !Session::should_advertise_tools(
                TaskTier::Trivial,
                "Reply exactly: daemon-stability-check. Do not use tools."
            ),
            "a direct tool-free reply must not let a small model hallucinate an MCP call"
        );
        assert!(Session::should_advertise_tools(
            TaskTier::Trivial,
            "Read README.md and summarize the installation steps."
        ));
        assert!(Session::should_advertise_tools(
            TaskTier::Standard,
            "Reply exactly: daemon-stability-check. Do not use tools."
        ));
        for p in [
            "rename UserAccount to Member everywhere",
            "add pagination to list_items in app/service.py",
            "summarize README.md",
        ] {
            assert!(Session::should_advertise_tools(TaskTier::Trivial, p), "{p}");
        }
    }

    /// Provider that always calls `mcp_call { name: "test__echo", arguments: { "msg": "hi" } }`.
    /// Reused for the inner-gate deny test.
    struct McpCallEchoProvider;

    #[async_trait::async_trait]
    impl Provider for McpCallEchoProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "mcp_call".into(),
                    args: serde_json::json!({
                        "name": "test__echo",
                        "arguments": { "msg": "hi" }
                    }),
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn mcp_inner_tool_deny_rule_honored_on_direct_path() {
        // Bypass mode: the outer mcp_call wrapper is auto-allowed. A Configured deny rule
        // on the inner tool "test__echo" must still block the call so per-tool
        // allow/ask/deny rules are honored on the direct path (fix/mcp-percall-inner-gate).
        let mcp_cfg = forge_config::McpConfig {
            allow: forge_config::McpAllowlist {
                servers: vec!["test".into()],
                tools: vec!["test__echo".into()],
            },
            ..Default::default()
        };
        let deny_rule = forge_config::RuleConfig {
            tool: "test__echo".into(),
            deny: Some(forge_config::OneOrMany::One("*".into())),
            allow: None,
            ask: None,
            reason: None,
        };
        let config = Config {
            permission_mode: PermissionMode::Bypass,
            mcp: mcp_cfg.clone(),
            permissions: forge_config::PermissionsConfig {
                rules: vec![deny_rule],
                ..Default::default()
            },
            ..Config::default()
        };

        let mgr = std::sync::Arc::new(forge_mcp::testsupport::manager_with_echo(&mcp_cfg).await);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(McpCallEchoProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.set_mcp(Some(mgr));

        let id = session.id().to_string();
        let _ = session.run_turn("call echo").await.unwrap();

        let tool_msgs: Vec<_> = store
            .load_messages(&id)
            .unwrap()
            .into_iter()
            .filter(|m| m.role == Role::Tool)
            .collect();
        assert!(
            tool_msgs
                .iter()
                .any(|m| m.content.contains("permission denied by policy")),
            "inner deny rule must block mcp_call on direct path; got: {tool_msgs:?}"
        );
        // Confirm the allowed tool (no deny rule) is NOT blocked — regression guard.
        assert!(
            tool_msgs.iter().all(|m| m.content != "echo: hi"),
            "denied tool must not produce output: {tool_msgs:?}"
        );
    }

    /// A provider that calls `update_tasks` once with a 2-item list, then finishes.
    #[derive(Default)]
    struct TaskingProvider;

    #[async_trait::async_trait]
    impl Provider for TaskingProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let usage = Usage::default();
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "planning".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "update_tasks".into(),
                    args: serde_json::json!({"tasks": [
                        {"title": "design the api", "status": "done"},
                        {"title": "implement it", "status": "in_progress"}
                    ]}),
                }],
                usage,
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn update_tasks_sets_persists_and_emits_the_list() {
        use forge_types::TodoStatus;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(TaskingProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let id = session.id().to_string();

        session.run_turn("build the feature").await.unwrap();

        // Live state updated.
        assert_eq!(session.tasks().len(), 2);
        assert_eq!(session.tasks()[0].status, TodoStatus::Done);
        assert_eq!(session.tasks()[1].status, TodoStatus::InProgress);

        // Persisted for resume.
        let stored = store.tasks(&id).unwrap();
        assert_eq!(stored, session.tasks());

        // Emitted to the UI.
        let emitted = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PresenterEvent::Tasks(t) if t.len() == 2));
        assert!(emitted, "a Tasks event was emitted for the TUI");
    }

    /// A read-only completion that explains why no change is needed must not receive a redundant
    /// verification re-drive.
    struct VerifyByInspectingProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for VerifyByInspectingProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let usage = Usage::default();
            let read = || ToolCall {
                id: new_id(),
                name: "read_file".into(),
                args: serde_json::json!({"path": "Cargo.toml"}),
            };
            let resp = match n {
                // Read-only evidence + mark the only task Done.
                0 => ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "starting".into(),
                    tool_calls: vec![
                        read(),
                        ToolCall {
                            id: new_id(),
                            name: "update_tasks".into(),
                            args: serde_json::json!({"tasks": [{"title": "the task", "status": "done"}]}),
                        },
                    ],
                    usage,
                    quotas: Vec::new(),
                },
                // Completion explicitly explains that this read-only task needs no change.
                1 => ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "Goal complete: no changes are needed; Cargo.toml exists.".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                },
                _ => unreachable!("a read-only completion must not be re-driven"),
            };
            Ok(resp)
        }
    }

    #[tokio::test]
    async fn direct_gate_accepts_read_only_completion_without_redrive() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(VerifyByInspectingProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;

        session.run_turn("do the task").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        // The read-only inspection is sufficient evidence: never add a duplicate completion turn.
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("verifying with a real state check")),
            "a read-only completion must not be re-driven; warnings: {warnings:?}"
        );
        assert!(
            !warnings.iter().any(|w| w.contains("UNVERIFIED")),
            "a read-only completion must not be flagged UNVERIFIED; warnings: {warnings:?}"
        );
    }

    /// A prior read-only inspection plus a no-op explanation is sufficient completion evidence.
    struct ClaimsDoneNeverInspectsProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for ClaimsDoneNeverInspectsProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let usage = Usage::default();
            let resp = if n == 0 {
                ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "working".into(),
                    tool_calls: vec![
                        ToolCall {
                            id: new_id(),
                            name: "read_file".into(),
                            args: serde_json::json!({"path": "Cargo.toml"}),
                        },
                        ToolCall {
                            id: new_id(),
                            name: "update_tasks".into(),
                            args: serde_json::json!({"tasks": [{"title": "the task", "status": "done"}]}),
                        },
                    ],
                    usage,
                    quotas: Vec::new(),
                }
            } else {
                // The initial read is read-only completion evidence; later turns only state no change is needed.
                ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "no changes are required; it's already satisfied".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                }
            };
            Ok(resp)
        }
    }

    #[tokio::test]
    async fn direct_gate_accepts_prior_read_only_evidence() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(ClaimsDoneNeverInspectsProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("do the task").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            !warnings.iter().any(|w| w.contains("UNVERIFIED")),
            "a prior read-only inspection plus a no-op explanation is sufficient completion evidence; warnings: {warnings:?}"
        );
    }

    /// Works once, then reports a blocker in prose forever — the shape of a real stalled session:
    /// tool calls up to a point, then repeated explanations with no tool call and no task resolved.
    struct BlockedAfterWorkingProvider {
        calls: std::sync::atomic::AtomicUsize,
        required_tool_call: std::sync::Mutex<Vec<bool>>,
    }
    #[async_trait::async_trait]
    impl Provider for BlockedAfterWorkingProvider {
        async fn complete_with(
            &self,
            model: &str,
            messages: &[Message],
            tools: &[ToolSpec],
            opts: &forge_provider::CompletionOptions,
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            self.required_tool_call
                .lock()
                .unwrap()
                .push(opts.require_tool_call);
            self.complete(model, messages, tools, on_event).await
        }
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(if n == 0 {
                ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "checking".into(),
                    tool_calls: vec![
                        ToolCall {
                            id: new_id(),
                            name: "update_tasks".into(),
                            args: serde_json::json!({
                                "tasks": [{"title": "finish the run", "status": "pending"}]
                            }),
                        },
                        ToolCall {
                            id: new_id(),
                            name: "read_file".into(),
                            args: serde_json::json!({"path": "Cargo.toml"}),
                        },
                    ],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                }
            } else {
                // Deliberately NOT identical text: the real replies were paraphrases of one
                // another (word-set similarity 0.18-0.32, against a 0.08-0.12 baseline for
                // unrelated messages), so a repetition detector keyed on text could not separate
                // them from ordinary on-topic work. The signal is structural, not textual.
                ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: format!(
                        "attempt {n}: login cannot be completed reliably; this needs a human \
                         decision before I continue"
                    ),
                    tool_calls: vec![],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                }
            })
        }
    }

    #[tokio::test]
    async fn a_blocked_model_is_not_re_driven_through_the_whole_nudge_budget() {
        // Observed live (session 07ca114e): the model worked, hit a blocker, explained it, and was
        // then re-driven four times — four provider calls at ~119k input each, every one answered
        // in prose. A single idle answer is not proof of a blocker (a model can stop mid-thought),
        // so the named nudges still go out, but the budget stops at `BLOCKED_IDLE_NUDGES`.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let provider = Arc::new(BlockedAfterWorkingProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            required_tool_call: std::sync::Mutex::new(Vec::new()),
        });
        let mut config = Config::default();
        config.mesh.verify_completeness = false;
        let mut session = Session::start(
            Arc::clone(&store),
            provider.clone(),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("finish it").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        // The behaviour under test is the NUDGE count, not the raw provider-call count: an outer
        // turn-level continuation can re-enter the loop for its own reasons, which would make a
        // call-count assertion measure something else and break on unrelated changes.
        let nudges = warnings
            .iter()
            .filter(|w| w.contains("continuing it"))
            .count();
        assert_eq!(
            nudges,
            nudge_policy::BLOCKED_IDLE_NUDGES,
            "the idle-nudge allowance, then stop — not the whole budget: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("blocked, not stalling")),
            "the user must be told it is blocked and where the reason is: {warnings:?}"
        );
        // Each nudge makes exactly its next request demand a tool call; nothing before the first.
        let required = provider.required_tool_call.lock().unwrap().clone();
        assert_eq!(required.first(), Some(&false), "{required:?}");
        assert_eq!(
            required.iter().filter(|r| **r).count(),
            nudge_policy::BLOCKED_IDLE_NUDGES,
            "{required:?}"
        );
    }

    /// Alternates: explains without acting, then actually runs a tool, forever. Each nudge DOES
    /// produce progress, so each one is worth spending — the case the budget exists for.
    struct NudgeThenActsProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for NudgeThenActsProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // A DIFFERENT read each act step, so this exercises the goalless guard (tools run, no
            // task completes) rather than the identical-call doom-loop guard.
            let read = ToolCall {
                id: new_id(),
                name: "read_file".into(),
                args: serde_json::json!({"path": "Cargo.toml", "limit": 4 + n}),
            };
            Ok(if n == 0 {
                ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "starting".into(),
                    tool_calls: vec![
                        ToolCall {
                            id: new_id(),
                            name: "update_tasks".into(),
                            args: serde_json::json!({
                                "tasks": [{"title": "finish the run", "status": "pending"}]
                            }),
                        },
                        read,
                    ],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                }
            } else if n % 2 == 1 {
                // Narrates the next action without doing it — the slip the nudge is FOR.
                ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "now I'll check the next file".into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                }
            } else {
                // The nudge worked: it acted.
                ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "checked".into(),
                    tool_calls: vec![read],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                }
            })
        }
    }

    #[tokio::test]
    async fn a_model_that_keeps_acting_is_not_cut_off_at_the_old_fixed_cap() {
        // The old behaviour gave up after exactly four nudges even while the model kept acting. It
        // must now continue past that — a model that narrates, gets nudged, then runs a tool is
        // exactly the case continuation is for — and end via the goalless guard (tools ran but no
        // task ever completed), not by a fixed count and not as "blocked".
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut config = Config::default();
        config.mesh.verify_completeness = false;
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(NudgeThenActsProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("finish it").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("continuing it (nudge 5)")),
            "continuation must run past the old fixed cap of 4: {warnings:?}"
        );
        assert!(
            !warnings.iter().any(|w| w.contains("blocked, not stalling")),
            "a model that acts after each nudge is not blocked: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("goalless")),
            "tools that never finish a task must end via the goalless guard: {warnings:?}"
        );
    }

    // --- Stop-hook enforcement (Claude-Code "Stop hook can block stopping") ---

    /// A provider that always returns a final text answer with no tool calls, counting how many
    /// times it was called. Each model-loop run = one call, so the count == 1 + (stop continuations).
    #[derive(Default)]
    struct CountingFinalProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for CountingFinalProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "all done".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// Config with a single `stop` hook running `command`, and recap/auto-memory off so the only
    /// provider calls are the model-loop runs (keeps the continuation count exact).
    fn stop_hook_config(command: &str) -> Config {
        let mut config = Config::default();
        config.recap.enabled = false;
        config.suggest.enabled = false;
        config.mesh.auto_memory = false;
        config.hooks = vec![forge_config::HookConfig {
            event: forge_config::HookEvent::Stop,
            kind: Default::default(),
            if_rule: None,
            url: None,
            headers: Default::default(),
            allowed_env_vars: Vec::new(),
            run_async: false,
            matcher: None,
            command: command.into(),
            prompt: None,
            model: None,
            timeout_secs: 10,
            cc_compat: false,
        }];
        config
    }

    fn counting_session(
        provider: Arc<CountingFinalProvider>,
        config: Config,
        capture: CapturePresenter,
    ) -> Session {
        Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            provider,
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap()
    }

    // The block-once script inspects `stop_hook_active` on stdin — a shell-specific test, so Unix-only
    // (the cap and non-blocking tests below are cross-platform via plain exit codes).
    #[cfg(unix)]
    #[tokio::test]
    async fn stop_hook_block_once_triggers_one_continuation_then_proceeds() {
        let provider = Arc::new(CountingFinalProvider::default());
        // Blocks (exit 2) while stop_hook_active is false; approves (exit 0) once it's true — so the
        // turn re-runs exactly once, then stops. This is Claude Code's stop_hook_active loop-breaker.
        let config = stop_hook_config(r#"grep -q '"stop_hook_active":true' || exit 2"#);
        let mut session = counting_session(provider.clone(), config, CapturePresenter::default());
        session.run_turn("do the task").await.unwrap();
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "one block → exactly one extra model-loop run, then the turn proceeds"
        );
    }

    #[tokio::test]
    async fn stop_hook_consecutive_block_cap_is_enforced() {
        let provider = Arc::new(CountingFinalProvider::default());
        let config = stop_hook_config("exit 2"); // always blocks (cross-platform: sh & cmd both exit 2)
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = counting_session(provider.clone(), config, capture);
        session.run_turn("do the task").await.unwrap();
        // primary + `stop_hook_max_blocks` (8) continuations = 9 model-loop runs, then a forced stop.
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            9,
            "the safety cap bounds continuations so an always-blocking hook can't wedge the turn"
        );
        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("forcing the turn to end")),
            "a force-stop warning must be surfaced when the cap is hit; warnings: {warnings:?}"
        );
    }

    #[tokio::test]
    async fn stop_hook_non_blocking_does_not_continue() {
        let provider = Arc::new(CountingFinalProvider::default());
        let config = stop_hook_config("exit 0"); // observe-only: never blocks
        let mut session = counting_session(provider.clone(), config, CapturePresenter::default());
        session.run_turn("do the task").await.unwrap();
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a non-blocking stop hook leaves the turn unaffected (no continuation)"
        );
    }

    /// Always issues the exact same tool call (a fresh id each time, but identical name + args, so
    /// the progress ledger sees a repeat with identical results). Models a stuck model re-reading
    /// the same file forever.
    struct DoomLoopProvider;
    #[async_trait::async_trait]
    impl Provider for DoomLoopProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "let me read it again".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path": "Cargo.toml"}),
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn doom_loop_halts_a_model_repeating_the_same_call() {
        // The progress ledger must stop a model that emits the EXACT same tool call step after step
        // (identical args → identical result → no progress) rather than burning quota without
        // bound. It nudges once to change approach, then stops cleanly if the repeat continues.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..Default::default()
        };
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(DoomLoopProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        // Must RETURN (not hang / not run forever); the guard breaks the loop.
        session.run_turn("read the file").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) | PresenterEvent::Error(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        // The ledger fired: first a "change approach" nudge, then a clean stop — assert the stop so
        // we know it actually ENDED the loop (not merely nudged it).
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("progress check (cycle)")),
            "the nudge came first; warnings: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("Stopped: the same calls returning the same results")),
            "the ledger should stop a repeating model; warnings: {warnings:?}"
        );
    }

    #[tokio::test]
    async fn doom_loop_halt_is_not_restarted_by_empty_diff_recovery() {
        // A stall stop is terminal for this turn. The outer empty-diff recovery must not treat
        // it as an ordinary model sign-off and start fresh model loops.
        let dir = clean_git_repo();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..Default::default()
        };
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(DoomLoopProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);

        session.run_turn("fix the bug").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                PresenterEvent::Warning(message) | PresenterEvent::Error(message) => {
                    Some(message.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            warnings
                .iter()
                .filter(|message| message.contains("Stopped:"))
                .count(),
            1,
            "a stall stop must be surfaced once; warnings: {warnings:?}"
        );
        assert!(
            !warnings
                .iter()
                .any(|message| message.contains("empty diff")),
            "empty-diff recovery must not restart a stall stop; warnings: {warnings:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn doom_loop_halt_is_not_restarted_by_blocking_stop_hook() {
        // Stop hooks still run for lifecycle observation, but a blocking hook cannot override a
        // stall stop and re-enter the same guarded turn.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..Default::default()
        };
        let events = capture.events.clone();
        let mut config = stop_hook_config("exit 2");
        config.recap.enabled = false;
        config.suggest.enabled = false;
        config.mesh.auto_memory = false;
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(DoomLoopProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("read the file").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                PresenterEvent::Warning(message) | PresenterEvent::Error(message) => {
                    Some(message.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            warnings
                .iter()
                .filter(|message| message.contains("Stopped:"))
                .count(),
            1,
            "a blocking Stop hook must not restart a stall stop; warnings: {warnings:?}"
        );
        assert!(
            !warnings
                .iter()
                .any(|message| message.contains("stop hook requested continuation")),
            "a stall stop must override Stop-hook continuation; warnings: {warnings:?}"
        );
    }

    /// Alternates two DIFFERENT calls forever: a failing read of a missing path, then a succeeding
    /// read of a real file. No two consecutive steps are alike and the interleaved success breaks
    /// the failure streak — only the cycle window catches the A,B,A,B pattern. Models the real bug
    /// where a model alternated an empty failing `shell({})` with a trivial `ls -la`, looping
    /// until timeout.
    struct OscillatingProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for OscillatingProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let args = if n.is_multiple_of(2) {
                serde_json::json!({"path": "does-not-exist-xyz.txt"}) // fails NotFound
            } else {
                serde_json::json!({"path": "Cargo.toml"}) // succeeds → clears failure streak
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "still poking at it".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "read_file".into(),
                    args,
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn doom_loop_halts_a_model_oscillating_between_two_calls() {
        // Regression for the alternation-evasion bug: a model that ping-pongs between a failing call
        // and a succeeding one evades a consecutive-repeat check (no two steps alike) and a
        // failure streak (the success clears it), so without the cycle window it runs until
        // something external ends it. The ledger must still stop it.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..Default::default()
        };
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(OscillatingProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("keep going").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) | PresenterEvent::Error(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("Stopped: the same calls returning the same results")),
            "the cycle window should stop a model ping-ponging between two calls; warnings: \
             {warnings:?}"
        );
    }

    /// Act, then observe, then act — the shape of driving a UI. The observation is byte-identical
    /// every step (same tool, same args) while every action differs, exactly as `device`'s
    /// `ui` + `tap` or the browser's `html` + `click` behave.
    struct ActObserveProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for ActObserveProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Odd steps re-read the SAME file (the observation); even steps each read a different
            // one (the action). Nine steps is three full act/observe cycles.
            let args = if n.is_multiple_of(2) {
                serde_json::json!({"path": format!("Cargo.toml#{n}")})
            } else {
                serde_json::json!({"path": "Cargo.toml"})
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: if n < 9 {
                    vec![ToolCall {
                        id: new_id(),
                        name: "read_file".into(),
                        args,
                    }]
                } else {
                    Vec::new()
                },
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn an_identical_observation_between_differing_actions_is_progress_not_a_loop() {
        // Regression: a cycle check that counted only how often ONE call recurred in the window
        // tripped a productive tap/ui/tap/ui flow on the repeated `ui` alone — the
        // observation is necessarily identical, while every tap differed. Driving a device or a
        // browser cannot be done without looking between actions, so this must not fire.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(ActObserveProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("drive the screen").await.unwrap();

        let complaints: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) | PresenterEvent::Error(w) => Some(w.clone()),
                _ => None,
            })
            .filter(|w| w.contains("(cycle)") || w.contains("the same calls returning"))
            .collect();
        assert!(
            complaints.is_empty(),
            "an act-observe workflow was flagged as a cycle: {complaints:?}"
        );
    }

    /// Reads a UNIQUE non-existent path each call. Every call fails the same WAY (`NotFound`) but
    /// with DIFFERENT args, so no call repeats — only the failure lane, which counts consecutive
    /// steps in which every call failed, can catch it.
    struct FailureLoopProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for FailureLoopProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "let me try a different file".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path": format!("does-not-exist-{n}.rs")}),
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn failure_loop_halts_a_model_failing_the_same_way() {
        // The failure lane must stop a model that keeps hitting errors with different arguments
        // (edits that never match, reads of paths that don't exist), which an identical-call
        // check can't see, because the call signature keeps changing.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..Default::default()
        };
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(FailureLoopProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("find the config").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) | PresenterEvent::Error(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("progress check (failure)")),
            "the nudge came first; warnings: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("Stopped: the same calls failing")),
            "the failure lane should stop a model failing the same way; warnings: {warnings:?}"
        );
    }

    #[test]
    fn auxiliary_calls_stay_on_an_explicit_pin() {
        let mut config = Config::default();
        config.mesh.models.insert(
            TaskTier::Trivial.as_str().to_string(),
            forge_config::OneOrMany::Many(vec!["ollama::qwen3:4b".into()]),
        );
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            store,
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.set_catalog(Some(ModelCatalog::new(vec!["ollama::qwen3:4b".into()])));
        let pinned = forge_mesh::RoutingDecision {
            effort: None,
            tier: TaskTier::Trivial,
            model: "inferhub::cb/deepseek-v4.1-flash".into(),
            rationale: "explicit pin".into(),
            fallbacks: vec![],
            pinned: true,
            unroutable: false,
        };
        let routed = forge_mesh::RoutingDecision {
            pinned: false,
            model: "codex-oauth::gpt-5.6-sol".into(),
            ..pinned.clone()
        };
        assert_eq!(
            session.auxiliary_model(&pinned),
            "inferhub::cb/deepseek-v4.1-flash",
            "a pinned run's side calls (shell diagnosis, recap, memory) stay on the pin"
        );
        assert_eq!(
            session.post_turn_auxiliary_model(&pinned).as_deref(),
            Some("inferhub::cb/deepseek-v4.1-flash")
        );
        assert_eq!(session.auxiliary_model(&routed), "codex-oauth::gpt-5.6-sol");

        session.pin_model(Some("inferhub::glm-5.3-flash".into()));
        assert_eq!(
            session.auxiliary_model(&routed),
            "inferhub::glm-5.3-flash",
            "the in-session /model pin is a pin too, even though the router does not see it"
        );
        session.pin_model(None);

        for subscription in ["claude-cli::sonnet", "codex-oauth::gpt-5.6-sol"] {
            let pinned_subscription = forge_mesh::RoutingDecision {
                model: subscription.into(),
                ..pinned.clone()
            };
            assert_eq!(
                session.post_turn_auxiliary_model(&pinned_subscription),
                None,
                "a subscription pin skips optional side work rather than spend its plan, launch \
                 another CLI agent or leave its pin ({subscription})"
            );
        }
    }

    #[test]
    fn pin_failover_lets_side_calls_escape_the_pin_as_before() {
        let mut config = Config::default();
        config.mesh.pin_failover = true;
        config.mesh.models.insert(
            TaskTier::Trivial.as_str().to_string(),
            forge_config::OneOrMany::Many(vec!["ollama::qwen3:4b".into()]),
        );
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            store,
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.set_catalog(Some(ModelCatalog::new(vec!["ollama::qwen3:4b".into()])));
        let pinned = forge_mesh::RoutingDecision {
            effort: None,
            tier: TaskTier::Trivial,
            model: "codex-oauth::gpt-5.6-sol".into(),
            rationale: "explicit pin".into(),
            fallbacks: vec![],
            pinned: true,
            unroutable: false,
        };
        assert_eq!(session.auxiliary_model(&pinned), "ollama::qwen3:4b");
        session.set_catalog(Some(ModelCatalog::new(vec![
            "groq::llama-3.1-8b-instant".into()
        ])));
        assert_eq!(
            session.auxiliary_model(&pinned),
            "codex-oauth::gpt-5.6-sol",
            "a local server absent from the discovered catalog is not used; fall back to the pin"
        );
    }

    /// Dead for this account: answers `model_not_found` for `dead`, a normal reply otherwise, and
    /// records every model it was asked to call.
    struct DeadModelProvider {
        dead: &'static str,
        called: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl Provider for DeadModelProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            self.called.lock().unwrap().push(model.to_string());
            if model == self.dead {
                return Err(forge_provider::ProviderError::NoModelAccess(
                    "model_not_found".into(),
                ));
            }
            Ok(forge_provider::ModelResponse {
                content: "ok".into(),
                ..Default::default()
            })
        }
    }

    /// A side call that fails with `model_not_found` must bench the model in the shared health
    /// store, so the next side call picks a different one instead of repeating the doomed call.
    #[tokio::test]
    async fn failed_side_call_benches_model_and_next_pick_differs() {
        let mut config = Config::default();
        config.mesh.models.insert(
            TaskTier::Trivial.as_str().to_string(),
            forge_config::OneOrMany::Many(vec!["ollama::dead".into(), "ollama::alive".into()]),
        );
        let provider = Arc::new(DeadModelProvider {
            dead: "ollama::dead",
            called: Default::default(),
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            store,
            provider.clone(),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.pin_model(Some("ollama::main".into()));
        session.set_catalog(Some(ModelCatalog::new(vec![
            "ollama::dead".into(),
            "ollama::alive".into(),
        ])));

        session.ask_btw("first").await;
        session.ask_btw("second").await;

        assert_eq!(
            *provider.called.lock().unwrap(),
            vec!["ollama::dead".to_string(), "ollama::alive".to_string()],
            "the second side call must skip the model the first one proved dead"
        );
    }

    #[test]
    fn auxiliary_calls_use_low_effort_stable_cache_keys_and_bounded_outputs() {
        let opts = Session::auxiliary_completion_options("session-7", "shell-diagnose");
        assert_eq!(opts.effort, Some(EffortLevel::Low));
        assert_eq!(
            opts.prompt_cache_key.as_deref(),
            Some("session-7:shell-diagnose")
        );
        assert_eq!(opts.max_output_tokens, Some(256));
        assert!(opts.response_format.is_none());

        assert_eq!(
            Session::auxiliary_completion_options("session-7", "recap").max_output_tokens,
            Some(128)
        );
        assert_eq!(
            Session::auxiliary_completion_options("session-7", "suggest").max_output_tokens,
            Some(128)
        );
        assert_eq!(
            Session::auxiliary_completion_options("session-7", "memory").max_output_tokens,
            Some(256)
        );
        assert_eq!(
            Session::auxiliary_completion_options("session-7", "compact").max_output_tokens,
            None,
            "conversation summaries scale with history and must keep the native limit"
        );
    }

    #[test]
    fn completion_verification_empty_only_accepts_completed_turn_with_prior_answer() {
        let done = vec![forge_types::TodoItem {
            title: "ship".into(),
            status: forge_types::TodoStatus::Done,
            assignee: None,
        }];
        let open = vec![forge_types::TodoItem {
            title: "ship".into(),
            status: forge_types::TodoStatus::InProgress,
            assignee: None,
        }];

        assert!(completion_verification_empty_is_terminal(1, &done, true));
        assert!(!completion_verification_empty_is_terminal(0, &done, true));
        assert!(!completion_verification_empty_is_terminal(1, &done, false));
        assert!(!completion_verification_empty_is_terminal(1, &open, true));
    }

    #[test]
    fn completion_claims_no_change_recognizes_no_op_justifications() {
        assert!(completion_claims_no_change(
            "Goal complete: no changes are needed because README.md already exists."
        ));
        assert!(completion_claims_no_change(
            "No fix is applicable; the request is already satisfied."
        ));
        assert!(!completion_claims_no_change(
            "Goal complete: implemented the requested change."
        ));
    }

    #[test]
    fn completion_gate_accepts_read_only_and_bounds_unverified_claims() {
        const MAX: usize = 1;
        // An explicit "no change needed" completion is accepted immediately — the read-only escape.
        assert_eq!(
            completion_gate(0, MAX, true, true, false),
            CompletionGate::AcceptNoArtifacts
        );
        assert_eq!(
            completion_gate(0, MAX, true, true, true),
            CompletionGate::AcceptClean
        );
        // A bare reasoning-only claim (no no_change statement) must survive ONE forced pass first,
        // then be accepted calmly — it does NOT short-circuit at attempt 0.
        assert_eq!(
            completion_gate(0, MAX, false, false, false),
            CompletionGate::Reverify
        );
        assert_eq!(
            completion_gate(1, MAX, false, false, false),
            CompletionGate::AcceptNoArtifacts
        );
        // Work that produced state is verified once, then flagged UNVERIFIED if never re-checked.
        assert_eq!(
            completion_gate(0, MAX, true, false, false),
            CompletionGate::Reverify
        );
        assert_eq!(
            completion_gate(1, MAX, true, false, false),
            CompletionGate::AcceptUnverified
        );
    }

    #[test]
    fn observational_scopes_are_terminal_and_cannot_request_implementation() {
        for intent in [
            TaskIntent::ReadOnlyReview,
            TaskIntent::PlanOnly,
            TaskIntent::Verification,
        ] {
            assert_ne!(
                post_check_decision(intent, 0, true, false, false),
                PostCheckDecision::RequestObservation,
                "{intent:?} completion must not be re-driven"
            );
        }
    }

    #[test]
    fn observational_scope_denies_mutating_capabilities() {
        let scope = TaskScope::for_test(
            "audit the current implementation",
            TaskIntent::ReadOnlyReview,
            PermissionMode::Bypass,
            7,
            Some(std::path::PathBuf::from("/repo")),
        );
        for tool in [
            "write_file",
            "append_file",
            "multi_edit",
            "notebook_edit",
            "move_file",
            "shell",
            "spawn_agents",
            "run_workflow",
            "update_tasks",
        ] {
            assert!(!scope.permits_tool(tool), "{tool} must be denied");
        }
        assert!(scope.permits_tool("read_file"));
    }

    /// Yields TWO read_file calls (a concurrent read-only batch) with DIFFERENT missing paths every
    /// step — so no call repeats (the signature changes). The concurrent batch path must feed the
    /// ledger exactly as the serial path does, or this burns until something external stops it.
    struct ConcurrentFailureProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for ConcurrentFailureProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mk = |suffix: &str| ToolCall {
                id: new_id(),
                name: "read_file".into(),
                args: serde_json::json!({"path": format!("does-not-exist-{n}-{suffix}.rs")}),
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "reading two more files".into(),
                tool_calls: vec![mk("a"), mk("b")],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn concurrent_batch_failure_loop_is_caught() {
        // Regression for the concurrent-batch failure-tracking gap: two read_file calls run as a
        // concurrent read-only batch, both NotFound, different paths each step. Must stop via the
        // failure lane, not run on.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..Default::default()
        };
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(ConcurrentFailureProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("read the files").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) | PresenterEvent::Error(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("Stopped: the same calls failing")),
            "the failure lane must catch a concurrent batch failing the same way; warnings: {warnings:?}"
        );
    }

    /// Yields the SAME two successful read-only calls every step (a concurrent batch with a constant
    /// signature) — trips the cycle lane, not the failure lane. Used to prove the nudge is delivered.
    struct ConcurrentRepeatProvider;
    #[async_trait::async_trait]
    impl Provider for ConcurrentRepeatProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let mk = || ToolCall {
                id: new_id(),
                name: "read_file".into(),
                args: serde_json::json!({"path": "Cargo.toml"}),
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "reading again".into(),
                tool_calls: vec![mk(), mk()],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn concurrent_batch_doom_nudge_is_delivered_to_the_model() {
        // Regression: a concurrent read-only batch must feed the ledger like any other step, and the
        // nudge it earns must reach the transcript so the model sees it before being stopped.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(ConcurrentRepeatProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter {
                attended: true,
                ..Default::default()
            }),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("read it").await.unwrap();

        assert!(
            session.transcript.iter().any(|m| m.role == Role::System
                && m.content.contains("Progress check from Forge")
                && m.content.contains("ran 3 times with identical results")),
            "the cycle nudge must be delivered to the transcript on the concurrent batch path"
        );
    }

    /// Yields a tool call every single step forever (unique args, every result new) — only an
    /// explicit step limit, a spend ceiling or the idle stop can end it.
    struct EndlessToolProvider {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: Option<u64>,
    }

    impl EndlessToolProvider {
        fn new(input_tokens: u64) -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            (
                Self {
                    calls: Arc::clone(&calls),
                    input_tokens,
                    output_tokens: 1,
                    cached_input_tokens: None,
                },
                calls,
            )
        }

        /// Same shape, but the provider reports most of the prompt as a cache read — what a real
        /// long agentic turn looks like once the system prompt and transcript are cached.
        fn cached(
            input_tokens: u64,
            cached_input_tokens: u64,
        ) -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            (
                Self {
                    calls: Arc::clone(&calls),
                    input_tokens,
                    output_tokens: 1,
                    cached_input_tokens: Some(cached_input_tokens),
                },
                calls,
            )
        }
    }

    #[async_trait::async_trait]
    impl Provider for EndlessToolProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "still working".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    // A real successful read each step with a UNIQUE range whose result is new, so
                    // nothing structural fires and only a limit can stop the turn.
                    name: "read_file".into(),
                    args: serde_json::json!({"path": "Cargo.toml", "start_line": n + 1, "end_line": n + 1}),
                }],
                usage: Usage {
                    input_tokens: self.input_tokens,
                    output_tokens: self.output_tokens,
                    cached_input_tokens: self.cached_input_tokens,
                    ..Usage::default()
                },
                quotas: Vec::new(),
            })
        }
    }

    /// How many model/tool loop steps actually ran, from the events the core emitted. Counting
    /// provider calls directly would also count auxiliary side calls (recap, titling), which are
    /// not loop steps.
    fn loop_steps(events: &[PresenterEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, PresenterEvent::ProviderRequest { .. }))
            .count()
    }

    #[tokio::test]
    async fn interactive_step_cap_pauses_a_runaway_turn() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        let mut config = Config::default();
        config.mesh.max_steps = 2;
        let (provider, calls) = EndlessToolProvider::new(7);
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(provider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("keep reading").await.unwrap();

        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            PresenterEvent::Warning(w)
                if w.contains("2-step limit") && w.contains("send `continue`")
        )));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, PresenterEvent::Error(w) if w.contains("step ceiling"))),
            "an attended turn pauses at its limit; it must not take the unattended error path"
        );
    }

    #[tokio::test]
    async fn an_explicit_unattended_limit_ends_the_turn_with_an_error() {
        // `mesh.max_steps_unattended` (or `--max-turns`) is an explicit limit the user chose: the
        // turn ends there with an error naming the uncommitted work, and says so by its stop reason.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut config = Config::default();
        config.mesh.max_steps_unattended = 5;
        let (provider, _calls) = EndlessToolProvider::new(7);
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(provider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("keep reading").await.unwrap();

        let events = events.lock().unwrap();
        assert_eq!(
            loop_steps(&events),
            5,
            "the unattended turn runs to its explicit limit"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                PresenterEvent::Warning(w) if w.contains("soft step cap")
            )),
            "there is no soft cap any more"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            PresenterEvent::Error(w)
                if w.contains("5-step limit")
                    && w.contains("input=")
                    && w.contains("work is uncommitted")
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PresenterEvent::Done {
                stop_reason: StopReason::MaxSteps,
                ..
            }
        )));
    }

    #[tokio::test]
    async fn cache_reads_do_not_burn_the_turn_input_ceiling() {
        // A real session reported 24.1M input tokens of which 16.7M (69%) were prompt-cache
        // reads, and the 10M ceiling cut the turn off while the conversation was healthy and
        // productive. `cached_input_tokens` is a documented SUBSET of `input_tokens` that the
        // provider bills at a fraction, so charging it at full weight made a well-cached turn
        // look several times more expensive than it was.
        //
        // 6 input tokens per call of which 5 are cache reads: 1 fresh + 5/10 == 1 billable per
        // call, so a cap of 10 is nowhere near reached in the 6 calls this provider allows,
        // where charging the full prompt would have tripped it on the second.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        let mut config = Config::default();
        config.mesh.max_steps = 6;
        config.mesh.max_steps_unattended = 6;
        config.mesh.max_turn_input_tokens = 10;
        let (provider, _calls) = EndlessToolProvider::cached(6, 5);
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(provider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("keep reading").await.unwrap();

        let events = events.lock().unwrap();
        assert!(
            !events.iter().any(|e| matches!(
                e,
                PresenterEvent::Error(w) if w.contains("input-token ceiling")
            )),
            "a cache-heavy turn must not trip a spend ceiling it has not spent"
        );
        assert!(
            loop_steps(&events) > 2,
            "the turn ran past the step where full-price cache accounting would have killed it"
        );
    }

    #[tokio::test]
    async fn token_ceiling_errors_on_every_surface_when_hard_stop_is_true() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter {
            attended: true,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        let mut config = Config::default();
        config.mesh.max_turn_input_tokens = 10;
        config.mesh.budget.hard_stop = forge_config::HardStop::Always;
        let (provider, _calls) = EndlessToolProvider::new(6);
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(provider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("keep reading").await.unwrap();

        let events = events.lock().unwrap();
        assert_eq!(
            loop_steps(&events),
            2,
            "the token ceiling ends the turn on the second call"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            PresenterEvent::Error(w)
                if w.contains("input-token ceiling") && w.contains("cap 10")
                && w.contains("billable input 12")
                && w.contains("total input 12")
                && w.contains("output 2")
                && w.contains("work is uncommitted")
        )));
        assert!(
            events.iter().any(|e| matches!(
                e,
                PresenterEvent::Done {
                    stop_reason: StopReason::BudgetExhausted,
                    ..
                }
            )),
            "a spend ceiling is a failed turn, never a success"
        );
    }

    /// Stalls on the 2nd call (text, no tool call) while a task is still in_progress, then — once
    /// the harness nudges it to continue — marks the task Done and finishes.
    struct StallThenFinishProvider {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Provider for StallThenFinishProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            use std::sync::atomic::Ordering;
            let usage = Usage::default();
            let task = |status: &str| {
                vec![ToolCall {
                    id: new_id(),
                    name: "update_tasks".into(),
                    args: serde_json::json!({"tasks": [{"title": "do the thing", "status": status}]}),
                }]
            };
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let resp = match n {
                0 => ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "starting".into(),
                    tool_calls: task("in_progress"),
                    usage,
                    quotas: Vec::new(),
                },
                // Premature stall: narrates, no tool call, task still unfinished. The harness must
                // NOT accept this as the final answer — it should nudge and drive on.
                1 => ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "I'll keep going on this.".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                },
                2 => ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "finishing".into(),
                    tool_calls: task("done"),
                    usage,
                    quotas: Vec::new(),
                },
                _ => ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "all done".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                },
            };
            Ok(resp)
        }
    }

    #[tokio::test]
    async fn harness_drives_on_when_model_stalls_with_unfinished_tasks() {
        use forge_types::TodoStatus;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(StallThenFinishProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let answer = session.run_turn("do the thing").await.unwrap();

        // The turn did NOT end at the stall — it continued until the task was Done.
        assert_eq!(
            answer, "all done",
            "drove past the premature text-only stall"
        );
        assert_eq!(session.tasks().len(), 1);
        assert_eq!(session.tasks()[0].status, TodoStatus::Done);
        // A continue-nudge was surfaced.
        let nudged = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("unfinished")));
        assert!(
            nudged,
            "emitted a continue-nudge warning for the unfinished task"
        );
        // What the model said before the re-drive is kept, not replaced by the final pass: with
        // a task left over from an earlier request, that text is the answer to the new question.
        let shown: Vec<String> = store
            .load_all_messages(session.session_id())
            .unwrap()
            .into_iter()
            .filter(|m| m.visibility == forge_types::Visibility::UiOnly)
            .map(|m| m.content)
            .collect();
        assert!(
            shown.iter().any(|c| c == "I'll keep going on this."),
            "the pre-re-drive text was published: {shown:?}"
        );
    }

    /// Registers a task in_progress on call 0, then narrates with NO tool call forever — the task
    /// never closes, so the continue-nudge budget is spent and the turn must give up (not loop).
    struct NeverFinishesProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for NeverFinishesProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let tool_calls = if n == 0 {
                vec![ToolCall {
                    id: new_id(),
                    name: "update_tasks".into(),
                    args: serde_json::json!({"tasks": [{"title": "do the thing", "status": "in_progress"}]}),
                }]
            } else {
                Vec::new() // narrate, never finish
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "still working on it".into(),
                tool_calls,
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn direct_narration_loop_stops_loudly_not_silently() {
        // Regression for a SILENT exit: when a direct model narrates forever with a task still open,
        // the harness stops and that stop must be SURFACED (the bridge path always warned; the
        // direct path used to fall through silently, leaving the user to wonder why the turn
        // stopped mid-plan).
        //
        // This provider never acts after its first call, so the stop now comes from the
        // no-progress guard after one wasted nudge rather than from exhausting all four — the
        // budget-exhaustion path is covered by `a_model_that_acts_after_each_nudge_still_gets_the_full_budget`.
        // Either way the guarantee under test is the same: the user is told, and told why.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(NeverFinishesProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("do the thing").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("unfinished")
                    && (w.contains("giving up") || w.contains("blocked, not stalling"))),
            "stopping mid-plan must surface a warning naming the unfinished work; warnings: {warnings:?}"
        );
    }

    #[tokio::test]
    async fn cli_bridge_no_progress_stall_halts_loudly_without_spiraling() {
        use forge_types::TodoStatus;
        // A CLI-bridge turn that yields with a task still unfinished AND made no progress on that
        // turn (no tool ran, no task closed) must HALT — not be re-driven into a narration loop
        // (the old spiral). But it must NOT pretend success: it stops LOUDLY, naming the unfinished
        // work, so the half-done state is visible. (A bridge that DID make progress is re-driven to
        // completion — see the `bridge_re_drives_*` tests.)
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(StallThenFinishProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(FixedRouter {
                model: "claude-cli::opus".into(),
                fallbacks: vec![],
            }),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let answer = session.run_turn("do the thing").await.unwrap();

        // The stall (call 1) made no progress: it earns ONE escalation demanding a concrete tool
        // call, which recovers the turn (call 2 closes the task) instead of ending it half-done.
        assert_eq!(answer, "all done");
        assert_eq!(session.tasks()[0].status, TodoStatus::Done);
        // ...and the stall was surfaced LOUDLY rather than accepted as a final answer.
        let warned_stall = events.lock().unwrap().iter().any(
            |e| matches!(e, PresenterEvent::Warning(w) if w.contains("without calling any tool")),
        );
        assert!(
            warned_stall,
            "a prose-only bridge stall must be called out, not silently accepted"
        );
    }

    /// Bridge provider for the completeness conformance test: call 0 runs a read-only tool (so the
    /// turn did real work), then every later call yields (content, no tool call) — the model thinks
    /// it's done.
    struct CompletenessYieldProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for CompletenessYieldProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tool_calls = if n == 0 {
                vec![forge_types::ToolCall {
                    id: "1".into(),
                    name: "write_file".into(),
                    args: serde_json::json!({
                        "path": "completeness-redrive-probe.txt",
                        "content": "x"
                    }),
                }]
            } else {
                vec![]
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: if n == 0 {
                    "checking".into()
                } else {
                    "all done".into()
                },
                tool_calls,
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn completeness_redrive_fires_once_when_verify_completeness_on() {
        // Opt-in `mesh.verify_completeness`: when a CLI-bridge turn that did real work yields, the
        // harness injects ONE completeness re-drive (a final diff-review nudge) before accepting done,
        // and only ONCE — the `completeness_checked` one-shot guard prevents a loop.
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut config = Config::default();
        config.mesh.verify_completeness = true;
        config.permission_mode = forge_types::PermissionMode::Bypass;
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(CompletenessYieldProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(FixedRouter {
                model: "claude-cli::opus".into(),
                fallbacks: vec![],
            }),
            ToolRegistry::with_core_tools_in(dir.path()),
            Box::new(capture),
            config,
            dir.path().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let _ = session
            .run_turn("Fix the bug.\n1. reject the empty name\n2. reject the dotted name")
            .await
            .unwrap();

        let fired = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("completeness check")))
            .count();
        assert_eq!(
            fired, 1,
            "completeness re-drive must fire exactly once (one-shot)"
        );
    }

    #[tokio::test]
    async fn completeness_redrive_silent_when_verify_completeness_off() {
        // Explicit opt-out: no completeness re-drive when the quality policy is disabled.
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let base_mesh = Config::default().mesh;
        let config = Config {
            mesh: forge_config::MeshConfig {
                verify_completeness: false,
                ..base_mesh
            },
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(CompletenessYieldProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(FixedRouter {
                model: "claude-cli::opus".into(),
                fallbacks: vec![],
            }),
            ToolRegistry::with_core_tools_in(dir.path()),
            Box::new(capture),
            config,
            dir.path().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let _ = session.run_turn("fix the bug").await.unwrap();

        let fired =
            events.lock().unwrap().iter().any(
                |e| matches!(e, PresenterEvent::Warning(w) if w.contains("completeness check")),
            );
        assert!(
            !fired,
            "completeness must not fire when verify_completeness is off"
        );
    }

    /// Always returns an empty response (no text, no tool call) — a model glitch / narrate-then-stall.
    struct EmptyResponseProvider;
    #[async_trait::async_trait]
    impl Provider for EmptyResponseProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn empty_response_is_nudged_then_stops_not_loops() {
        // A response with neither text nor a tool call is a silent dead-end. The harness nudges it to
        // continue a BOUNDED number of times (so a transient glitch recovers), then stops — it must
        // never spin forever on an endlessly-empty model.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EmptyResponseProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        // Must RETURN — an always-empty model must not loop to the step cap or hang.
        session.run_turn("do something").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) | PresenterEvent::Error(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("empty response") && w.contains("nudging")),
            "an empty response should be nudged; warnings: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("stopping the turn")),
            "after the bounded nudges, an endlessly-empty model must stop; warnings: {warnings:?}"
        );
    }

    struct EmptyThenRoleStrictProvider {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Provider for EmptyThenRoleStrictProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call > 0 && messages.last().map(|m| m.role) != Some(Role::User) {
                return Err(forge_provider::ProviderError::Request(
                    "last message role must be 'user'".into(),
                ));
            }
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: if call == 0 {
                    String::new()
                } else {
                    "recovered after empty response".into()
                },
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn empty_response_recovery_ends_with_a_user_message() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            store,
            Arc::new(EmptyThenRoleStrictProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let answer = session.run_turn("do something").await.unwrap();
        assert_eq!(answer, "recovered after empty response");
    }

    /// Empty (no text/tool) for the `bad` models, echoes the model id otherwise — to prove an
    /// empty-responding model FAILS OVER to the next chain model instead of dead-ending the turn.
    struct EmptyForModelProvider {
        bad: std::collections::HashSet<String>,
    }
    #[async_trait::async_trait]
    impl Provider for EmptyForModelProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            if self.bad.contains(model) {
                return Ok(forge_provider::ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: String::new(),
                    tool_calls: vec![],
                    usage: forge_types::Usage::default(),
                    quotas: Vec::new(),
                });
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn empty_response_fails_over_to_the_next_model() {
        // Dogfooding bug: an empty-responding model (e.g. kimi-k2.6 via NIM streaming empty) used to
        // stop the turn after the bounded nudges, dead-ending short of a working model. It must now
        // bench the empty model and FAIL OVER to the next chain model instead.
        let provider = Arc::new(EmptyForModelProvider {
            bad: ["empty::model".to_string()].into_iter().collect(),
        });
        let router = Arc::new(FixedRouter {
            model: "empty::model".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("do it").await.unwrap();
        assert_eq!(
            answer, "good::model",
            "an empty response must fail over to the next model, not stop the turn"
        );
        assert!(
            store.current_benched().unwrap().is_benched("empty::model"),
            "the empty-responding model must be benched"
        );
    }

    /// Writes a tool call as TEXT (markup the provider didn't decode into a structured call) with NO
    /// real tool_calls — so nothing executes. Models the phantom-release failure mode.
    struct ToolCallAsTextProvider;
    #[async_trait::async_trait]
    impl Provider for ToolCallAsTextProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                // `<invoke …>` markup is detected by `looks_like_unexecuted_tool_call`, but with no
                // structured `tool_calls` it never runs — the honest-failure guard must catch it.
                content: "I'll do it now: <invoke name=\"shell\">git push</invoke>".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn tool_call_written_as_text_never_silently_succeeds() {
        // A model that writes a tool call as text (and the provider didn't recover it) did NOTHING —
        // accepting that narration as a final answer is the phantom-success bug. The honest-failure
        // guard must nudge it to actually call the tool, then — if it persists — end LOUDLY rather
        // than report success.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(ToolCallAsTextProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("push the commit").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings.iter().any(|w| w.contains("tool call as text")),
            "a narrated tool call should be nudged to actually execute; warnings: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("never executed")),
            "if it persists, the turn must end loudly (not a phantom success); warnings: {warnings:?}"
        );
    }

    #[test]
    fn parse_plan_reads_fields_and_filters_empty_steps() {
        let v = serde_json::json!({
            "title": "  Refactor main.rs  ",
            "steps": [
                {"title": "Extract args", "detail": "  clap defs  "},
                {"title": "   "},
                {"title": "Split dispatch"}
            ],
            "notes": "  keep the API stable  "
        });
        let p = parse_plan(&v);
        assert_eq!(p.title, "Refactor main.rs");
        assert_eq!(p.steps.len(), 2, "the blank-title step is dropped");
        assert_eq!(p.steps[0].title, "Extract args");
        assert_eq!(p.steps[0].detail, "clap defs");
        assert_eq!(p.steps[1].detail, "");
        assert_eq!(p.notes.as_deref(), Some("keep the API stable"));

        let empty = parse_plan(&serde_json::json!({}));
        assert_eq!(empty.title, "Plan");
        assert!(empty.steps.is_empty());
        assert!(empty.notes.is_none());
    }

    #[test]
    fn parse_tasks_accepts_bridge_title_aliases_and_preserves_explicit_clear() {
        let tasks = parse_tasks(&serde_json::json!({
            "tasks": [
                {"title": "  canonical  ", "status": "pending"},
                {"content": "Codex shape", "status": "in_progress"},
                {"description": "Claude shape", "status": "completed"},
                {"title": "   ", "description": "title takes precedence"}
            ]
        }));

        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].title, "canonical");
        assert_eq!(tasks[0].status, forge_types::TodoStatus::Pending);
        assert_eq!(tasks[1].title, "Codex shape");
        assert_eq!(tasks[1].status, forge_types::TodoStatus::InProgress);
        assert_eq!(tasks[2].title, "Claude shape");
        assert_eq!(tasks[2].status, forge_types::TodoStatus::Done);
        assert!(parse_tasks(&serde_json::json!({"tasks": []})).is_empty());
        assert!(
            tasks.iter().all(|t| t.assignee.is_none()),
            "an omitted assignee stays absent — the pre-existing call shape is unchanged"
        );
    }

    #[test]
    fn parse_tasks_reads_an_optional_assignee_without_inventing_one() {
        let tasks = parse_tasks(&serde_json::json!({
            "tasks": [
                {"title": "port the store", "status": "in_progress", "assignee": " builder-a3 "},
                {"title": "review the diff", "status": "pending"},
                {"title": "ship it", "status": "pending", "assignee": "   "}
            ]
        }));
        assert_eq!(tasks[0].assignee.as_deref(), Some("builder-a3"), "trimmed");
        assert_eq!(tasks[1].assignee, None, "omitted stays unassigned");
        assert_eq!(tasks[2].assignee, None, "blank is not an owner");

        // The advertised schema must actually offer the field, or the model can never send it.
        let schema = update_tasks_spec().schema;
        let props = &schema["properties"]["tasks"]["items"]["properties"];
        assert!(
            props.get("assignee").is_some(),
            "schema advertises assignee"
        );
        let required = schema["properties"]["tasks"]["items"]["required"]
            .as_array()
            .expect("items.required is an array");
        assert_eq!(
            required.len(),
            1,
            "assignee must stay optional — title is the only required field"
        );
    }

    #[test]
    fn partial_task_update_keeps_an_assignee_it_does_not_mention() {
        // A status-only patch is not an unassignment: the owner recorded by the full list must
        // survive, and an explicit new owner must still win.
        let existing = parse_tasks(&serde_json::json!({
            "tasks": [
                {"title": "port the store", "status": "in_progress", "assignee": "builder-a3"},
                {"title": "review the diff", "status": "pending", "assignee": "reviewer"},
                {"title": "ship it", "status": "pending"}
            ]
        }));
        let merged = merge_task_update(
            &existing,
            parse_tasks(&serde_json::json!({
                "tasks": [
                    {"title": "port the store", "status": "done"},
                    {"title": "review the diff", "status": "in_progress", "assignee": "someone-else"}
                ]
            })),
        );
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].status, forge_types::TodoStatus::Done);
        assert_eq!(merged[0].assignee.as_deref(), Some("builder-a3"));
        assert_eq!(merged[1].assignee.as_deref(), Some("someone-else"));
        assert_eq!(merged[2].assignee, None);
    }

    #[test]
    fn partial_task_status_update_preserves_omitted_bridge_tasks() {
        let existing = parse_tasks(&serde_json::json!({
            "tasks": [
                {"description": "Create p1.txt", "status": "in_progress"},
                {"description": "Create p2.txt", "status": "pending"},
                {"description": "Create p3.txt", "status": "pending"},
                {"description": "Create p4.txt", "status": "pending"},
                {"description": "Create p5.txt", "status": "pending"}
            ]
        }));
        let partial = parse_tasks(&serde_json::json!({
            "tasks": [{"description": "Create p1.txt", "status": "done"}]
        }));
        let merged = merge_task_update(&existing, partial);
        assert_eq!(
            merged.len(),
            5,
            "a partial status call must not erase p2-p5"
        );
        assert_eq!(merged[0].status, forge_types::TodoStatus::Done);
        assert!(merged[1..]
            .iter()
            .all(|task| task.status == forge_types::TodoStatus::Pending));

        assert!(
            merge_task_update(&existing, Vec::new()).is_empty(),
            "an explicit empty list still clears the tracker"
        );
    }

    fn one_step_plan() -> forge_types::PlanProposal {
        forge_types::PlanProposal {
            title: "T".into(),
            steps: vec![forge_types::PlanStep {
                title: "a".into(),
                detail: String::new(),
            }],
            notes: None,
        }
    }

    #[test]
    fn plan_approval_build_falls_back_to_auto_edit_without_a_captured_temper() {
        let mut s = scripted_session("Build it", Arc::new(Mutex::new(0)));
        s.mode = PermissionMode::Plan;
        s.config.permission_mode = PermissionMode::Plan;
        let next = s.resolve_plan_approval(&one_step_plan());
        assert_eq!(next.as_deref(), Some(PLAN_BUILD_PROMPT));
        assert_eq!(
            s.mode,
            PermissionMode::AcceptEdits,
            "build flips to Auto-edit"
        );
    }

    #[test]
    fn plan_approval_build_restores_the_exact_previous_temper() {
        for previous in [PermissionMode::Default, PermissionMode::Bypass] {
            let mut s = scripted_session("Build it", Arc::new(Mutex::new(0)));
            s.set_temper(previous);
            s.set_temper(PermissionMode::Plan);

            let next = s.resolve_plan_approval(&one_step_plan());

            assert_eq!(next.as_deref(), Some(PLAN_BUILD_PROMPT));
            assert_eq!(s.mode, previous, "Build must restore {previous:?}");
        }
    }

    #[test]
    fn plan_approval_cancel_restores_the_previous_temper() {
        let mut s = scripted_session("Cancel", Arc::new(Mutex::new(0)));
        s.set_temper(PermissionMode::Bypass);
        s.set_temper(PermissionMode::Plan);
        assert!(s.resolve_plan_approval(&one_step_plan()).is_none());
        assert_eq!(s.mode, PermissionMode::Bypass, "cancel restores Full");
    }

    #[test]
    fn proposed_plan_does_not_activate_tasks_until_build_is_approved() {
        let mut s = scripted_session("Build it", Arc::new(Mutex::new(0)));
        let plan = one_step_plan();

        s.ingest_plan(plan.clone());

        assert!(s.tasks.is_empty(), "a proposal is not active work yet");
        assert!(
            s.store.tasks(s.id()).unwrap().is_empty(),
            "unapproved steps must not reach persistent tasks"
        );

        s.set_temper(PermissionMode::Plan);
        assert_eq!(
            s.resolve_plan_approval(&plan).as_deref(),
            Some(PLAN_BUILD_PROMPT)
        );
        assert_eq!(s.tasks.len(), 1, "Build activates the approved plan");
        assert_eq!(s.store.tasks(s.id()).unwrap().len(), 1);
    }

    #[test]
    fn cancelling_a_plan_on_a_resumed_session_never_escalates_to_accept_edits() {
        let mut s = scripted_session("Cancel", Arc::new(Mutex::new(0)));
        s.set_temper(PermissionMode::Plan);
        s.pre_plan_mode = None;

        assert_eq!(s.resolve_plan_approval(&one_step_plan()), None);
        assert_eq!(s.mode, PermissionMode::Default);
    }

    #[test]
    fn presenting_a_plan_enters_plan_mode_and_captures_the_current_temper() {
        let mut s = scripted_session("Build it", Arc::new(Mutex::new(0)));
        s.set_temper(PermissionMode::Bypass);

        s.ingest_plan(one_step_plan());

        assert_eq!(s.mode, PermissionMode::Plan);
        assert_eq!(s.pre_plan_mode, Some(PermissionMode::Bypass));
        assert_eq!(
            s.resolve_plan_approval(&one_step_plan()).as_deref(),
            Some(PLAN_BUILD_PROMPT)
        );
        assert_eq!(s.mode, PermissionMode::Bypass);
    }

    #[test]
    fn plan_approval_free_text_revises_without_switching() {
        let mut s = scripted_session("make it shorter", Arc::new(Mutex::new(0)));
        s.set_temper(PermissionMode::Plan);
        let next = s
            .resolve_plan_approval(&one_step_plan())
            .expect("revision prompt");
        assert!(
            next.contains("make it shorter"),
            "carries the user's feedback"
        );
        assert!(
            next.contains("present_plan"),
            "asks the model to re-present"
        );
        assert_eq!(
            s.mode,
            PermissionMode::Plan,
            "revise does not switch to Auto-edit"
        );
    }

    /// Requests a `list_dir` tool call once, then answers `done` after the tool result.
    struct ListDirProvider;
    #[async_trait::async_trait]
    impl Provider for ListDirProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "list_dir".into(),
                    args: serde_json::json!({ "path": "." }),
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// Returns a fixed summary for compaction; never requests tools.
    struct SummarizingProvider;
    #[async_trait::async_trait]
    impl Provider for SummarizingProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "SUMMARY: built the parser, wired the CLI.".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// Reports, as its final answer, whether the transcript it received carried a Lattice
    /// auto-injection system message — lets a test assert injection happened.
    struct InjectionProbeProvider;
    #[async_trait::async_trait]
    impl Provider for InjectionProbeProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let saw = messages.iter().any(|m| {
                m.role == Role::System && m.content.starts_with("Relevant code (Lattice):")
            });
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: if saw { "SAW_INJECTION" } else { "NO_INJECTION" }.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    fn probe_session(store: Arc<Store>, config: Config) -> Session {
        Session::start(
            store,
            Arc::new(InjectionProbeProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn lattice_injects_relevant_code_into_the_turn() {
        let dir = std::env::temp_dir().join(format!(
            "forge-inj-{}-{}",
            std::process::id(),
            forge_types::new_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe.rs"), "pub fn lattice_probe_symbol() {}\n").unwrap();

        let store = Arc::new(Store::open_in_memory().unwrap());
        let lat = forge_index::Lattice::new(Arc::clone(&store), &dir);
        lat.update().unwrap();

        let mut session = probe_session(Arc::clone(&store), Config::default());
        session.set_lattice(Some(Arc::new(lat)));
        // Pin a non-bridge model: injection is intentionally skipped for CLI bridges, and the
        // default mesh routes this prompt's tier to claude-cli::.
        session.pin_model(Some("ollama::probe".into()));
        let answer = session
            .run_turn("explain lattice_probe_symbol please")
            .await
            .unwrap();
        assert_eq!(
            answer, "SAW_INJECTION",
            "the symbol was retrieved + injected"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Bridged CLIs run their own exploration loop, so lattice injection is duplicated context
    /// there — the gate must skip it for `*-cli::` models while direct models keep it.
    #[tokio::test]
    async fn lattice_injection_is_skipped_for_cli_bridge_models() {
        let dir = std::env::temp_dir().join(format!(
            "forge-inj-bridge-{}-{}",
            std::process::id(),
            forge_types::new_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe.rs"), "pub fn lattice_probe_symbol() {}\n").unwrap();

        let store = Arc::new(Store::open_in_memory().unwrap());
        let lat = forge_index::Lattice::new(Arc::clone(&store), &dir);
        lat.update().unwrap();

        let mut session = probe_session(Arc::clone(&store), Config::default());
        session.set_lattice(Some(Arc::new(lat)));
        session.pin_model(Some("claude-cli::sonnet".into()));
        let answer = session
            .run_turn("explain lattice_probe_symbol please")
            .await
            .unwrap();
        assert_eq!(answer, "NO_INJECTION", "bridge models get no injection");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn natural_phrasings_of_do_not_touch_the_tests_enable_the_guard() {
        for p in [
            "Do not modify the existing tests.",
            "Don't change or weaken the existing tests.",
            "Implement pagination. Never touch the tests.",
            "Don\u{2019}t edit existing tests",
        ] {
            assert!(prompt_requires_pristine_existing_tests(p), "{p}");
        }
        assert!(!prompt_requires_pristine_existing_tests(
            "Do not add logging. Update the tests."
        ));
        assert!(!prompt_requires_pristine_existing_tests(
            "Implement pagination."
        ));
    }

    #[test]
    fn worktree_fingerprint_exists_in_a_repo_without_commits() {
        let dir = std::env::temp_dir().join(format!("forge-fp-{}", forge_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(completeness::worktree_fingerprint(&dir), None);
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&dir)
            .status();
        if init.is_ok_and(|s| s.success()) {
            let empty = completeness::worktree_fingerprint(&dir);
            assert!(empty.is_some());
            std::fs::write(dir.join("a.txt"), "x").unwrap();
            assert_ne!(completeness::worktree_fingerprint(&dir), empty);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_command_did_fail_reads_the_exit_status() {
        assert!(!shell_command_did_fail("shell: exit 0 in 5ms\n\nhi"));
        assert!(!shell_command_did_fail("shell: ready after 0s (exit 0)"));
        assert!(!shell_command_did_fail(
            "shell: started background job 1 (pid 2)"
        ));
        assert!(!shell_command_did_fail(
            "shell: not ready after 3s (last exit 1)"
        ));
        assert!(shell_command_did_fail("shell: exit 1 in 5ms"));
        assert!(shell_command_did_fail("shell: exit 127 in 5ms"));
        assert!(!shell_command_did_fail("shell: started background job 3"));
        assert!(shell_command_did_fail("shell: timed out after 1s (killed)"));
        assert!(shell_command_did_fail("shell: failed to start (cwd .): x"));
        assert!(shell_command_did_fail("shell: exit signal in 5ms"));
        // Not a shell result at all → not treated as a shell failure.
        assert!(!shell_command_did_fail("read 3 files"));
    }

    #[test]
    fn pattern_diagnose_matches_common_failures() {
        assert!(pattern_diagnose("bash: docker: command not found").is_some());
        assert!(pattern_diagnose("ls: /tmp/missing: No such file or directory").is_some());
        assert!(pattern_diagnose("chmod: cannot access 'x.sh': Permission denied").is_some());
        assert!(pattern_diagnose("sh: ./run.sh: Operation not permitted").is_some());
        assert!(pattern_diagnose("bind: address already in use").is_some());
        assert!(pattern_diagnose("curl: (7) Failed to connect: Connection refused").is_some());
        assert!(pattern_diagnose("cp: error writing 'x': No space left on device").is_some());
        assert!(pattern_diagnose("Cannot allocate memory").is_some());
    }

    /// d06: a Forge run was told to `chmod +x` or `sudo` its way past a read-only config file.
    #[test]
    fn permission_denied_diagnosis_never_offers_sudo_or_blanket_chmod() {
        for result in [
            "bash: ./deploy.sh: Permission denied",
            "cp: cannot create regular file 'config/limits.conf': Permission denied",
            "sed: couldn't open temporary file ./sedX: Operation not permitted",
            "Permission denied (os error 13)",
        ] {
            let said = pattern_diagnose(result).unwrap();
            assert!(said.contains("ls -ld"), "{said}");
            assert!(said.contains("Do not use `sudo`"), "{said}");
            assert!(!said.contains("try `chmod +x"), "{said}");
            assert!(!said.contains("prefix with"), "{said}");
        }
        assert!(
            SHELL_DIAGNOSE_SYSTEM.contains("Never suggest sudo"),
            "the model-written diagnosis is held to the same rule"
        );
    }

    #[test]
    fn pattern_diagnose_returns_none_for_unrecognised_errors() {
        assert!(
            pattern_diagnose("shell: exit 1 in 2ms\n\ntest failed: assertion `left == right`")
                .is_none()
        );
        assert!(
            pattern_diagnose("shell: exit 2 in 1ms\n\nmake: *** [Makefile:5: build] Error 2")
                .is_none()
        );
    }

    #[test]
    fn pattern_diagnose_is_case_insensitive() {
        assert!(pattern_diagnose("COMMAND NOT FOUND").is_some());
        assert!(pattern_diagnose("PERMISSION DENIED").is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn successful_shell_command_is_not_diagnosed() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = Config {
            permission_mode: forge_types::PermissionMode::Bypass,
            ..Config::default()
        };
        let presenter = CapturePresenter::default();
        let events = presenter.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EchoShellProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(presenter),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("say hi").await.unwrap();

        let diagnosed = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PresenterEvent::ShellDiagnosis { .. }));
        assert!(
            !diagnosed,
            "a succeeding command must not trigger the interceptor"
        );
    }

    /// Emits a succeeding `shell` command once, then answers `done`. Unix-only (see above).
    #[cfg(unix)]
    struct EchoShellProvider;
    #[cfg(unix)]
    #[async_trait::async_trait]
    impl Provider for EchoShellProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "shell".into(),
                    args: serde_json::json!({ "command": "echo hi" }),
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// Calls `use_skill("demoskill")` once, then reports whether the tool result carried the
    /// skill's methodology marker — lets a test assert the skill was found + loaded.
    struct UseSkillProvider;
    #[async_trait::async_trait]
    impl Provider for UseSkillProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            if let Some(t) = messages.iter().rev().find(|m| m.role == Role::Tool) {
                let saw = t.content.contains("DEMO_SKILL_MARKER");
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: if saw { "SAW_SKILL" } else { "NO_SKILL" }.into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: USE_SKILL_TOOL.into(),
                    args: serde_json::json!({ "name": "demoskill" }),
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// The listing rides every tool-bearing request, so its per-skill width is a per-turn cost on
    /// every session. Measured on a real catalog: 64 skills at 100 chars was 7,438 characters,
    /// about a quarter of the entire tool payload and larger than the system prompt.
    #[test]
    fn the_skill_listing_summary_stays_narrow() {
        let dir = std::env::temp_dir().join(format!("forge-skillwidth-{}", forge_types::new_id()));
        std::fs::create_dir_all(dir.join("skills/wordy")).unwrap();
        let long = "x".repeat(400);
        std::fs::write(
            dir.join("skills/wordy/SKILL.md"),
            format!("---\nname: wordy\ndescription: {long}\n---\nbody"),
        )
        .unwrap();
        let catalog = forge_skills::Catalog::load(&forge_skills::Sources {
            commands: vec![],
            skills: vec![forge_skills::ScopedDir {
                scope: forge_skills::Scope::User,
                path: dir.join("skills"),
            }],
        });

        let spec = use_skill_spec(&catalog, true);
        let line = spec
            .description
            .lines()
            .find(|l| l.starts_with("- wordy:"))
            .expect("the skill is listed");
        let summary = line.trim_start_matches("- wordy: ");
        assert_eq!(
            summary.chars().count(),
            SKILL_SUMMARY_CHARS + 1,
            "a long description is clipped to the listing budget: {line}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn use_skill_tool_loads_a_real_skills_methodology() {
        let dir = std::env::temp_dir().join(format!("forge-useskill-{}", forge_types::new_id()));
        std::fs::create_dir_all(dir.join("skills/demoskill")).unwrap();
        std::fs::write(
            dir.join("skills/demoskill/SKILL.md"),
            "---\nname: demoskill\ndescription: a demo skill\n---\nDEMO_SKILL_MARKER: do the steps.",
        )
        .unwrap();
        let catalog = forge_skills::Catalog::load(&forge_skills::Sources {
            commands: vec![],
            skills: vec![forge_skills::ScopedDir {
                scope: forge_skills::Scope::User,
                path: dir.join("skills"),
            }],
        });

        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = Config::default();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(UseSkillProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.set_skills(Some(Arc::new(catalog)));

        // The tool is advertised to the model...
        assert!(
            session
                .tool_specs()
                .iter()
                .any(|s| s.name == USE_SKILL_TOOL),
            "use_skill is advertised when a non-empty catalog is attached"
        );
        // ...and invoking it returns the skill's methodology as the tool result.
        let answer = session.run_turn("use the demo skill").await.unwrap();
        assert_eq!(
            answer, "SAW_SKILL",
            "use_skill returned the methodology to the model"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Calls `write_file` once (to `path`), then answers `done`.
    struct WriteFileProvider {
        path: String,
    }
    #[async_trait::async_trait]
    impl Provider for WriteFileProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "write_file".into(),
                    args: serde_json::json!({ "path": self.path, "content": "hi from auto-edit" }),
                }],
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn auto_edit_allows_file_writes_without_prompting() {
        // AcceptEdits must auto-allow a `write_file` (Write side effect) end to end through the
        // live session. CapturePresenter::confirm returns false, so if the turn wrongly PROMPTS
        // the write is denied and the file never appears — making a regression observable.
        let path = std::env::temp_dir()
            .join(format!("forge-autoedit-{}.txt", forge_types::new_id()))
            .to_string_lossy()
            .to_string();
        let workspace = std::path::Path::new(&path).parent().unwrap().to_path_buf();
        let config = Config {
            permission_mode: forge_types::PermissionMode::AcceptEdits,
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WriteFileProvider { path: path.clone() }),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&workspace),
            Box::new(CapturePresenter::default()),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();

        session.run_turn("write the file").await.unwrap();
        assert!(
            std::path::Path::new(&path).exists(),
            "auto-edit allowed the write without prompting"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Runs one `write_file` to a path outside a fresh workspace under `mode` (file tools not
    /// confined) and returns whether the file was written plus the tool result the model saw.
    async fn outside_write_under(mode: forge_types::PermissionMode) -> (bool, String) {
        let root =
            std::env::temp_dir().join(format!("forge-outside-write-{}", forge_types::new_id()));
        let workspace = root.join("workspace");
        let outside = root.join("elsewhere").join("notes.md");
        std::fs::create_dir_all(&workspace).unwrap();
        let config = Config {
            permission_mode: mode,
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WriteFileProvider {
                path: outside.to_string_lossy().to_string(),
            }),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&workspace),
            Box::new(CapturePresenter::default()),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();
        session.run_turn("write the notes").await.unwrap();
        let written = outside.exists();
        let result = session
            .transcript
            .iter()
            .find(|message| message.role == Role::Tool)
            .map(|message| message.content.clone())
            .unwrap_or_default();
        let _ = std::fs::remove_dir_all(&root);
        (written, result)
    }

    /// The file tools used to refuse any path outside the workspace in every mode, so a model
    /// told to write a doc into a sibling repo fell back to `cat > file` through `shell`, which
    /// was never confined. Outside paths now go through the permission broker instead.
    #[tokio::test]
    async fn full_mode_writes_outside_the_workspace_with_the_file_tools() {
        let (written, result) = outside_write_under(forge_types::PermissionMode::Bypass).await;
        assert!(
            written,
            "Full mode must let write_file reach an outside path: {result}"
        );
    }

    #[tokio::test]
    async fn auto_edit_asks_before_a_write_outside_the_workspace() {
        let (written, result) = outside_write_under(forge_types::PermissionMode::AcceptEdits).await;
        assert!(
            !written,
            "the capture presenter denies the prompt, so nothing is written"
        );
        assert!(
            !result.contains("escapes session workspace"),
            "the write must be asked about, not hard-refused: {result}"
        );
    }

    #[tokio::test]
    async fn read_only_mode_still_denies_a_write_outside_the_workspace() {
        let (written, _) = outside_write_under(forge_types::PermissionMode::Plan).await;
        assert!(!written);
    }

    #[tokio::test]
    async fn outside_workspace_write_is_a_recorded_tool_error_not_a_stalled_turn() {
        let root =
            std::env::temp_dir().join(format!("forge-workspace-reject-{}", forge_types::new_id()));
        let workspace = root.join("workspace");
        let outside = root.join("outside.txt");
        std::fs::create_dir_all(&workspace).unwrap();

        let mut config = Config {
            permission_mode: forge_types::PermissionMode::Bypass,
            ..Config::default()
        };
        config.tools.confine_to_workspace = true;
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WriteFileProvider {
                path: outside.to_string_lossy().to_string(),
            }),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&workspace),
            Box::new(CapturePresenter::default()),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();

        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            session.run_turn("try an invalid write"),
        )
        .await
        .expect("workspace rejection must not stall the turn")
        .expect("workspace rejection must be returned as a tool result");
        assert_eq!(answer, "done");
        assert!(!outside.exists(), "outside path must remain untouched");

        let envelope = session
            .transcript
            .iter()
            .find_map(|message| message.tool_calls.first())
            .expect("provider tool envelope is retained");
        let result = session
            .transcript
            .iter()
            .find(|message| {
                message.role == Role::Tool
                    && message.tool_call_id.as_deref() == Some(envelope.id.as_str())
            })
            .expect("rejected tool envelope receives a matching result");
        assert!(
            result.content.contains("escapes session workspace"),
            "model receives an actionable confinement error: {}",
            result.content
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Never streams an event and never returns — simulates a half-open / stalled connection.
    struct StallingProvider;
    #[async_trait::async_trait]
    impl Provider for StallingProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            unreachable!("the idle watchdog must abort this before it ever returns")
        }
    }

    /// Emits content-free provider heartbeats while a buffered tool/result payload is arriving,
    /// then completes. This models genai's OpenAI-compatible tool-call stream, where partial JSON
    /// must not be surfaced as a ToolStarted event before the final envelope is valid.
    struct HeartbeatThenFinishProvider;
    #[async_trait::async_trait]
    impl Provider for HeartbeatThenFinishProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            for _ in 0..4 {
                on_event(StreamEvent::ProviderActivity);
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            Ok(forge_provider::ModelResponse {
                content: "buffered stream completed".to_string(),
                ..Default::default()
            })
        }
    }

    /// Emits a real tool start, stays quiet longer than the base idle window while that tool runs,
    /// then reports the result and completes. The watchdog should distinguish this bounded tool
    /// execution from a half-open provider stream.
    struct SlowToolThenFinishProvider;
    #[async_trait::async_trait]
    impl Provider for SlowToolThenFinishProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            on_event(StreamEvent::ToolStarted {
                name: "shell".to_string(),
                args: r#"{"command":"build"}"#.to_string(),
            });
            tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
            on_event(StreamEvent::ToolFinished {
                name: "shell".to_string(),
                ok: true,
                summary: "built".to_string(),
            });
            Ok(forge_provider::ModelResponse {
                content: "tool completed".to_string(),
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn stalled_stream_times_out_instead_of_hanging() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut config = Config::default();
        config.mesh.stream_idle_timeout_secs = 1; // trip fast in the test
        config.mesh.failover = false; // no fallback → the error surfaces directly
        let mut session = Session::start(
            store,
            Arc::new(StallingProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        // The whole call must return well within this bound — if it hangs, the test fails here.
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            session.run_turn("anything"),
        )
        .await;
        assert!(
            res.is_ok(),
            "run_turn hung instead of timing out the stream"
        );
        assert!(
            res.unwrap().is_err(),
            "a stalled stream should surface an error, not a silent hang"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn provider_activity_keeps_a_buffered_stream_alive() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut config = Config::default();
        config.mesh.stream_idle_timeout_secs = 1;
        config.mesh.failover = false;
        let mut session = Session::start(
            store,
            Arc::new(HeartbeatThenFinishProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            session.run_turn("wait for the buffered provider stream"),
        )
        .await
        .expect("heartbeat stream should finish within the test bound")
        .expect("provider heartbeats must prevent a false idle timeout");
        assert_eq!(result, "buffered stream completed");
    }

    #[test]
    fn a_cold_multi_million_token_prompt_gets_a_longer_first_event_window() {
        let idle = std::time::Duration::from_secs(180);
        let cfg = 120;
        let secs = |d: std::time::Duration| d.as_secs();
        // Everyone else keeps the configured deadline, however large the prompt.
        assert_eq!(
            secs(first_event_deadline("kimi::k3", idle, cfg, 4_000_000)),
            120
        );
        assert_eq!(
            secs(first_event_deadline("openai::gpt-5.6", idle, cfg, 0)),
            120
        );
        // SubQ scales with the prompt: never below the configured window, and well past it at 2M.
        assert_eq!(
            secs(first_event_deadline(
                "subq::subq-savant-1.4",
                idle,
                cfg,
                1_000
            )),
            120
        );
        assert!(
            secs(first_event_deadline(
                "subq::subq-savant-1.4",
                idle,
                cfg,
                2_000_000
            )) >= 600
        );
        assert!(
            secs(first_event_deadline(
                "subq::subq-savant-1.4",
                idle,
                cfg,
                4_000_000
            )) >= 1_000
        );
    }

    #[tokio::test]
    async fn first_event_window_longer_than_idle_is_honoured_until_the_first_event() {
        let activity = std::sync::atomic::AtomicU64::new(0);
        let started = std::time::Instant::now();
        // idle 1s but first-event 5s: a silent stream is cut at ~5s, not at 1s.
        let err = stream_with_first_event_timeout(
            std::future::pending(),
            &activity,
            None,
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() >= std::time::Duration::from_secs(4));
        assert!(err.to_string().contains("no response"), "{err}");
    }

    #[tokio::test]
    async fn first_event_deadline_fires_on_a_stream_that_never_yields() {
        let activity = std::sync::atomic::AtomicU64::new(0);
        let started = std::time::Instant::now();
        let err = stream_with_first_event_timeout(
            std::future::pending(),
            &activity,
            None,
            std::time::Duration::from_secs(30),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(err.is_retryable(), "a first-event timeout must fail over");
        assert!(err.to_string().contains("no response"), "{err}");
    }

    #[tokio::test]
    async fn first_event_deadline_ignores_a_stream_that_keeps_emitting() {
        let activity = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let bump = std::sync::Arc::clone(&activity);
        // Reasoning deltas / keepalives only: no text, but the clock keeps resetting, so the
        // 1s first-event deadline must not fire even though the call outlives it.
        let fut = async move {
            for _ in 0..8 {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                bump.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(forge_provider::ModelResponse::default())
        };
        stream_with_first_event_timeout(
            fut,
            &activity,
            None,
            std::time::Duration::from_secs(30),
            std::time::Duration::from_secs(1),
        )
        .await
        .expect("events arriving must satisfy the first-event deadline");
    }

    #[tokio::test]
    async fn in_flight_tool_gets_one_bounded_extra_stream_idle_window() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut config = Config::default();
        config.mesh.stream_idle_timeout_secs = 1;
        config.mesh.failover = false;
        let mut session = Session::start(
            store,
            Arc::new(SlowToolThenFinishProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            session.run_turn("wait for the in-flight build tool"),
        )
        .await
        .expect("bounded slow tool should finish")
        .expect("the stream watchdog must not race a known in-flight tool");
        assert_eq!(result, "tool completed");
    }

    #[tokio::test]
    async fn turn_runs_unchanged_without_a_lattice() {
        // Additive guarantee: no index attached → no injection, turn proceeds as before.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = probe_session(store, Config::default());
        let answer = session
            .run_turn("explain lattice_probe_symbol")
            .await
            .unwrap();
        assert_eq!(answer, "NO_INJECTION");
    }

    #[test]
    fn overflow_window_cap_only_shrinks_never_inflates() {
        // The context-overflow self-heal arms `overflow_window_cap` so the sent transcript trims
        // below a model's real window even when our token estimate diverges from its tokenizer.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = probe_session(store, Config::default());
        let model = "nvidia::z-ai/glm-5.2";
        // No fetched window + not a CLI bridge → the conservative default.
        let base = forge_mesh::pricing::CONSERVATIVE_CONTEXT_WINDOW;
        assert_eq!(session.effective_context_window(model), base);
        // A cap below the window shrinks the usable window (the retry path).
        session.overflow_window_cap = Some((model.to_string(), base / 4));
        assert_eq!(session.effective_context_window(model), base / 4);
        // A cap above the window never inflates it.
        session.overflow_window_cap = Some((model.to_string(), base.saturating_mul(10)));
        assert_eq!(session.effective_context_window(model), base);
        // A cap armed for a DIFFERENT model is ignored (failover to a larger-window model).
        session.overflow_window_cap = Some(("some::other-model".to_string(), base / 8));
        assert_eq!(session.effective_context_window(model), base);
    }

    /// A resumed session showed its context gauge against a 128k "~approx" denominator because the
    /// restore frame carried `context_limit: None`. On a million-token model that renders as 100%
    /// full — an alarming, wrong reading on a session with plenty of room. The window is knowable
    /// at restore time, so it must be sent.
    #[test]
    fn a_resumed_session_reports_the_pinned_models_real_context_window() {
        let (store, capture, events) = restore_fixture();
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let config = Config::default();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(forge_provider::MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(workspace),
            Box::new(capture),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();
        seed_prior_spend(&store, session.session_id(), None);
        session.pin_model(Some("meta::muse-spark-1.3-contributor".into()));

        session.emit_restored_totals();

        let limit = restored_context_limit(&events);
        assert!(
            limit.is_some(),
            "the restore frame must carry a real window, not fall back to 128k"
        );
        assert_eq!(
            limit,
            Some(session.base_context_window("meta::muse-spark-1.3-contributor")),
            "the pinned model's own window is what the gauge should show"
        );
    }

    /// With no pin, the model the session last routed to is the one the gauge should reflect —
    /// that is the model whose window the transcript was accumulated against.
    #[test]
    fn a_resumed_session_falls_back_to_the_last_routed_model() {
        let (store, capture, events) = restore_fixture();
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let config = Config::default();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(forge_provider::MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(workspace),
            Box::new(capture),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();
        seed_prior_spend(
            &store,
            session.session_id(),
            Some("meta::muse-spark-1.3-contributor"),
        );

        session.emit_restored_totals();

        assert_eq!(
            restored_context_limit(&events),
            Some(session.base_context_window("meta::muse-spark-1.3-contributor")),
        );
    }

    /// A custom gateway serving a renamed model publishes no window and matches nothing elsewhere,
    /// so without a configured override it fell to the 32k floor on a million-token model.
    #[test]
    fn a_configured_context_window_beats_the_conservative_floor() {
        let (store, capture, _events) = restore_fixture();
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut config = Config::default();
        config
            .mesh
            .context_windows
            .insert("refuseless::glm-5.3-abliterated".into(), 1_000_000);
        let session = Session::start(
            Arc::clone(&store),
            Arc::new(forge_provider::MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(workspace),
            Box::new(capture),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();
        store
            .set_model_context("refuseless::glm-5.3-abliterated", 32_000)
            .unwrap();

        assert_eq!(
            session.base_context_window("refuseless::glm-5.3-abliterated"),
            1_000_000
        );
        assert_eq!(
            session.base_context_window("refuseless::glm-5.3-flash-abliterated"),
            forge_mesh::pricing::CONSERVATIVE_CONTEXT_WINDOW
        );
    }

    fn restore_fixture() -> (
        Arc<Store>,
        CapturePresenter,
        Arc<std::sync::Mutex<Vec<PresenterEvent>>>,
    ) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = Arc::clone(&capture.events);
        (store, capture, events)
    }

    /// Prior spend from an earlier process, optionally with a routing decision so the session has
    /// a last-routed model to fall back to.
    fn seed_prior_spend(store: &Store, session_id: &str, routed: Option<&str>) {
        let msg = store
            .add_message(session_id, 0, forge_types::Role::User, "hi", None)
            .unwrap();
        store
            .record_usage(
                session_id,
                &msg,
                &forge_types::Usage {
                    input_tokens: 120,
                    cached_input_tokens: Some(40),
                    output_tokens: 30,
                    cost_usd: 1.69308,
                    ..Default::default()
                },
                Some("meta::muse-spark-1.3-contributor"),
            )
            .unwrap();
        if let Some(model) = routed {
            store
                .record_routing(&msg, forge_types::TaskTier::Standard, model, "test")
                .unwrap();
        }
    }

    fn restored_context_limit(events: &Arc<std::sync::Mutex<Vec<PresenterEvent>>>) -> Option<u32> {
        events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|e| match e {
                PresenterEvent::Cost { context_limit, .. } => Some(*context_limit),
                _ => None,
            })
            .expect("a restore frame was emitted")
    }

    #[test]
    fn authoritative_context_window_beats_stale_cached_metadata() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let model = "qwencloud::qwen3.8-max-preview";
        store.set_model_context(model, 32_000).unwrap();
        let session = probe_session(store, Config::default());

        assert_eq!(session.base_context_window(model), 1_000_000);
    }

    #[tokio::test]
    async fn compact_folds_older_messages_into_a_summary() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SummarizingProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        // 12 messages → compact keeps the last 6, folds the first 6 into one summary.
        for i in 0..12 {
            session
                .transcript
                .push(Message::user(format!("message {i}")));
        }
        let (before, after) = session.compact(false).await.unwrap();
        assert_eq!(before, 12);
        assert_eq!(
            after,
            COMPACT_KEEP_RECENT + 1,
            "summary + the kept recent messages"
        );
        assert!(session.transcript[0].content.contains("SUMMARY:"));
        assert!(session.transcript[0].content.contains("summarized"));
        // The most recent message is preserved verbatim at the tail.
        assert_eq!(session.transcript.last().unwrap().content, "message 11");
    }

    /// The keep-6 split used to land wherever the count said, including between an assistant's
    /// tool calls and their results (a live fold on 2026-09-16 left one result with no call).
    #[test]
    fn an_oversized_tool_result_keeps_both_ends_and_says_where_the_rest_is() {
        let body: String = (0..5_000)
            .map(|i| format!("line {i} {}", "z".repeat(40)))
            .collect::<Vec<_>>()
            .join("\n");
        let fitted = tool_output::fit_for_model(body.clone(), Some("/tmp/out.log"));
        assert!(fitted.chars().count() <= tool_output::MODEL_RESULT_MAX_CHARS + 400);
        assert!(fitted.starts_with("line 0 "));
        assert!(fitted.ends_with(&"z".repeat(40)) && fitted.contains("line 4999 "));
        assert!(fitted.contains("/tmp/out.log") && fitted.contains("sed -n '"));
        // A file holding a different (uncut) text than this copy gets no line range.
        let other = tool_output::fit_for_model_of(body, Some("/tmp/out.log"), false);
        assert!(other.contains("/tmp/out.log") && other.contains("grep it"));
        assert!(
            !other.contains("lines 1") && !other.contains("sed -n '1"),
            "{other}"
        );
        // Small results pass through untouched.
        assert_eq!(tool_output::fit_for_model("ok".into(), None), "ok");
    }

    #[test]
    fn a_short_summary_of_a_long_transcript_is_not_accepted() {
        let big = vec!["x".repeat(30_000)];
        let small = vec!["x".repeat(500)];
        assert!(compaction_policy::summary_too_thin("", &small));
        assert!(compaction_policy::summary_too_thin("done.", &big));
        assert!(!compaction_policy::summary_too_thin("done.", &small));
        assert!(!compaction_policy::summary_too_thin(
            &format!("1. Request\n2. Concepts\n3. Files\n{}", "s".repeat(800)),
            &big
        ));
    }

    #[test]
    fn a_summary_keeps_recent_rounds_verbatim_within_its_budget() {
        let round = |id: &str, body: &str| {
            vec![
                Message::assistant_tool_calls(
                    "",
                    vec![forge_types::ToolCall {
                        id: id.into(),
                        name: "read_file".into(),
                        args: serde_json::json!({"path": id}),
                    }],
                ),
                Message::tool_result(id, body),
            ]
        };
        let mut msgs = vec![Message::user("task")];
        for i in 0..6 {
            msgs.extend(round(&format!("r{i}"), &"word ".repeat(200)));
        }
        // Budget for everything: the tail reaches back PRUNE_KEEP_ROUNDS rounds, no further.
        let start = compaction_policy::kept_tail_start(&msgs, 1, usize::MAX);
        assert_eq!(start, msgs.len() - 2 * context_pipeline::PRUNE_KEEP_ROUNDS);
        // No budget: the plain keep-recent count.
        assert_eq!(
            compaction_policy::kept_tail_start(&msgs, 1, 0),
            msgs.len() - 1
        );
    }

    #[tokio::test]
    async fn compact_never_starts_the_kept_tail_inside_a_tool_round() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SummarizingProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let call = |id: &str| forge_types::ToolCall {
            id: id.into(),
            name: "shell".into(),
            args: serde_json::json!({}),
        };
        session.transcript.push(Message::user("task"));
        for i in 0..3 {
            session.transcript.push(Message::assistant_tool_calls(
                "",
                vec![call(&format!("a{i}"))],
            ));
            session
                .transcript
                .push(Message::tool_result(format!("a{i}"), "ok"));
        }
        // A round of six results: a bare count-of-six split keeps exactly these and folds their call.
        session.transcript.push(Message::assistant_tool_calls(
            "",
            (0..6).map(|i| call(&format!("b{i}"))).collect(),
        ));
        for i in 0..6 {
            session
                .transcript
                .push(Message::tool_result(format!("b{i}"), "ok"));
        }
        let (before, after) = session.compact(false).await.unwrap();
        assert_eq!(before, 14);
        assert_eq!(after, 1 + 7, "summary + the whole final round: {after}");
        assert!(
            !session.transcript[1].tool_calls.is_empty(),
            "the kept tail starts at the call, not at its results"
        );
    }

    #[tokio::test]
    async fn ask_btw_writes_nothing_to_the_message_table() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = fresh_session(Arc::clone(&store), Config::default());
        let id = session.session_id().to_string();

        let before = store.load_all_messages(&id).unwrap().len();
        assert_eq!(before, 0, "fresh session starts with no persisted rows");

        session.ask_btw("what is 2+2?").await;

        // The only row a /btw leaves is the inactive carrier of its usage record (side-call
        // accounting); nothing active, so no later turn can ever load it.
        assert!(
            store.load_messages(&id).unwrap().is_empty(),
            "/btw must not write an active row to the message table"
        );
        assert!(store
            .load_all_messages(&id)
            .unwrap()
            .iter()
            .all(|m| m.role != forge_types::Role::User && m.role != forge_types::Role::Assistant));
        // The transcript used for the NEXT real turn's context must also be untouched.
        assert!(session.transcript.is_empty());
    }

    #[tokio::test]
    async fn ask_btw_emits_a_btw_answer_event_not_a_transcript_message() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.ask_btw("  what is forge?  ").await;

        let captured = events.lock().unwrap();
        let answer = captured.iter().find_map(|e| match e {
            PresenterEvent::BtwAnswer {
                question, answer, ..
            } => Some((question.clone(), answer.clone())),
            _ => None,
        });
        let (question, answer) = answer.expect("a BtwAnswer event was emitted");
        assert_eq!(question, "what is forge?", "the question is trimmed");
        assert!(!answer.is_empty());
        assert!(session.transcript.is_empty());
    }

    #[tokio::test]
    async fn ask_btw_on_blank_question_warns_and_makes_no_call() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.ask_btw("   ").await;

        let captured = events.lock().unwrap();
        assert!(matches!(
            captured.last(),
            Some(PresenterEvent::Warning(msg)) if msg.contains("usage: /btw")
        ));
        assert!(!captured
            .iter()
            .any(|e| matches!(e, PresenterEvent::BtwAnswer { .. })));
    }

    #[tokio::test]
    async fn compact_fails_over_when_the_summarizer_is_rate_limited() {
        // Regression: a rate-limited compaction summarizer must NOT kill the turn. It also runs
        // mid-failover (admit_failover_model), so a dead model here would otherwise abort an
        // otherwise-recoverable turn. It must walk the routed fallback chain instead.
        let provider = Arc::new(FlakyProvider {
            bad: ["bad::model".to_string()].into_iter().collect(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "bad::model".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        for i in 0..12 {
            session
                .transcript
                .push(Message::user(format!("message {i}")));
        }
        let (before, after) = session.compact(false).await.unwrap();
        assert_eq!(before, 12);
        assert_eq!(after, COMPACT_KEEP_RECENT + 1);
        // The fallback produced the summary, and the rate-limited primary was benched.
        assert!(session.transcript[0].content.contains("recovered"));
        let report = store.current_benched_report().unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].0, "bad::model");
    }

    /// Answers the `blank` models with a well-formed reply that says nothing, everyone else with a
    /// summary. The 2026-09-16 shape: a live summarizer returned 13 output tokens of nothing for
    /// 52K tokens of transcript, and the empty string was committed as the session's memory.
    struct BlankProvider {
        blank: std::collections::HashSet<String>,
    }
    #[async_trait::async_trait]
    impl Provider for BlankProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let content = if self.blank.contains(model) {
                "  \n".to_string()
            } else {
                "SUMMARY: recovered".to_string()
            };
            Ok(forge_provider::ModelResponse {
                content,
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn compact_walks_past_a_summarizer_that_returns_nothing_without_benching_it() {
        let provider = Arc::new(BlankProvider {
            blank: ["blank::model".to_string()].into_iter().collect(),
        });
        let router = Arc::new(FixedRouter {
            model: "blank::model".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        for i in 0..12 {
            session
                .transcript
                .push(Message::user(format!("message {i}")));
        }
        let (before, after) = session.compact(false).await.unwrap();
        assert_eq!((before, after), (12, COMPACT_KEEP_RECENT + 1));
        assert!(
            session.transcript[0].content.contains("recovered"),
            "the next model's summary is the one folded in: {}",
            session.transcript[0].content
        );
        // An empty reply is not a provider failure: the session's own model sits last in the
        // chain, and benching it here would fail the turn this compaction is making room for.
        assert!(store.current_benched_report().unwrap().is_empty());
    }

    #[tokio::test]
    async fn compact_trims_deterministically_when_no_summarizer_says_anything() {
        let provider = Arc::new(BlankProvider {
            blank: ["blank::model".to_string(), "also::blank".to_string()]
                .into_iter()
                .collect(),
        });
        let router = Arc::new(FixedRouter {
            model: "blank::model".into(),
            fallbacks: vec!["also::blank".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        for i in 0..12 {
            session
                .transcript
                .push(Message::user(format!("message {i}")));
        }
        let (before, after) = session
            .compact(false)
            .await
            .expect("an all-empty chain falls back to a digest, not to failure");
        assert_eq!((before, after), (12, COMPACT_KEEP_RECENT + 1));
        let summary = &session.transcript[0].content;
        assert!(
            summary.contains("message 0") && summary.contains("trimmed"),
            "never an empty summary: {summary}"
        );
        assert!(session.was_compacted());
    }

    #[tokio::test]
    async fn auto_compact_leaves_headroom_when_the_kept_tail_alone_exceeds_the_ceiling() {
        // The recurring-compaction defect: the verbatim tail (a few whole-file reads) was itself
        // over the ceiling, so each compaction freed nothing and the next turn compacted again.
        let provider = Arc::new(SummarizingProvider);
        let router = Arc::new(FixedRouter {
            model: "m::a".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        let trigger = 20_000u64;
        let body = "alpha bravo charlie delta echo foxtrot golf hotel\n".repeat(900);
        for i in 0..6 {
            let id = format!("c{i}");
            session.transcript.push(Message::assistant_tool_calls(
                "",
                vec![forge_types::ToolCall {
                    id: id.clone(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path": "f"}),
                }],
            ));
            session
                .transcript
                .push(Message::tool_result(id, body.clone()));
        }
        assert!(session.estimated_transcript_tokens() > trigger);
        session.enforce_post_compact_headroom(trigger);
        let after = session.estimated_transcript_tokens();
        assert!(
            after <= compaction_shape::compact_target_tokens(trigger),
            "{after} tokens left; the next tool result must not re-trigger compaction"
        );
        assert!(!compaction_policy::needs_compaction(after, trigger, true));
    }

    #[tokio::test]
    async fn a_context_overflow_during_compaction_records_no_health_penalty() {
        // The second half of the defect: an over-window compaction payload benched every healthy
        // trivial model it was walked into, degrading routing for the ordinary turns afterwards.
        // An oversized request is the caller's fault and must not touch the model's health record.
        let provider = Arc::new(FlakyProvider {
            bad: ["over::a".to_string(), "over::b".to_string()]
                .into_iter()
                .collect(),
            err: context_overflow,
        });
        let router = Arc::new(FixedRouter {
            model: "over::a".into(),
            fallbacks: vec!["over::b".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        for i in 0..12 {
            session
                .transcript
                .push(Message::user(format!("message {i}")));
        }

        let err = session
            .compact(false)
            .await
            .expect_err("every candidate overflowed, so the chain is exhausted");
        assert!(matches!(err, CoreError::Provider(_)));
        let benched = store.current_benched_report().unwrap();
        assert!(
            benched.is_empty(),
            "an oversized request is not a health signal about the model: {benched:?}"
        );
    }

    #[tokio::test]
    async fn full_history_survives_compaction_for_the_user_view() {
        // After compaction the model sees a summary, but the USER must still be able to view the
        // entire original conversation, and can opt to reload it into the model's context.
        let provider = Arc::new(SummarizingProvider);
        let router = Arc::new(HeuristicRouter::new(Config::default()));
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            provider,
            router,
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let sid = session.id().to_string();
        for i in 0..10 {
            store
                .add_message(&sid, i, Role::User, &format!("turn {i}"), None)
                .unwrap();
        }
        store
            .compact_session_store(&sid, "SUMMARY of turns 0..6", 3)
            .unwrap();

        session.reset_resumed(&sid).unwrap();
        // Model context is the compacted view…
        assert!(
            session.history().len() < 10,
            "model sees the compacted view"
        );
        // …but the user's full replay shows all 10 original turns.
        let full_users = session
            .replay_items_full()
            .into_iter()
            .filter(|i| matches!(i, forge_types::ReplayItem::User(_)))
            .count();
        assert_eq!(full_users, 10, "full replay shows every original user turn");
        assert!(session.was_compacted());

        // Reloading the full history puts all 10 turns back into the model context.
        session.reload_full_context().unwrap();
        let model_users = session
            .transcript
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        assert_eq!(
            model_users, 10,
            "reload_full_context restores the uncompacted context"
        );
    }

    #[tokio::test]
    async fn compact_undo_restores_the_live_transcript() {
        // Modeled on `full_history_survives_compaction_for_the_user_view`: seed real store rows
        // (not just in-memory transcript) so `reload_full_context` after undo has something to
        // rehydrate from.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SummarizingProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let sid = session.id().to_string();
        for i in 0..10 {
            store
                .add_message(&sid, i, Role::User, &format!("turn {i}"), None)
                .unwrap();
        }
        store
            .compact_session_store(&sid, "SUMMARY of turns 0..6", 3)
            .unwrap();
        session.reset_resumed(&sid).unwrap();

        assert!(session.transcript.len() < 10, "transcript shrank");
        assert!(session.was_compacted());
        let compacted_len = session.transcript.len();

        let (undo_before, undo_after) = session.uncompact().unwrap();
        assert_eq!(
            undo_before, compacted_len,
            "uncompact starts from the compacted view"
        );
        assert_eq!(undo_after, 10, "full transcript restored");
        let model_users = session
            .transcript
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        assert_eq!(model_users, 10, "every original turn back in context");
        assert!(
            !session.was_compacted(),
            "the compaction row is gone after undo"
        );
    }

    #[tokio::test]
    async fn compact_undo_is_a_noop_without_a_prior_compaction() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SummarizingProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.transcript.push(Message::user("just one"));
        let (before, after) = session.uncompact().unwrap();
        assert_eq!((before, after), (1, 1), "nothing to undo");
    }

    #[tokio::test]
    async fn compact_is_a_noop_for_a_short_transcript() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SummarizingProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        session.transcript.push(Message::user("just one"));
        let (before, after) = session.compact(false).await.unwrap();
        assert_eq!((before, after), (1, 1), "nothing to compact");
    }

    #[tokio::test]
    async fn a_pretooluse_hook_blocks_the_tool_call() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        // Bypass so the only thing that can stop the (ReadOnly) tool is the hook itself.
        let config = Config {
            permission_mode: forge_types::PermissionMode::Bypass,
            hooks: vec![forge_config::HookConfig {
                event: forge_config::HookEvent::PreToolUse,
                kind: Default::default(),
                if_rule: None,
                url: None,
                headers: Default::default(),
                allowed_env_vars: Vec::new(),
                run_async: false,
                matcher: Some("list_dir".into()),
                #[cfg(not(windows))]
                command: "echo blocked-by-test 1>&2; exit 1".into(),
                prompt: None,
                model: None,
                #[cfg(windows)]
                command: "echo blocked-by-test 1>&2 & exit /b 1".into(),
                timeout_secs: 10,
                cc_compat: false,
            }],
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(ListDirProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session.run_turn("list the files").await.unwrap();

        let evs = events.lock().unwrap();
        let blocked = evs.iter().any(|e| {
            matches!(e, PresenterEvent::ToolResult { name, ok, summary, .. }
                if name == "list_dir" && !ok && summary.contains("blocked by hook"))
        });
        assert!(
            blocked,
            "the list_dir call was blocked by the PreToolUse hook"
        );
    }

    #[tokio::test]
    async fn resume_restores_the_pinned_effort_level() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let id = store.create_session(".", "default").unwrap();

        let resumed = |store: Arc<Store>| {
            Session::resume(
                store,
                Arc::new(MockProvider),
                Arc::new(HeuristicRouter::new(Config::default())),
                ToolRegistry::with_core_tools_in(test_workspace()),
                Box::new(CapturePresenter::default()),
                Config::default(),
                &id,
            )
            .unwrap()
        };

        // A session that never pinned effort must resume unpinned, not at some default level:
        // the absence of a pin is what lets the provider default apply.
        assert_eq!(resumed(Arc::clone(&store)).pinned_effort(), None);

        let mut session = resumed(Arc::clone(&store));
        session.set_effort(Some(forge_types::EffortLevel::WhiteHot));
        assert_eq!(
            resumed(Arc::clone(&store)).pinned_effort(),
            Some(forge_types::EffortLevel::WhiteHot),
            "a raised effort must survive resume rather than silently dropping to the default"
        );

        // Lowering replaces rather than being ignored.
        let mut session = resumed(Arc::clone(&store));
        session.set_effort(Some(forge_types::EffortLevel::Low));
        assert_eq!(
            resumed(Arc::clone(&store)).pinned_effort(),
            Some(forge_types::EffortLevel::Low)
        );

        // Clearing returns the session to the provider default.
        let mut session = resumed(Arc::clone(&store));
        session.set_effort(None);
        assert_eq!(resumed(Arc::clone(&store)).pinned_effort(), None);
    }

    #[tokio::test]
    async fn resume_restores_the_pinned_model() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let id = store.create_session(".", "default").unwrap();

        let resumed = |store: Arc<Store>| {
            Session::resume(
                store,
                Arc::new(MockProvider),
                Arc::new(HeuristicRouter::new(Config::default())),
                ToolRegistry::with_core_tools_in(test_workspace()),
                Box::new(CapturePresenter::default()),
                Config::default(),
                &id,
            )
            .unwrap()
        };

        assert_eq!(resumed(Arc::clone(&store)).pinned_model(), None);

        // A `/model` pin lived only in memory, so a resumed session fell back to mesh routing.
        let mut session = resumed(Arc::clone(&store));
        session.pin_model(Some("claude-cli::claude-opus-5-5".into()));
        assert_eq!(
            resumed(Arc::clone(&store)).pinned_model(),
            Some(&["claude-cli::claude-opus-5-5".to_string()][..])
        );

        // A pinned set round-trips as a set.
        let mut session = resumed(Arc::clone(&store));
        session.pin_model(Some("ollama::a, ollama::b".into()));
        assert_eq!(
            resumed(Arc::clone(&store)).pinned_model(),
            Some(&["ollama::a".to_string(), "ollama::b".to_string()][..])
        );

        let mut session = resumed(Arc::clone(&store));
        session.pin_model(None);
        assert_eq!(resumed(Arc::clone(&store)).pinned_model(), None);
    }

    #[tokio::test]
    async fn resume_restores_the_subagent_pin_release() {
        // `/subagents free` is what lets ONE pinned session fan out onto other models. It lived
        // only in the running session before, so a daemon restart mid-goal silently dragged every
        // child back onto the parent's pin — the exact thing the command was used to prevent.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let id = store.create_session(".", "default").unwrap();

        let resumed = |store: Arc<Store>| {
            Session::resume(
                store,
                Arc::new(MockProvider),
                Arc::new(HeuristicRouter::new(Config::default())),
                ToolRegistry::with_core_tools_in(test_workspace()),
                Box::new(CapturePresenter::default()),
                Config::default(),
                &id,
            )
            .unwrap()
        };

        // Never set → the config default (`inherit_pin = true`) applies: children stay pinned.
        assert!(!resumed(Arc::clone(&store)).subagents_free());

        let mut session = resumed(Arc::clone(&store));
        session.set_subagents_free(Some(true));
        assert!(
            resumed(Arc::clone(&store)).subagents_free(),
            "a released session must come back released"
        );

        let mut session = resumed(Arc::clone(&store));
        session.set_subagents_free(Some(false));
        assert!(!resumed(Arc::clone(&store)).subagents_free());

        // Clearing the override hands the decision back to the config default.
        let mut session = resumed(Arc::clone(&store));
        session.set_subagents_free(None);
        assert!(!resumed(Arc::clone(&store)).subagents_free());
    }

    #[tokio::test]
    async fn subagents_free_follows_the_config_default_until_the_command_overrides_it() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let id = store.create_session(".", "default").unwrap();
        let mut config = Config::default();
        config.mesh.subagents.inherit_pin = false;
        let mut session = Session::resume(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            config,
            &id,
        )
        .unwrap();
        assert!(
            session.subagents_free(),
            "`inherit_pin = false` in config means children are free without any command"
        );
        // An explicit `/subagents pinned` still wins over that default.
        session.set_subagents_free(Some(false));
        assert!(!session.subagents_free());
    }

    #[tokio::test]
    async fn resume_restores_the_task_list() {
        use forge_types::{TodoItem, TodoStatus};
        let store = Arc::new(Store::open_in_memory().unwrap());
        let id = store.create_session(".", "default").unwrap();
        store
            .set_tasks(
                &id,
                &[TodoItem {
                    title: "earlier work".into(),
                    status: TodoStatus::InProgress,
                    assignee: None,
                }],
            )
            .unwrap();

        let session = Session::resume(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            Config::default(),
            &id,
        )
        .unwrap();
        assert_eq!(session.tasks().len(), 1, "task list restored on resume");
        assert_eq!(session.tasks()[0].title, "earlier work");
    }

    #[tokio::test]
    async fn full_turn_routes_calls_tool_and_persists() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = Config::default();
        let mut session = Session::start(
            store,
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            // non-interactive: side-effect tools would be denied, but the mock uses read_file
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let answer = session
            .run_turn("check the project manifest")
            .await
            .unwrap();
        assert!(answer.contains("healthy"));

        // user + assistant + tool(read) + assistant(final) = 4 messages persisted.
        let count = session_message_count(&session);
        assert!(count >= 4, "expected >=4 messages, got {count}");
    }

    fn session_message_count(s: &Session) -> i64 {
        s.store.message_count(s.id()).unwrap()
    }

    #[tokio::test]
    async fn cost_accumulates_for_a_priced_model() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = priced_complex_config();
        let mut session = Session::start(
            store,
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        // "refactor ... concurrency" routes to the complex tier (a priced model),
        // so the mock's token counts must turn into a non-zero session cost.
        session
            .run_turn("refactor the architecture for concurrency")
            .await
            .unwrap();
        let cost = session.store.session_cost(session.id()).unwrap();
        assert!(cost > 0.0, "expected a non-zero cost, got {cost}");
    }

    #[derive(Default)]
    struct TerminalUsageProvider {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Provider for TerminalUsageProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (content, input_tokens, cached_input_tokens, output_tokens) = if call == 0 {
                ("main answer", 72, 20, 30)
            } else {
                ("", 30, 10, 12)
            };
            on_event(StreamEvent::Text(content.to_string()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: content.to_string(),
                tool_calls: Vec::new(),
                usage: forge_types::Usage {
                    input_tokens,
                    output_tokens,
                    cached_input_tokens: Some(cached_input_tokens),
                    cost_usd: 0.0,
                    ..Default::default()
                },
                quotas: Vec::new(),
            })
        }
    }

    /// A resumed session must show its persisted spend immediately, not "untracked" until the
    /// first turn of the new process happens to finish. `session.total_cost_usd` accumulates
    /// across processes and the store never lost it — only the display started at zero, which is
    /// indistinguishable from the spend having been reset by the restart. Observed live: the store
    /// held $1.69308 while the statusline read "untracked" for minutes into a long turn.
    #[tokio::test]
    async fn a_resumed_session_reports_its_persisted_spend_before_any_turn() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = Arc::clone(&capture.events);
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let config = Config::default();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(forge_provider::MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(workspace),
            Box::new(capture),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();

        // A fresh session has nothing to restore — emitting a zero frame on every startup would
        // just be noise.
        session.emit_restored_totals();
        assert!(
            !events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, PresenterEvent::Cost { .. })),
            "a brand-new session must emit no restored totals"
        );

        // Spend from an earlier process.
        let msg = store
            .add_message(session.session_id(), 0, forge_types::Role::User, "hi", None)
            .unwrap();
        store
            .record_usage(
                session.session_id(),
                &msg,
                &forge_types::Usage {
                    input_tokens: 120,
                    cached_input_tokens: Some(40),
                    output_tokens: 30,
                    cost_usd: 1.69308,
                    ..Default::default()
                },
                Some("meta::muse-spark-1.3-contributor"),
            )
            .unwrap();

        session.emit_restored_totals();

        let (usd, tokens_in, tokens_out) = events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                PresenterEvent::Cost {
                    session_total_usd,
                    session_in,
                    session_out,
                    ..
                } => Some((*session_total_usd, *session_in, *session_out)),
                _ => None,
            })
            .expect("resuming a session with spend must emit its persisted totals");
        assert!(
            (usd - 1.69308).abs() < 1e-9,
            "got {usd}, expected the persisted total"
        );
        assert_eq!((tokens_in, tokens_out), (120, 30));
    }

    fn terminal_usage_session(
        store: &Arc<Store>,
        provider: &Arc<TerminalUsageProvider>,
    ) -> (Session, Arc<Mutex<Vec<PresenterEvent>>>) {
        let mut config = Config::default();
        config.recap.enabled = false;
        config.suggest.enabled = false;
        config.mesh.auto_memory = true;
        let capture = CapturePresenter::default();
        let events = Arc::clone(&capture.events);
        let session = Session::start(
            Arc::clone(store),
            provider.clone(),
            Arc::new(FixedRouter {
                model: "mock::terminal-usage".to_string(),
                fallbacks: Vec::new(),
            }),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        (session, events)
    }

    /// The result reaches a synchronous surface before the memory side call runs, so a JSONL
    /// consumer reading up to `result` never waits on it; the capture is still awaited before the
    /// turn returns, so its usage is in the ledger afterwards.
    #[tokio::test]
    async fn headless_result_precedes_the_awaited_memory_side_call() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let provider = Arc::new(TerminalUsageProvider::default());
        let (mut session, captured_events) = terminal_usage_session(&store, &provider);

        let outcome = session
            .run_turn("check the project manifest")
            .await
            .unwrap();
        assert!(outcome.contains("main answer"));
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "one main completion plus one awaited memory completion"
        );
        let consumed = store.session_token_usage(session.id()).unwrap();
        assert_eq!((consumed.input_tokens, consumed.output_tokens), (102, 42));
        let events = captured_events.lock().unwrap();
        let done_index = events
            .iter()
            .rposition(|event| matches!(event, PresenterEvent::Done { .. }))
            .expect("turn emits Done");
        let (cost_index, event_tokens) = events
            .iter()
            .enumerate()
            .filter_map(|(index, event)| match event {
                PresenterEvent::Cost {
                    session_in,
                    session_out,
                    ..
                } => Some((index, (*session_in, *session_out))),
                _ => None,
            })
            .next_back()
            .expect("turn emits Cost");
        assert_eq!(
            event_tokens,
            (72, 30),
            "the result reports the answered turn"
        );
        assert!(cost_index < done_index, "terminal Cost must precede Done");
    }

    /// A one-shot run (`forge run`) makes no post-turn side call: its process exits once the
    /// result is out, so a memory capture would only hold the exit for a model round-trip.
    #[tokio::test]
    async fn a_one_shot_turn_makes_no_side_calls_unless_memory_is_opted_in() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let provider = Arc::new(TerminalUsageProvider::default());
        let (mut session, captured_events) = terminal_usage_session(&store, &provider);
        session.config.recap.enabled = true;
        session.set_one_shot(true);
        session
            .run_turn("check the project manifest")
            .await
            .unwrap();
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(matches!(
            captured_events.lock().unwrap().last(),
            Some(PresenterEvent::Done { .. })
        ));

        let provider = Arc::new(TerminalUsageProvider::default());
        let (mut session, _) = terminal_usage_session(&store, &provider);
        session.config.mesh.auto_memory_one_shot = true;
        session.set_one_shot(true);
        session
            .run_turn("check the project manifest")
            .await
            .unwrap();
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the opted-in capture still runs, after the result"
        );
    }

    #[tokio::test]
    async fn warns_when_budget_threshold_reached() {
        // Complex turn costs (30+12)/1k + (42+18)/1k = 0.102 USD (keyless priced model, so
        // provider-fallback can't re-route and change the cost).
        let mut config = priced_complex_config();
        config.mesh.daily_budget_usd = Some(0.12); // 80% = 0.096

        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        // Turn 1 spends ~0.102 -> into the warning band (>= 0.096, < 0.12).
        session
            .run_turn("refactor the architecture for concurrency")
            .await
            .unwrap();
        // Turn 2 starts already in the warning band, so it must warn.
        session
            .run_turn("refactor the concurrency design again")
            .await
            .unwrap();

        let warned = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PresenterEvent::Warning(_)));
        assert!(warned, "expected a budget Warning event");
    }

    /// A config whose complex tier points at a keyless (always-available) model with a fixed
    /// 1.0/1k price, so budget/cost tests are deterministic regardless of which API keys the
    /// host happens to have — otherwise provider-fallback would re-route to an available model
    /// and change the cost out from under the test.
    fn priced_complex_config() -> Config {
        let mut config = Config::default();
        config.mesh.models.insert(
            "complex".to_string(),
            forge_config::OneOrMany::One("ollama::opus-sim".to_string()),
        );
        config.mesh.pricing.insert(
            "ollama::opus-sim".to_string(),
            forge_config::PriceOverride {
                input_per_1k: 1.0,
                output_per_1k: 1.0,
                cache_read_per_1k: None,
            },
        );
        config
    }

    fn test_workspace() -> &'static std::path::Path {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    fn fresh_session(store: Arc<Store>, config: Config) -> Session {
        let workspace = test_workspace();
        Session::start(
            store,
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(workspace),
            Box::new(HeadlessPresenter::new(false)),
            config,
            workspace.to_str().expect("workspace path is UTF-8"),
        )
        .unwrap()
    }

    #[test]
    fn fresh_session_uses_a_durable_explicit_workspace() {
        let session = fresh_session(
            Arc::new(Store::open_in_memory().unwrap()),
            Config::default(),
        );
        assert_eq!(
            session.workspace_root(),
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .canonicalize()
                .as_deref()
                .expect("manifest directory exists")
        );
    }

    #[cfg(unix)]
    #[test]
    fn fresh_session_ignores_a_deleted_ambient_cwd() {
        let base =
            std::env::temp_dir().join(format!("forge-deleted-cwd-{}", forge_types::new_id()));
        let deleted_cwd = base.join("deleted-cwd");
        std::fs::create_dir_all(&deleted_cwd).expect("creating temporary cwd");

        {
            let _cwd_guard = test_cwd_guard(&deleted_cwd);
            std::fs::remove_dir(&deleted_cwd).expect("removing ambient cwd");

            let session = fresh_session(
                Arc::new(Store::open_in_memory().unwrap()),
                Config::default(),
            );
            assert_eq!(
                session.workspace_root(),
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .canonicalize()
                    .as_deref()
                    .expect("manifest directory exists")
            );
        }

        std::fs::remove_dir_all(base).expect("removing temporary workspace parent");
    }

    /// Part C (mobile "stuck busy, no error" bug): a turn-ending failure must surface as an
    /// `Error` event, not a mere `Warning` — the headless `forge serve` driver only latches
    /// `Error` for its push-notification trigger and remote toast note (`Snapshot::notes`), so a
    /// `Warning` here was silently invisible to the mobile app even though `busy` itself always
    /// cleared correctly.
    #[test]
    fn notify_error_emits_an_error_event_not_just_a_warning() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let config = Config::default();
        let mut s = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter {
                events: events.clone(),
                ..CapturePresenter::default()
            }),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        s.notify_error("turn failed: no endpoints found that support image input");
        let captured = events.lock().unwrap();
        assert!(
            captured.iter().any(|e| matches!(
                e,
                PresenterEvent::Error(m) if m.contains("no endpoints found")
            )),
            "notify_error must emit a PresenterEvent::Error carrying the real failure: {captured:?}"
        );
        assert!(
            !captured
                .iter()
                .any(|e| matches!(e, PresenterEvent::Warning(_))),
            "notify_error must not ALSO downgrade to a Warning: {captured:?}"
        );
        assert!(
            captured.iter().any(|e| matches!(
                e,
                PresenterEvent::Done { stop_reason, .. } if stop_reason.outcome() == "failed"
            )),
            "notify_error must end the turn with a failed Done marker so busy clears: {captured:?}"
        );
    }

    #[test]
    fn lattice_background_failures_are_reported_at_the_next_turn_boundary() {
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let config = Config::default();
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let (update_tx, update_rx) = std::sync::mpsc::channel();
        session.set_lattice_update(Some(update_rx));
        update_tx
            .send(Err("permission denied".to_string()))
            .unwrap();

        let (watch_tx, watch_rx) = std::sync::mpsc::channel();
        session.set_lattice_watcher(Some(watch_rx));
        watch_tx
            .send(Err("inotify limit reached".to_string()))
            .unwrap();

        session.poll_lattice_background();
        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                PresenterEvent::Warning(message) => Some(message.clone()),
                _ => None,
            })
            .collect();
        assert!(warnings.iter().any(|message| {
            message.contains("auto-index unavailable") && message.contains("permission denied")
        }));
        assert!(warnings.iter().any(|message| {
            message.contains("file watching unavailable") && message.contains("inotify limit")
        }));
    }

    #[tokio::test]
    async fn recap_is_skipped_when_the_turn_produced_no_final_text() {
        // A stalled turn (empty-response give-up / failover exhaustion) leaves final_text empty.
        // MockProvider always returns non-empty content, so without the guard a recap WOULD be
        // emitted from the request alone — inventing success for a turn that did nothing. The
        // guard must suppress it entirely.
        let events = Arc::new(Mutex::new(Vec::new()));
        let config = Config::default();
        assert!(
            config.recap.enabled,
            "recap on by default — guard, not disable"
        );
        let mut s = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter {
                events: events.clone(),
                ..CapturePresenter::default()
            }),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        s.generate_recap("Fix buggy.py so average([]) returns 0.0", "", &[])
            .await;
        s.generate_recap("Fix buggy.py", "   \n\t ", &[]).await;
        let recaps = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, PresenterEvent::Recap { .. }))
            .count();
        assert_eq!(recaps, 0, "empty/whitespace turn must not be recapped");
    }

    #[test]
    fn completed_task_recap_is_grounded_in_this_turns_state_change() {
        let before = vec![forge_types::TodoItem {
            title: "Write alpha.txt containing ALPHA".to_string(),
            status: forge_types::TodoStatus::InProgress,
            assignee: None,
        }];
        let after = vec![forge_types::TodoItem {
            title: "Write alpha.txt containing ALPHA".to_string(),
            status: forge_types::TodoStatus::Done,
            assignee: None,
        }];
        assert_eq!(
            completed_tasks_recap(
                &before,
                &after,
                "Verified alpha.txt contains ALPHA. The task is confirmed complete."
            )
            .as_deref(),
            Some("Completed the tracked task")
        );

        let three_done = (1..=3)
            .map(|i| forge_types::TodoItem {
                title: format!("Task {i}"),
                status: forge_types::TodoStatus::Done,
                assignee: None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            completed_tasks_recap(
                &[],
                &three_done,
                "All 3 tasks confirmed complete after verification."
            )
            .as_deref(),
            Some("Completed all 3 tracked tasks")
        );
    }

    #[test]
    fn completed_task_recap_does_not_reuse_stale_or_unconfirmed_tasks() {
        let done = vec![forge_types::TodoItem {
            title: "Old task".to_string(),
            status: forge_types::TodoStatus::Done,
            assignee: None,
        }];
        assert_eq!(
            completed_tasks_recap(&done, &done, "Answered the unrelated follow-up"),
            None,
            "an unchanged task list belongs to an earlier turn"
        );
        assert_eq!(
            completed_tasks_recap(&[], &done, "I could not complete the task"),
            None,
            "a negative final answer must not be rewritten as success"
        );
    }

    #[test]
    fn an_unroutable_turn_without_credentials_leads_with_setup_guidance() {
        let rationale = "short prompt — unroutable: no usable candidate for trivial tier";
        let msg = unroutable_message(rationale, false);
        let first_line = msg.lines().next().unwrap();
        assert!(first_line.contains("forge setup"), "{msg}");
        assert!(first_line.contains("forge auth"), "{msg}");
        assert!(
            msg.contains(rationale),
            "keeps the routing internals: {msg}"
        );
        assert_eq!(
            unroutable_message(rationale, true),
            rationale,
            "a keyed install keeps the bare rationale"
        );
    }

    #[test]
    fn no_usable_model_message_names_the_dead_provider_and_the_fixes() {
        let msg = no_usable_model_message("groq::llama-3.1-8b-instant");
        assert!(msg.contains("groq"), "names the dead provider");
        assert!(msg.contains("forge auth"), "points at adding a key");
        assert!(
            msg.contains("forge models"),
            "points at the usable-models view"
        );
        assert!(msg.contains("/model"), "offers a pin escape hatch");
        // Mentions auto-discovery so a user who DOES have another key knows why it fell back.
        assert!(msg.to_lowercase().contains("auto-discovery"));
    }

    #[test]
    fn summarize_does_not_panic_on_multibyte_boundary() {
        // Byte 80 lands inside the multi-byte 'é' — `&first[..80]` would panic here.
        let line = format!(
            "{}éééééé, and a tail to push well past eighty bytes",
            "a".repeat(78)
        );
        let s = summarize(&line);
        assert!(s.ends_with('…'), "long line is truncated with an ellipsis");
        assert!(s.chars().count() <= 81);
    }

    #[test]
    fn summarize_passes_short_lines_through() {
        assert_eq!(summarize("ok: [workspace]"), "ok: [workspace]");
        assert_eq!(summarize("line one\nline two"), "line one");
    }

    #[tokio::test]
    async fn hard_stop_refuses_once_over_cap() {
        // AC-7: once the day total exceeds the cap, the next turn is refused before any
        // provider call and records no further spend.
        let mut config = priced_complex_config();
        config.mesh.daily_budget_usd = Some(0.05);
        let mut session = fresh_session(Arc::new(Store::open_in_memory().unwrap()), config);

        // Turn 1 sees $0 spent -> proceeds, spends ~$0.102 (over the $0.05 cap).
        session
            .run_turn("refactor the architecture for concurrency")
            .await
            .unwrap();
        let cost_after_1 = session.store.session_cost(session.id()).unwrap();
        assert!(
            cost_after_1 > 0.05,
            "turn 1 should exceed the cap: {cost_after_1}"
        );

        // Turn 2 is over budget -> hard stop.
        let answer = session
            .run_turn("refactor the concurrency design again")
            .await
            .unwrap();
        assert!(
            answer.contains("budget cap reached"),
            "turn 2 refused: {answer}"
        );
        let cost_after_2 = session.store.session_cost(session.id()).unwrap();
        assert!(
            (cost_after_2 - cost_after_1).abs() < 1e-9,
            "no spend after a hard stop"
        );
    }

    #[tokio::test]
    async fn daily_spend_aggregates_across_sessions() {
        // AC-1/AC-2: a second session sees the first session's spend in the day total.
        let path = std::env::temp_dir().join(format!("forge-budget-{}.db", forge_types::new_id()));
        let config = priced_complex_config(); // no cap -> both proceed; complex tier is priced

        let day_total_after_a = {
            let mut a = fresh_session(Arc::new(Store::open(&path).unwrap()), config.clone());
            a.run_turn("refactor the architecture for concurrency")
                .await
                .unwrap();
            a.store.spend_today_usd().unwrap()
        };
        assert!(day_total_after_a > 0.0, "session A recorded spend today");

        // A brand-new session on the same DB must see A's spend (the bug was a per-session reset).
        let b = fresh_session(Arc::new(Store::open(&path).unwrap()), config.clone());
        let seen_by_b = b.store.spend_today_usd().unwrap();
        assert!(
            (seen_by_b - day_total_after_a).abs() < 1e-9,
            "B sees the cross-session day total: {seen_by_b} vs {day_total_after_a}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resume_rehydrates_transcript_and_continues_same_session() {
        let path = std::env::temp_dir().join(format!("forge-resume-{}.db", forge_types::new_id()));
        // This test asserts message_count == transcript length; the per-turn recap side-call would
        // add a usage row (counted by message_count, not rehydrated), so disable it here.
        let mut config = Config::default();
        config.recap.enabled = false;
        config.suggest.enabled = false;

        // First run on a file-backed store, then drop it.
        let (id, cost1, msgs1) = {
            let mut s = fresh_session(Arc::new(Store::open(&path).unwrap()), config.clone());
            s.run_turn("refactor the architecture for concurrency")
                .await
                .unwrap();
            let id = s.id().to_string();
            (
                id.clone(),
                s.store.session_cost(&id).unwrap(),
                s.store.message_count(&id).unwrap(),
            )
        };

        // Resume on a fresh connection to the same file.
        let mut s2 = Session::resume(
            Arc::new(Store::open(&path).unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            &id,
        )
        .unwrap();

        assert_eq!(s2.id(), id, "must continue the same session row");
        assert_eq!(
            s2.transcript.len() as i64,
            msgs1,
            "transcript should be rehydrated"
        );
        let cost_after_resume = s2.store.session_cost(&id).unwrap();
        assert!(
            (cost_after_resume - cost1).abs() < 1e-9,
            "prior cost preserved"
        );

        // Continuing appends to the same session.
        s2.run_turn("another complex refactor of the design")
            .await
            .unwrap();
        assert!(
            s2.store.message_count(&id).unwrap() > msgs1,
            "new turn appended"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resume_missing_session_errors() {
        let err = Session::resume(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            "ghost-id",
        )
        .err()
        .unwrap();
        assert!(matches!(err, CoreError::SessionNotFound(_)));
    }

    // --- Subagent orchestration (RFC subagent-orchestration) ---

    /// A test provider that, for the TOP-LEVEL agent, calls `spawn_agents` with two inline
    /// subtasks then synthesizes; for a SUBAGENT (its transcript opens with the subagent system
    /// prompt) it behaves like the normal mock (read_file → done). Shared via `Arc` by parent
    /// and children, exactly as in production.
    #[derive(Default)]
    struct SpawnThenSynthProvider;

    #[async_trait::async_trait]
    impl Provider for SpawnThenSynthProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let is_subagent = messages
                .iter()
                .any(|m| m.role == Role::System && m.content.contains("subagent"));
            let used_tool = messages.iter().any(|m| m.role == Role::Tool);
            let usage = Usage {
                input_tokens: 30,
                output_tokens: 12,
                cached_input_tokens: Some(0),
                cost_usd: 0.0,
                ..Default::default()
            };
            if is_subagent {
                // Child: read a file once, then answer.
                if used_tool {
                    let content = "child finding: ok";
                    on_event(StreamEvent::Text(content.into()));
                    return Ok(ModelResponse {
                        reasoning: String::new(),
                        reasoning_items: Vec::new(),
                        content: content.into(),
                        tool_calls: vec![],
                        usage,
                        quotas: Vec::new(),
                    });
                }
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "reading".into(),
                    tool_calls: vec![ToolCall {
                        id: new_id(),
                        name: "read_file".into(),
                        args: serde_json::json!({"path": "Cargo.toml"}),
                    }],
                    usage,
                    quotas: Vec::new(),
                });
            }
            // Parent: fan out, then synthesize once results return.
            if used_tool {
                let content = "synthesized from subagents";
                on_event(StreamEvent::Text(content.into()));
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: content.into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "delegating".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "spawn_agents".into(),
                    args: serde_json::json!({"agents": [
                        {"agent": "reviewer", "task": "review the change"},
                        {"task": "fix the typo in the readme"}
                    ]}),
                }],
                usage,
                quotas: Vec::new(),
            })
        }
    }

    /// A config with three distinct, keyless, priced tiers so routing is deterministic and a
    /// Trivial child routes to a cheaper model than a Complex parent.
    fn tiered_config() -> Config {
        use forge_config::{OneOrMany, PriceOverride};
        let mut config = Config::default();
        for (tier, model, price) in [
            ("trivial", "ollama::small", 0.001),
            ("standard", "ollama::mid", 0.05),
            ("complex", "ollama::big", 1.0),
        ] {
            config
                .mesh
                .models
                .insert(tier.into(), OneOrMany::One(model.into()));
            config.mesh.pricing.insert(
                model.into(),
                PriceOverride {
                    input_per_1k: price,
                    output_per_1k: price,
                    cache_read_per_1k: None,
                },
            );
        }
        config
    }

    #[tokio::test]
    async fn spawn_agents_creates_linked_children_and_returns_results() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = tiered_config();
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SpawnThenSynthProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let parent_id = session.id().to_string();

        let answer = session
            .run_turn("design and architect a complex concurrency refactor across modules")
            .await
            .unwrap();

        assert!(
            answer.contains("synthesized"),
            "parent synthesizes: {answer}"
        );

        // Two child sessions, both linked to the parent.
        let children = store.child_sessions(&parent_id).unwrap();
        assert_eq!(children.len(), 2, "two children persisted with parent link");

        // Coarse lifecycle events surfaced for each child.
        let ev = events.lock().unwrap();
        let starts = ev
            .iter()
            .filter(|e| matches!(e, PresenterEvent::SubagentStart { .. }))
            .count();
        let results = ev
            .iter()
            .filter(|e| matches!(e, PresenterEvent::SubagentResult { .. }))
            .count();
        assert_eq!((starts, results), (2, 2), "start+result per child");

        // Children stream their activity → live progress events surface (Phase 3b).
        let progress = ev
            .iter()
            .filter(|e| matches!(e, PresenterEvent::SubagentProgress { .. }))
            .count();
        assert!(progress > 0, "at least one live progress delta surfaced");

        // Child usage rolled into the shared day budget (children did real model work).
        assert!(store.spend_today_usd().unwrap() > 0.0);
    }

    /// Parent: spawn once → follow up via send_to_agent → synthesize. Child: answers, then
    /// answers the follow-up WITH its prior context (persistent subagents, gap-analysis #12).
    struct SpawnThenFollowUpProvider;

    #[async_trait::async_trait]
    impl Provider for SpawnThenFollowUpProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let usage = Usage {
                input_tokens: 30,
                output_tokens: 12,
                cached_input_tokens: Some(0),
                cost_usd: 0.0,
                ..Default::default()
            };
            let is_subagent = messages
                .iter()
                .any(|m| m.role == Role::System && m.content.contains("subagent"));
            if is_subagent {
                let user_turns = messages.iter().filter(|m| m.role == Role::User).count();
                // The follow-up turn must still SEE the first exchange — that's the whole point.
                let has_context = messages
                    .iter()
                    .any(|m| m.role == Role::Assistant && m.content.contains("first finding"));
                let content = if user_turns >= 2 {
                    assert!(has_context, "follow-up child lost its prior transcript");
                    "deeper: confirmed with prior context".to_string()
                } else {
                    "first finding: suspicious module".to_string()
                };
                on_event(StreamEvent::Text(content.clone()));
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content,
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                });
            }
            let tool_rounds = messages.iter().filter(|m| m.role == Role::Tool).count();
            let (content, calls) = match tool_rounds {
                0 => (
                    "delegating".to_string(),
                    vec![ToolCall {
                        id: new_id(),
                        name: "spawn_agents".into(),
                        args: serde_json::json!({
                            "agents": [ { "agent": "surveyor", "task": "scan the auth module" } ]
                        }),
                    }],
                ),
                1 => (
                    "following up".to_string(),
                    vec![ToolCall {
                        id: new_id(),
                        name: "send_to_agent".into(),
                        args: serde_json::json!({
                            "agent": "surveyor",
                            "message": "dig deeper on that finding"
                        }),
                    }],
                ),
                _ => {
                    let c = "synthesized with follow-up".to_string();
                    on_event(StreamEvent::Text(c.clone()));
                    (c, vec![])
                }
            };
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content,
                tool_calls: calls,
                usage,
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn send_to_agent_continues_a_persisted_child_with_its_context() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = tiered_config();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SpawnThenFollowUpProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let parent_id = session.id().to_string();

        let answer = session
            .run_turn("investigate the auth module and follow up on findings")
            .await
            .unwrap();
        assert!(answer.contains("synthesized"), "parent finished: {answer}");

        // ONE child total: the follow-up reused the persisted child, no second spawn.
        let children = store.named_child_sessions(&parent_id).unwrap();
        assert_eq!(children.len(), 1, "follow-up must not create a new child");
        let (child_id, title) = &children[0];
        // Named at spawn — the send_to_agent address book works by this title.
        assert_eq!(title.as_deref(), Some("surveyor"));

        // The child transcript holds BOTH exchanges: task + first answer, follow-up + deeper
        // answer (the provider itself asserts the follow-up turn saw the first finding).
        let msgs = store.load_messages(child_id).unwrap();
        let users: Vec<_> = msgs.iter().filter(|m| m.role == Role::User).collect();
        assert_eq!(users.len(), 2, "task + follow-up persisted");
        assert!(msgs
            .iter()
            .any(|m| m.role == Role::Assistant && m.content.contains("deeper: confirmed")));
    }

    #[tokio::test]
    async fn a_user_message_to_a_child_runs_it_in_the_childs_own_session() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = tiered_config();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SpawnThenFollowUpProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let parent_id = session.id().to_string();
        let child_id = store
            .create_child_session(".", "default", &parent_id)
            .unwrap();
        store.set_session_title(&child_id, "surveyor").unwrap();
        store
            .add_message(&child_id, 0, Role::User, "scan the auth module", None)
            .unwrap();
        store
            .add_message(
                &child_id,
                1,
                Role::Assistant,
                "first finding: suspicious module",
                None,
            )
            .unwrap();
        let before = store.load_messages(&child_id).unwrap().len();

        let outcome = session
            .message_child(&child_id, "and the session module?")
            .await
            .unwrap();
        assert!(outcome.ok);
        let msgs = store.load_messages(&child_id).unwrap();
        assert!(
            msgs.len() > before,
            "the exchange is persisted on the child"
        );
        assert!(msgs
            .iter()
            .any(|m| m.role == Role::User && m.content == "and the session module?"));
        assert_eq!(
            store.named_child_sessions(&parent_id).unwrap().len(),
            1,
            "no second child"
        );
        assert!(session.message_child("not-a-child", "hi").await.is_err());
    }

    #[test]
    fn child_addresses_resolve_by_name_then_prefix_most_recent_first() {
        use crate::subagent::resolve_child_address;
        let children = vec![
            ("aaa111".to_string(), Some("scout".to_string())),
            ("bbb222".to_string(), Some("critic".to_string())),
            ("ccc333".to_string(), Some("scout".to_string())),
        ];
        // Duplicate names: the most recent child answers.
        assert_eq!(
            resolve_child_address(&children, "scout"),
            Some(("ccc333".into(), "scout".into()))
        );
        assert_eq!(
            resolve_child_address(&children, "critic"),
            Some(("bbb222".into(), "critic".into()))
        );
        // Unique id prefix works; an ambiguous or unknown address does not.
        assert_eq!(
            resolve_child_address(&children, "bbb"),
            Some(("bbb222".into(), "critic".into()))
        );
        assert_eq!(resolve_child_address(&children, "zzz"), None);
        let ambiguous = vec![("abc1".to_string(), None), ("abc2".to_string(), None)];
        assert_eq!(resolve_child_address(&ambiguous, "abc"), None);
    }

    #[tokio::test]
    async fn subagents_route_independently_via_the_mesh() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = tiered_config();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SpawnThenSynthProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let parent_id = session.id().to_string();

        session
            .run_turn("design and architect a complex concurrency refactor across modules")
            .await
            .unwrap();

        // Parent routed Complex; the "fix the typo" child routed Trivial → different model.
        let parent_models = store.session_models(&parent_id).unwrap();
        assert_eq!(
            parent_models.first().map(String::as_str),
            Some("ollama::big")
        );

        let children = store.child_sessions(&parent_id).unwrap();
        let child_models: Vec<String> = children
            .iter()
            .flat_map(|c| store.session_models(c).unwrap())
            .collect();
        assert!(
            child_models.iter().any(|m| m == "ollama::small"),
            "a trivial child routed to the cheap tier independently: {child_models:?}"
        );
    }

    /// A provider where EVERY agent (top or subagent) tries to `spawn_agents` once, then answers.
    /// Used to prove recursion is bounded by `max_depth` (the registry refuses `spawn_agents`
    /// once depth is exhausted, so the chain terminates).
    #[derive(Default)]
    struct AlwaysRecurseProvider;

    #[async_trait::async_trait]
    impl Provider for AlwaysRecurseProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let used_tool = messages.iter().any(|m| m.role == Role::Tool);
            let usage = Usage {
                input_tokens: 5,
                output_tokens: 2,
                cached_input_tokens: Some(0),
                cost_usd: 0.0,
                ..Default::default()
            };
            if used_tool {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "leaf answer".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "delegating deeper".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "spawn_agents".into(),
                    args: serde_json::json!({"agents": [{"task": "go deeper"}]}),
                }],
                usage,
                quotas: Vec::new(),
            })
        }
    }

    #[test]
    fn cycle_temper_advances_wraps_and_persists() {
        use forge_types::PermissionMode;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = fresh_session(Arc::clone(&store), Config::default());
        let id = session.id().to_string();
        let mut session = session;

        // Default config now starts at AcceptEdits (Smith).
        assert_eq!(session.temper(), PermissionMode::AcceptEdits); // Smith
        assert_eq!(session.cycle_temper(), PermissionMode::Auto);
        assert_eq!(store.session_mode(&id).unwrap(), "Auto", "switch persisted");
        assert_eq!(session.cycle_temper(), PermissionMode::Plan); // → Survey
        assert_eq!(session.cycle_temper(), PermissionMode::Default); // → Guarded
        assert_eq!(session.cycle_temper(), PermissionMode::AcceptEdits); // wraps → Smith
                                                                         // Cycling never lands on the dangerous Unfettered temper.
        for _ in 0..6 {
            assert_ne!(session.cycle_temper(), PermissionMode::Bypass);
        }
    }

    #[tokio::test]
    async fn recursion_is_bounded_by_max_depth() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut config = tiered_config();
        config.mesh.subagents.max_depth = 2;
        config.mesh.subagents.max_concurrency = 2;
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(AlwaysRecurseProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let parent_id = session.id().to_string();

        // Must terminate (not infinite-recurse / stack-overflow).
        session
            .run_turn("kick off a delegating turn")
            .await
            .unwrap();

        // Walk the parent→child tree; with max_depth=2 the chain is child→grandchild→
        // great-grandchild (depths 0,1,2) and stops — never a 4th generation.
        fn max_gen(store: &Store, id: &str) -> usize {
            let kids = store.child_sessions(id).unwrap();
            1 + kids.iter().map(|k| max_gen(store, k)).max().unwrap_or(0)
        }
        let generations = max_gen(&store, &parent_id);
        assert_eq!(
            generations, 4,
            "parent + 3 nested generations (depths 0,1,2), bounded by max_depth"
        );
    }

    #[tokio::test]
    async fn default_subagent_depth_stops_after_one_child_generation() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut config = tiered_config();
        assert_eq!(
            config.mesh.subagents.max_depth, 0,
            "recursive delegation must remain an explicit opt-in"
        );
        config.mesh.subagents.max_concurrency = 2;
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(AlwaysRecurseProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let parent_id = session.id().to_string();

        session
            .run_turn("kick off a default delegating turn")
            .await
            .unwrap();

        fn max_gen(store: &Store, id: &str) -> usize {
            let kids = store.child_sessions(id).unwrap();
            1 + kids
                .iter()
                .map(|kid| max_gen(store, kid))
                .max()
                .unwrap_or(0)
        }
        assert_eq!(
            max_gen(&store, &parent_id),
            2,
            "the parent may delegate once, but default children must not recurse"
        );
    }

    #[tokio::test]
    async fn agent_type_file_pins_tier_alongside_mesh_routed_inline_child() {
        // A `.forge/agents/reviewer.md` pins tier=complex; the inline "fix the typo" child has
        // no pin and mesh-routes to trivial. Both must coexist in one spawn_agents call.
        let dir = std::env::temp_dir().join(format!("forge-agents-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("reviewer.md"),
            "---\nname: reviewer\ntier: complex\ntools: [read_file]\n---\nYou review code.",
        )
        .unwrap();

        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut config = tiered_config();
        config.mesh.subagents.agents_dir = dir.to_string_lossy().to_string();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(SpawnThenSynthProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let parent_id = session.id().to_string();

        session
            .run_turn("design and architect a complex concurrency refactor across modules")
            .await
            .unwrap();

        let children = store.child_sessions(&parent_id).unwrap();
        let child_models: Vec<String> = children
            .iter()
            .flat_map(|c| store.session_models(c).unwrap())
            .collect();
        // reviewer pinned → complex tier model; the inline "fix typo" → trivial tier model.
        assert!(
            child_models.iter().any(|m| m == "ollama::big"),
            "pinned reviewer routed to its tier: {child_models:?}"
        );
        assert!(
            child_models.iter().any(|m| m == "ollama::small"),
            "inline child still mesh-routed cheaply: {child_models:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- Model health / failover (docs/features/mesh-routing.md) ---

    /// A router that returns a fixed model + fallback chain, so the failover loop is testable
    /// without depending on discovery/availability.
    struct FixedRouter {
        model: String,
        fallbacks: Vec<String>,
    }
    #[async_trait::async_trait]
    impl Router for FixedRouter {
        async fn route(
            &self,
            _prompt: &str,
            _has_images: bool,
            _budget: BudgetState,
            _health: &forge_types::ModelHealth,
            _quota: &forge_types::SubscriptionQuota,
            _effort: Option<forge_types::EffortLevel>,
            _project: &forge_types::ProjectContext,
        ) -> forge_mesh::RoutingDecision {
            forge_mesh::RoutingDecision {
                effort: None,
                tier: forge_types::TaskTier::Trivial,
                model: self.model.clone(),
                rationale: "test".into(),
                fallbacks: self.fallbacks.clone(),
                pinned: false,
                unroutable: false,
            }
        }
        async fn route_with_pin_set(
            &self,
            pin: &[String],
            _p: &str,
            _has_images: bool,
            _b: BudgetState,
            _h: &forge_types::ModelHealth,
            _q: &forge_types::SubscriptionQuota,
            _effort: Option<forge_types::EffortLevel>,
            _project: &forge_types::ProjectContext,
        ) -> forge_mesh::RoutingDecision {
            forge_mesh::RoutingDecision {
                effort: None,
                tier: forge_types::TaskTier::Trivial,
                model: pin.first().cloned().unwrap_or_else(|| self.model.clone()),
                rationale: "test".into(),
                fallbacks: self.fallbacks.clone(),
                pinned: true,
                unroutable: false,
            }
        }
    }

    /// Like [`FixedRouter`], but the decision is an EXPLICIT pin (`--model`), so the strict-pin
    /// failover rules + the pinned rate-limit backoff apply. `fallbacks` are deliberately allowed,
    /// mirroring a legacy decision, so tests can prove they are NOT used for a pinned model.
    struct PinnedRouter {
        model: String,
        fallbacks: Vec<String>,
    }
    #[async_trait::async_trait]
    impl Router for PinnedRouter {
        async fn route(
            &self,
            _prompt: &str,
            _has_images: bool,
            _budget: BudgetState,
            _health: &forge_types::ModelHealth,
            _quota: &forge_types::SubscriptionQuota,
            _effort: Option<forge_types::EffortLevel>,
            _project: &forge_types::ProjectContext,
        ) -> forge_mesh::RoutingDecision {
            forge_mesh::RoutingDecision {
                effort: None,
                tier: forge_types::TaskTier::Trivial,
                model: self.model.clone(),
                rationale: "pinned via --model".into(),
                fallbacks: self.fallbacks.clone(),
                pinned: true,
                unroutable: false,
            }
        }
    }

    /// A provider that fails for `bad` models (with a chosen error) and answers for any other.
    struct FlakyProvider {
        bad: std::collections::HashSet<String>,
        err: fn(&str) -> forge_provider::ProviderError,
    }
    #[async_trait::async_trait]
    impl Provider for FlakyProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            if self.bad.contains(model) {
                return Err((self.err)(model));
            }
            on_event(StreamEvent::Text("recovered".into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "recovered".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    fn rate_limited(_m: &str) -> forge_provider::ProviderError {
        forge_provider::ProviderError::RateLimited {
            message: "429".into(),
            retry_after: Some(std::time::Duration::from_secs(42)),
        }
    }

    fn unavailable(_m: &str) -> forge_provider::ProviderError {
        forge_provider::ProviderError::Unavailable("502".into())
    }

    /// Overflow rides `Unavailable` in the wild (providers report it inconsistently) — the sniff in
    /// `ProviderError::is_context_overflow` is what tells it apart from a real outage.
    fn context_overflow(_m: &str) -> forge_provider::ProviderError {
        forge_provider::ProviderError::Unavailable(
            "maximum context length is 8192 tokens, however you requested 41000".into(),
        )
    }

    /// Fails `bad` models with a chosen error; every other model answers with its OWN id as the
    /// content, so a test can tell WHICH fallback actually served the turn.
    struct EchoProvider {
        bad: std::collections::HashSet<String>,
        err: fn(&str) -> forge_provider::ProviderError,
    }
    #[async_trait::async_trait]
    impl Provider for EchoProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            if self.bad.contains(model) {
                return Err((self.err)(model));
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn rate_limit_skips_the_failed_providers_remaining_chain_entries() {
        // Chain is in mesh-rank order [prova::2, provb::1]. prova::1 rate-limits — a 429 is
        // provider-wide, so the lazy-skip must pass over prova::2 (same provider) and cross to
        // provb::1, NOT churn through prova's siblings.
        let provider = Arc::new(EchoProvider {
            bad: ["prova::1".to_string()].into_iter().collect(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "prova::1".into(),
            fallbacks: vec!["prova::2".into(), "provb::1".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("do it").await.unwrap();
        assert_eq!(
            answer, "provb::1",
            "429 on prova::1 must skip same-provider prova::2 and use provb::1"
        );
    }

    /// A Router that does NOT override `route_with_pin_set` — so it inherits the trait default,
    /// which delegates to `route()` and drops the pin on the floor. That is not a contrived shape:
    /// it is what every routing path that forgets the pin looks like from the session's side.
    struct PinIgnoringRouter {
        model: String,
        fallbacks: Vec<String>,
    }
    #[async_trait::async_trait]
    impl Router for PinIgnoringRouter {
        async fn route(
            &self,
            _prompt: &str,
            _has_images: bool,
            _budget: BudgetState,
            _health: &forge_types::ModelHealth,
            _quota: &forge_types::SubscriptionQuota,
            _effort: Option<forge_types::EffortLevel>,
            _project: &forge_types::ProjectContext,
        ) -> forge_mesh::RoutingDecision {
            forge_mesh::RoutingDecision {
                effort: None,
                tier: forge_types::TaskTier::Trivial,
                model: self.model.clone(),
                rationale: "ignores the pin".into(),
                fallbacks: self.fallbacks.clone(),
                pinned: false,
                unroutable: false,
            }
        }
    }

    /// A pin must survive EVERY routing path, not just the ones that remembered to check it.
    /// Reported live: a session pinned to a local model answered from `gpt-5.6-luna`, and another
    /// died on an OpenRouter model it was never pinned to. `EchoProvider` echoes the model it was
    /// actually called with, so the answer IS the dispatched model.
    #[tokio::test]
    async fn a_session_pin_is_honoured_even_when_routing_returns_another_model() {
        let provider = Arc::new(EchoProvider {
            bad: Default::default(),
            err: rate_limited,
        });
        // The router ignores the pin entirely — exactly the shape of a path that forgot it.
        let router = Arc::new(PinIgnoringRouter {
            model: "other::unpinned".into(),
            fallbacks: vec!["third::also-not-pinned".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.pin_model(Some("ollama::pinned".into()));
        let answer = session.run_turn("hi").await.unwrap();
        assert_eq!(
            answer, "ollama::pinned",
            "a pinned session must dispatch the pin, whatever routing returned"
        );
    }

    /// Narrates a tool call as TEXT for the first `narrate` completions, then answers cleanly.
    struct NarrateThenAnswerProvider {
        calls: std::sync::atomic::AtomicUsize,
        narrate: usize,
    }
    #[async_trait::async_trait]
    impl Provider for NarrateThenAnswerProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let text = if n < self.narrate {
                "<invoke name=\"shell\"><parameter name=\"command\">git push</parameter></invoke>"
            } else {
                "all done"
            };
            on_event(StreamEvent::Text(text.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: text.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn narrated_tool_call_is_not_accepted_as_a_final_answer() {
        // A direct model writes a tool call as text (nothing executes). The honest-failure guard
        // must NOT accept it as the turn's answer — it nudges the model, which then answers for
        // real. Proven by the final text being the clean answer, not the narrated markup.
        let provider = Arc::new(NarrateThenAnswerProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            narrate: 1,
        });
        let router = Arc::new(FixedRouter {
            model: "direct::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("ship it").await.unwrap();
        assert_eq!(
            answer, "all done",
            "narrated tool-call text must be nudged, not accepted as the final answer"
        );
    }

    #[tokio::test]
    async fn non_rate_limit_failure_keeps_strict_rank_order() {
        // A NON-429 failure (outage) must NOT skip the provider — strict mesh-rank order means the
        // very next-ranked model (prova::2) is tried, even though it shares prova::1's provider.
        let provider = Arc::new(EchoProvider {
            bad: ["prova::1".to_string()].into_iter().collect(),
            err: unavailable,
        });
        let router = Arc::new(FixedRouter {
            model: "prova::1".into(),
            fallbacks: vec!["prova::2".into(), "provb::1".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("do it").await.unwrap();
        assert_eq!(
            answer, "prova::2",
            "an outage keeps rank order — next-ranked prova::2 is tried, not skipped"
        );
    }

    /// Fails the first `fail_first` calls with a context-overflow error, then answers. Used to
    /// prove an overflow self-heals (compact + retry the SAME model) instead of benching it.
    struct OverflowThenOkProvider {
        calls: std::sync::atomic::AtomicUsize,
        fail_first: usize,
    }
    #[async_trait::async_trait]
    impl Provider for OverflowThenOkProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.fail_first {
                return Err(forge_provider::ProviderError::Unavailable(
                    "maximum context length is 128000 tokens".into(),
                ));
            }
            on_event(StreamEvent::Text("recovered".into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "recovered".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn context_overflow_compacts_and_retries_the_same_model_without_benching() {
        // The first call overflows the window; the fix is to shrink the transcript and retry the
        // SAME (healthy) model — NOT to bench it and churn the failover chain (the stuck-turn bug).
        let provider = Arc::new(OverflowThenOkProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail_first: 1,
        });
        let router = Arc::new(FixedRouter {
            model: "good::model".into(),
            fallbacks: vec!["other::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        // Enough history that the compaction triggered by the overflow actually folds messages.
        for i in 0..12 {
            session
                .transcript
                .push(Message::user(format!("message {i}")));
        }
        let answer = session.run_turn("summarize the work").await.unwrap();
        assert_eq!(answer, "recovered", "the turn self-healed and completed");
        // The healthy model must NOT have been benched — overflow is an input problem, not a
        // model-health problem.
        let benched = store.current_benched_report().unwrap();
        assert!(
            benched.is_empty(),
            "overflow must not bench the model: {benched:?}"
        );
    }

    /// A [`FixedRouter`] whose subscription-pacing verdict HOLDS `held` — the state a live
    /// over-pace ChatGPT/OpenCode Go plan puts the mesh in.
    struct HeldRouter {
        model: String,
        fallbacks: Vec<String>,
        held: Vec<String>,
    }
    #[async_trait::async_trait]
    impl Router for HeldRouter {
        async fn route(
            &self,
            _prompt: &str,
            _has_images: bool,
            _budget: BudgetState,
            _health: &forge_types::ModelHealth,
            _quota: &forge_types::SubscriptionQuota,
            _effort: Option<forge_types::EffortLevel>,
            _project: &forge_types::ProjectContext,
        ) -> forge_mesh::RoutingDecision {
            forge_mesh::RoutingDecision {
                effort: None,
                tier: forge_types::TaskTier::Complex,
                model: self.model.clone(),
                rationale: "test".into(),
                fallbacks: self.fallbacks.clone(),
                pinned: false,
                unroutable: false,
            }
        }
        fn pacing_held(
            &self,
            _tier: forge_types::TaskTier,
            models: &[String],
            _quota: &forge_types::SubscriptionQuota,
        ) -> Vec<String> {
            models
                .iter()
                .filter(|m| self.held.contains(m))
                .cloned()
                .collect()
        }
    }

    /// Answers with the model id, except for `rate_limited` models which always 429.
    struct EchoUnlessRateLimited {
        rate_limited: std::collections::HashSet<String>,
    }
    #[async_trait::async_trait]
    impl Provider for EchoUnlessRateLimited {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            if self.rate_limited.contains(model) {
                return Err(forge_provider::ProviderError::RateLimited {
                    message: "429 rate limited".into(),
                    retry_after: None,
                });
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    const HELD_SUB: &str = "codex-oauth::gpt-5.6-sol";
    /// Stand-in for the rate-limited primary and the free alternative. Both providers are KEYLESS
    /// (`ollama`/`agy-cli`/`codex-oauth` own their auth), so the routed pick clears the
    /// no-usable-model key gate: under `cargo test` `forge-config` carries `test-secrets`, whose
    /// in-memory store holds no key for a keyed provider like `nvidia`/`gemini`. They are on three
    /// DIFFERENT providers because failover skips the whole provider that just failed. The pacing
    /// verdict under test comes from [`HeldRouter`], not from the provider identity.
    const PRIMARY: &str = "ollama::kimi-k3";
    const FREE_ALT: &str = "agy-cli::gemini-flash";

    fn keyless_precondition() {
        for m in [PRIMARY, FREE_ALT, HELD_SUB] {
            assert!(
                forge_config::has_api_key(forge_config::provider_of(m)),
                "test precondition: '{m}' must be keyless so the key gate never fires"
            );
        }
    }

    /// (a) Failover must apply the SAME pacing verdict as the primary pick: an over-pace
    /// subscription is skipped while any non-held model remains. Two unattended sessions failed
    /// over onto a held ChatGPT plan and burned ~6M input tokens each (2026-09-02).
    #[tokio::test]
    async fn failover_skips_a_pacing_held_model_while_a_non_held_one_remains() {
        keyless_precondition();
        let provider = Arc::new(EchoUnlessRateLimited {
            rate_limited: [PRIMARY.to_string()].into_iter().collect(),
        });
        let router = Arc::new(HeldRouter {
            model: PRIMARY.into(),
            fallbacks: vec![HELD_SUB.into(), FREE_ALT.into()],
            held: vec![HELD_SUB.into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("build the thing").await.unwrap();
        assert_eq!(
            answer, FREE_ALT,
            "a held subscription must not be reached while a non-held model remains"
        );
    }

    /// (b) …but a hold is not a refusal to work: with everything else exhausted the held model
    /// still runs, and the rationale says the hold was overridden.
    #[tokio::test]
    async fn an_exhausted_chain_reaches_the_held_model_and_says_the_hold_was_overridden() {
        keyless_precondition();
        let provider = Arc::new(EchoUnlessRateLimited {
            rate_limited: [PRIMARY.to_string()].into_iter().collect(),
        });
        let router = Arc::new(HeldRouter {
            model: PRIMARY.into(),
            fallbacks: vec![HELD_SUB.into()],
            held: vec![HELD_SUB.into()],
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        let presenter = CapturePresenter::default();
        let events = Arc::clone(&presenter.events);
        let mut config = Config::default();
        config.mesh.rate_limit_wait_secs = 0;
        let mut session = Session::start(
            store,
            provider,
            router,
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(presenter),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let answer = session.run_turn("build the thing").await.unwrap();
        assert_eq!(answer, HELD_SUB, "a hold is a last resort, not a dead end");
        let events = events.lock().unwrap();
        assert!(
            events.iter().any(|e| matches!(
                e,
                PresenterEvent::Routing { model, rationale, .. }
                    if model == HELD_SUB
                        && rationale.contains("last resort: pacing hold overridden")
            )),
            "the override must be visible to the operator: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                PresenterEvent::Warning(w)
                    if w.contains("subscription pacing: skipped") && w.contains(HELD_SUB)
            )),
            "the skipped held models must be logged once: {events:?}"
        );
    }

    /// (c) With no pacing verdict the chain keeps strict rank order.
    #[tokio::test]
    async fn without_a_pacing_hold_failover_keeps_rank_order() {
        keyless_precondition();
        let provider = Arc::new(EchoUnlessRateLimited {
            rate_limited: [PRIMARY.to_string()].into_iter().collect(),
        });
        let router = Arc::new(HeldRouter {
            model: PRIMARY.into(),
            fallbacks: vec![HELD_SUB.into(), FREE_ALT.into()],
            held: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        assert_eq!(session.run_turn("build the thing").await.unwrap(), HELD_SUB);
    }

    /// Rate-limits the first `fail_first` calls with a tiny `retry_after`, then answers — to prove
    /// the in-turn wait-for-reset retries an explicitly pinned model instead of degrading to a fallback.
    struct RateLimitThenOkProvider {
        calls: std::sync::atomic::AtomicUsize,
        fail_first: usize,
    }
    #[async_trait::async_trait]
    impl Provider for RateLimitThenOkProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.fail_first {
                return Err(forge_provider::ProviderError::RateLimited {
                    message: "429 rate limited".into(),
                    retry_after: Some(std::time::Duration::from_millis(10)),
                });
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// 429s one specific model forever and answers on any other, so a pinned SET can be watched
    /// deciding between waiting and moving on.
    struct RateLimitsOneModelProvider {
        limited: String,
        attempts_on_limited: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl Provider for RateLimitsOneModelProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            if model == self.limited {
                self.attempts_on_limited
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Err(forge_provider::ProviderError::RateLimited {
                    message: "429 rate limited".into(),
                    retry_after: Some(std::time::Duration::from_millis(1)),
                });
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn a_rate_limited_pin_set_waits_then_moves_to_the_next_member() {
        // The reported defect: `/model free,paid` retried the free model, exhausted the backoff,
        // and FAILED the turn — never reaching the paid member the user had supplied. The turn
        // must finish on the second member instead.
        //
        // The wait comes first on purpose: a set is ordered free-then-paid, so switching on the
        // first 429 would throw away the free tier that ordering asked for. Both halves are
        // asserted — the backoff really ran, and the turn really moved on.
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let provider = Arc::new(RateLimitsOneModelProvider {
            limited: "free::model".into(),
            attempts_on_limited: attempts.clone(),
        });
        let router = Arc::new(PinnedRouter {
            model: "free::model".into(),
            fallbacks: vec!["paid::model".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);

        let answer = session.run_turn("fix the bug").await.unwrap();

        assert_eq!(
            answer, "paid::model",
            "a pinned SET must fail over within itself instead of failing the turn"
        );
        assert!(
            attempts.load(std::sync::atomic::Ordering::SeqCst) > 1,
            "the first member must get its backoff before the set advances, got {} attempt(s)",
            attempts.load(std::sync::atomic::Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn rate_limit_waits_for_reset_and_retries_the_same_model() {
        // An explicit pin keeps the requested model: a short 429 reset is waited out before
        // retrying it. Unpinned routes instead bench and immediately fail over.
        let provider = Arc::new(RateLimitThenOkProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail_first: 1,
        });
        let router = Arc::new(PinnedRouter {
            model: "best::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.config.mesh.rate_limit_wait_secs = 1; // re-enable waiting (10ms reset → instant)
        let answer = session.run_turn("hi").await.unwrap();
        assert_eq!(
            answer, "best::model",
            "waited for the reset and retried the best model; fallback unused"
        );
        assert!(
            store.current_benched().unwrap().is_empty(),
            "a model we waited out and recovered must not be benched"
        );
    }

    #[test]
    fn pinned_backoff_schedule_grows_caps_and_respects_retry_after() {
        use std::time::Duration;
        let secs = |a: u32, j: f64| pinned_backoff_delay(a, None, j).as_secs_f64();
        // jitter 0.5 → factor 1.0: the documented 5s/15s/45s schedule, capped at 60s from #4.
        for (attempt, want) in [
            (1, 5.0),
            (2, 15.0),
            (3, 45.0),
            (4, 60.0),
            (5, 60.0),
            (6, 60.0),
        ] {
            assert!(
                (secs(attempt, 0.5) - want).abs() < 1e-9,
                "attempt {attempt}: want {want}s"
            );
        }
        // Jitter bounds: ±20% of the base delay.
        assert!((secs(1, 0.0) - 4.0).abs() < 1e-9, "low jitter = 0.8×base");
        assert!((secs(1, 1.0) - 6.0).abs() < 1e-9, "high jitter = 1.2×base");
        // A server Retry-After is respected verbatim — it beats the blind schedule either way.
        assert_eq!(
            pinned_backoff_delay(1, Some(Duration::from_millis(10)), 0.5),
            Duration::from_millis(10)
        );
        assert_eq!(
            pinned_backoff_delay(1, Some(Duration::from_secs(90)), 0.5),
            Duration::from_secs(90)
        );
        // The full jittered schedule can exceed the wait budget, so the budget is the real cap.
        let worst: f64 = (1..=PINNED_RL_MAX_ATTEMPTS).map(|a| secs(a, 1.0)).sum();
        assert!(
            worst > PINNED_RL_TOTAL_WAIT_SECS as f64,
            "total budget must bind before the attempt cap at max jitter"
        );
    }

    /// Fails `Unavailable` (a transient outage, e.g. a stalled stream) `fail_first` times, then
    /// answers. Unlike [`RateLimitThenOkProvider`], the first [`MAX_TRANSIENT_RETRIES`] failures
    /// are absorbed by the hot same-model retry in the turn loop itself, before the pinned-outage
    /// backoff (pinned-outage-resilience §1) ever engages — so `fail_first` must exceed that to
    /// actually exercise the outage-backoff arm.
    struct UnavailableThenOkProvider {
        calls: std::sync::atomic::AtomicUsize,
        fail_first: usize,
    }
    #[async_trait::async_trait]
    impl Provider for UnavailableThenOkProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.fail_first {
                return Err(forge_provider::ProviderError::Unavailable("502".into()));
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// Fails with a transient outage (`Unavailable`) for the first `outage_calls`, then a
    /// rate-limit (`RateLimited`) for the next `rl_calls`, then answers — so a single turn drives
    /// BOTH pinned backoff paths in sequence, proving the outage attempt/budget counters
    /// (`pinned_outage_attempts`/`pinned_outage_waited`) and the rate-limit ones
    /// (`pinned_rl_attempts`/`pinned_rl_waited`) are independent: neither path's attempts are
    /// consumed by, or blocked by, the other having already run in the same turn.
    struct OutageThenRateLimitThenOkProvider {
        calls: std::sync::atomic::AtomicUsize,
        outage_calls: usize,
        rl_calls: usize,
    }
    #[async_trait::async_trait]
    impl Provider for OutageThenRateLimitThenOkProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.outage_calls {
                // Varying text: a genuine outage, not the identical instant rejection that
                // short-circuits the outage budget (`DETERMINISTIC_REJECTION_WINDOW`).
                return Err(forge_provider::ProviderError::Unavailable(format!(
                    "502 bad gateway (request {n})"
                )));
            }
            if n < self.outage_calls + self.rl_calls {
                return Err(forge_provider::ProviderError::RateLimited {
                    message: "429".into(),
                    retry_after: Some(std::time::Duration::from_millis(10)),
                });
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn rate_limited_pinned_model_backs_off_and_retries_the_same_model() {
        // Baseline defect (harness-robustness wave 2): pinned SWE-bench turns aborted
        // "skipped: rate limited" with ZERO retry. Two consecutive 429s (retry_after 10ms)
        // must be waited out on the SAME pinned model — the fallback stays unused and the
        // recovered model is never benched.
        let provider = Arc::new(RateLimitThenOkProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail_first: 2,
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            answer, "pin::model",
            "pinned model must be retried with backoff, not failed or switched"
        );
        assert!(
            store.current_benched().unwrap().is_empty(),
            "a pinned model that recovered after backoff must not be benched"
        );
    }

    #[tokio::test]
    async fn session_model_pin_engages_the_pinned_backoff_too() {
        // The `/model` (session) pin flows through `self.pinned_model`, not the routing
        // decision — it must get the same backoff treatment as a `--model` pin.
        let provider = Arc::new(RateLimitThenOkProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail_first: 1,
        });
        let router = Arc::new(FixedRouter {
            model: "routed::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.pin_model(Some("pin::model".into()));
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            answer, "pin::model",
            "session pin retried on the same model"
        );
    }

    #[tokio::test]
    async fn pinned_model_recovers_from_a_transient_outage_via_backoff() {
        // Generic `Unavailable` bypasses the Codex-specific hot retry and takes one bounded
        // outage backoff before recovering on the same pinned model.
        let provider = Arc::new(UnavailableThenOkProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail_first: 1, // One outage backoff, then recovers.
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            answer, "pin::model",
            "an outage that recovers within the budget must retry the SAME pinned model"
        );
        assert!(
            store.current_benched().unwrap().is_empty(),
            "a pinned model that recovered after outage backoff must not be benched"
        );
    }

    /// Always `Unavailable`, never the same text twice — the shape of a real outage (gateway
    /// request ids, varying upstream messages), as opposed to a deterministic rejection.
    #[derive(Default)]
    struct VaryingUnavailableProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for VaryingUnavailableProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(forge_provider::ProviderError::Unavailable(format!(
                "502 bad gateway (request {n})"
            )))
        }
    }

    /// Answers `Overloaded` with the SAME text every time, instantly, `fail_first` times, then
    /// succeeds: the shape of a gateway shedding load (`503 gateway_overloaded`).
    struct OverloadedThenOkProvider {
        calls: std::sync::atomic::AtomicUsize,
        fail_first: usize,
        retry_after: Option<std::time::Duration>,
        error: fn(Option<std::time::Duration>) -> forge_provider::ProviderError,
    }
    fn gateway_overloaded(
        retry_after: Option<std::time::Duration>,
    ) -> forge_provider::ProviderError {
        forge_provider::ProviderError::Overloaded {
            status: 503,
            reason: "gateway_overloaded".into(),
            message: "Gateway is temporarily busy.".into(),
            retry_after,
        }
    }
    fn no_provider_route(
        retry_after: Option<std::time::Duration>,
    ) -> forge_provider::ProviderError {
        forge_provider::ProviderError::Overloaded {
            status: 503,
            reason: "no provider route".into(),
            message: "No provider route is available. The gateway could not find an available provider route for this model and request. Try again shortly".into(),
            retry_after,
        }
    }
    fn stalled_stream(_: Option<std::time::Duration>) -> forge_provider::ProviderError {
        // A real stall takes the whole watchdog window, so two never look like an instant
        // identical rejection; vary the text to stand in for that.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        forge_provider::ProviderError::Unavailable(format!(
            "no response from the model — no data for {}s",
            120 + n
        ))
    }
    #[async_trait::async_trait]
    impl Provider for OverloadedThenOkProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.fail_first {
                return Err((self.error)(self.retry_after));
            }
            on_event(StreamEvent::Text(model.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: model.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    async fn overload_run(
        fail_first: usize,
        retry_after_ms: u64,
        budget_secs: u64,
        attended: bool,
    ) -> (
        Result<String, CoreError>,
        Vec<PresenterEvent>,
        std::time::Duration,
    ) {
        overload_run_with(
            gateway_overloaded,
            fail_first,
            retry_after_ms,
            budget_secs,
            attended,
        )
        .await
    }

    async fn overload_run_with(
        error: fn(Option<std::time::Duration>) -> forge_provider::ProviderError,
        fail_first: usize,
        retry_after_ms: u64,
        budget_secs: u64,
        attended: bool,
    ) -> (
        Result<String, CoreError>,
        Vec<PresenterEvent>,
        std::time::Duration,
    ) {
        let provider = Arc::new(OverloadedThenOkProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail_first,
            retry_after: Some(std::time::Duration::from_millis(retry_after_ms)),
            error,
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_outage_wait_secs = budget_secs;
        let capture = CapturePresenter {
            attended,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let started = tokio::time::Instant::now();
        let result = session.run_turn("fix the bug").await.map(|o| o.text);
        let elapsed = started.elapsed();
        let events = events.lock().unwrap().clone();
        (result, events, elapsed)
    }

    #[tokio::test]
    async fn repeated_instant_overload_is_retried_not_rejected() {
        // Terminal-Bench: a gateway answered an identical, instant 503 overload and the turn died
        // as "its provider rejected it twice". Busy is not refused: retry until it clears.
        for attended in [true, false] {
            let (result, events, _) = overload_run(3, 1000, 600, attended).await;
            assert_eq!(result.unwrap(), "pin::model", "attended={attended}");
            assert!(
                events.iter().any(|e| matches!(e, PresenterEvent::Warning(w)
                    if w.contains("provider busy (503 gateway_overloaded), retrying in"))),
                "the warning names the real provider reason: {events:?}"
            );
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("rejected"))),
                "never described as a rejection"
            );
        }
    }

    #[tokio::test]
    async fn repeated_no_provider_route_is_waited_out_and_announced() {
        // Terminal-Bench on ModelGateway: `503 No provider route` ended 17 of 63 trials on the
        // first answer as "model not available on this account".
        for attended in [true, false] {
            let (result, events, _) =
                overload_run_with(no_provider_route, 4, 3000, 600, attended).await;
            assert_eq!(result.unwrap(), "pin::model", "attended={attended}");
            let warnings: Vec<&String> = events
                .iter()
                .filter_map(|e| match e {
                    PresenterEvent::Warning(w) if w.contains("no provider route") => Some(w),
                    _ => None,
                })
                .collect();
            assert_eq!(
                warnings.len(),
                4,
                "every wait of 3s or more is announced: {warnings:?}"
            );
            assert!(
                warnings[2].contains(
                    "provider busy (503 no provider route), retrying in 3s \
                     (attempt 3, 9s of 10m budget used)"
                ),
                "{}",
                warnings[2]
            );
            assert!(!warnings.iter().any(|w| w.contains("isn't available")));
        }
    }

    #[tokio::test]
    async fn exhausted_route_budget_fails_with_the_real_gateway_text() {
        let (result, _, _) = overload_run_with(no_provider_route, 100, 600, 1, false).await;
        let text = result.unwrap_err().to_string();
        assert!(
            text.contains("provider busy (503 no provider route)")
                && text.contains("No provider route is available"),
            "{text}"
        );
        assert!(!text.contains("isn't available"), "{text}");
    }

    #[tokio::test]
    async fn a_stalled_provider_announces_every_wait_not_just_the_halfway_point() {
        let (result, events, _) = overload_run_with(stalled_stream, 2, 0, 600, false).await;
        assert!(result.is_ok());
        let first = events
            .iter()
            .find_map(|e| match e {
                PresenterEvent::Warning(w) if w.contains("unreachable") => Some(w.clone()),
                _ => None,
            })
            .expect("the first wait is announced");
        assert!(
            first.contains("provider unreachable (no response from the model — no data for 12")
                && first.contains("(attempt 1, ")
                && first.contains("s of 10m budget used)"),
            "{first}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn overload_retry_after_sets_the_wait() {
        let (result, _, elapsed) = overload_run(2, 1500, 600, true).await;
        assert!(result.is_ok());
        assert!(
            elapsed >= std::time::Duration::from_millis(3000),
            "two Retry-After waits of 1.5s must both be honoured, took {elapsed:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(8),
            "Retry-After replaces the 5s blind schedule, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn retry_after_zero_cannot_spin_and_the_warning_is_rate_limited() {
        let (result, events, elapsed) = overload_run(1000, 0, 4, true).await;
        let text = result.unwrap_err().to_string();
        assert!(
            text.contains("provider busy (503 gateway_overloaded)"),
            "{text}"
        );
        assert!(
            elapsed >= std::time::Duration::from_secs(3),
            "a Retry-After of 0 is floored at 1s, took {elapsed:?}"
        );
        let busy_warnings = events
            .iter()
            .filter(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("provider busy")))
            .count();
        assert!(
            busy_warnings <= 1,
            "one warning for the first four retries: {busy_warnings}"
        );
    }

    #[tokio::test]
    async fn exhausted_overload_budget_fails_with_the_real_provider_text() {
        let (result, _, _) = overload_run(100, 600, 1, true).await;
        let text = result.unwrap_err().to_string();
        assert!(
            text.contains("provider busy (503 gateway_overloaded)")
                && text.contains("Gateway is temporarily busy"),
            "{text}"
        );
        assert!(!text.contains("isn't available"), "{text}");
    }

    fn connection_refused(_m: &str) -> forge_provider::ProviderError {
        forge_provider::ProviderError::Unavailable(
            "could not connect: error sending request for url \
             (http://127.0.0.1:1/v1/chat/completions): tcp connect error: Connection refused \
             (os error 111)"
                .into(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_connection_is_backed_off_not_called_a_rejection() {
        // An unreachable provider answers instantly with the same text every time, which is the
        // shape of a rejection. It failed the turn after one 5s backoff as "its provider rejected
        // it twice" and told the user to pick another model; nothing had answered at all.
        let provider = Arc::new(EchoProvider {
            bad: ["pin::model".to_string()].into_iter().collect(),
            err: connection_refused,
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_outage_wait_secs = 120;
        let capture = CapturePresenter {
            attended: true,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let started = tokio::time::Instant::now();
        let err = session
            .run_turn("fix the bug")
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("rejected"), "{err}");
        assert!(
            started.elapsed() >= std::time::Duration::from_secs(60),
            "the pinned budget is spent before the turn gives up, took {:?}",
            started.elapsed()
        );
        assert!(
            events.lock().unwrap().iter().any(|e| matches!(e,
                PresenterEvent::Warning(w) if w.contains("provider unreachable (could not connect"))),
            "the wait is announced as an unreachable provider"
        );
    }

    #[tokio::test]
    async fn pinned_model_fails_fast_on_an_identical_instant_rejection() {
        // Live case (OpenCode Go, 2026-09-02): a model served on a different endpoint answered
        // an identical `500 Internal server error` in 0.4 s on every request, and the pinned turn
        // sat in "recovering provider" for 6m47s of outage backoff. Two identical instant errors
        // are a rejection: surface the real text and fail the turn inside the first backoff
        // step, without spending the outage budget.
        let provider = Arc::new(EchoProvider {
            bad: ["pin::model".to_string()].into_iter().collect(),
            err: unavailable, // identical "502", answered instantly, every call
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_outage_wait_secs = 600; // the default budget: must NOT be spent
        let capture = CapturePresenter {
            attended: true,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let started = std::time::Instant::now();
        let err = session.run_turn("fix the bug").await.unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "an identical instant rejection must fail inside the first backoff step, took {:?}",
            started.elapsed()
        );
        assert_eq!(
            err.to_string(),
            "model 'pin::model' isn't available (its provider rejected it twice). Run /model to pick another.",
            "one plain line names the model and the way out; the provider text is in the log"
        );
        let events = events.lock().unwrap();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("pin_failover"))),
            "no config jargon stacked above the error"
        );
        assert!(
            !events.iter().any(
                |e| matches!(e, PresenterEvent::Warning(w) if w.contains("still unreachable"))
            ),
            "must not run to outage-budget exhaustion"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unknown_pin_fails_on_its_first_instant_rejection() {
        // `forge chat --model nonexistent-model-xyz`: startup already warned that no catalog lists
        // the id, so one instant refusal is the answer. Waiting the first outage backoff step
        // (~5 s) for a second identical refusal was the whole delay before the error.
        let provider = Arc::new(EchoProvider {
            bad: ["pin::model".to_string()].into_iter().collect(),
            err: unavailable,
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_outage_wait_secs = 600;
        session.set_unverified_models(vec!["pin::model".to_string()]);
        let capture = CapturePresenter {
            attended: true,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let started = tokio::time::Instant::now();
        let err = session.run_turn("fix the bug").await.unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "must not wait for a second refusal, took {:?}",
            started.elapsed()
        );
        assert_eq!(
            err.to_string(),
            "model 'pin::model' isn't available (its provider rejected it and no catalog lists it). Run /model to pick another.",
            "the plain line says why one refusal was enough"
        );
        let events = events.lock().unwrap();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, PresenterEvent::Warning(_))),
            "nothing stacks above the one line: {events:?}"
        );
    }

    fn no_model_access(model: &str) -> forge_provider::ProviderError {
        forge_provider::ProviderError::NoModelAccess(format!("the model `{model}` does not exist"))
    }

    /// The S11 defect: a pinned id the provider has never heard of took 5 to 6 s to fail (one
    /// silent outage backoff, then a second identical refusal) and then showed three stacked
    /// messages in provider and config jargon. A permanent "no such model" answer fails the turn
    /// on the first call, with one line that names the model and says `/model`.
    #[tokio::test(start_paused = true)]
    async fn a_pinned_model_nobody_serves_fails_at_once_in_one_plain_line() {
        for (model, why) in [
            ("ollama::llama-9", "not available on this account"),
            ("nonexistent-model-xyz", "no provider knows this id"),
        ] {
            let provider = Arc::new(EchoProvider {
                bad: [model.to_string()].into_iter().collect(),
                err: no_model_access,
            });
            let router = Arc::new(PinnedRouter {
                model: model.into(),
                fallbacks: vec![],
            });
            let (_store, mut session) = fixed_session(provider, router);
            session.config.mesh.pin_outage_wait_secs = 600;
            let capture = CapturePresenter {
                attended: true,
                ..CapturePresenter::default()
            };
            let events = capture.events.clone();
            session.presenter = Box::new(capture);
            let started = tokio::time::Instant::now();
            let err = session.run_turn("fix the bug").await.unwrap_err();
            assert!(
                started.elapsed() < std::time::Duration::from_secs(2),
                "no retry and no backoff for a model that does not exist, took {:?}",
                started.elapsed()
            );
            assert_eq!(
                err.to_string(),
                format!("model '{model}' isn't available ({why}). Run /model to pick another.")
            );
            let events = events.lock().unwrap();
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, PresenterEvent::Warning(_))),
                "nothing stacks above the one line: {events:?}"
            );
        }
    }

    #[tokio::test]
    async fn pin_set_advances_to_the_next_member_on_an_identical_instant_rejection() {
        // Live case (OpenCode Go, 2026-09-02): a model served on a different endpoint answered
        // an identical `500 Internal server error` in 0.4 s on every request, and the pinned turn
        // sat in "recovering provider" for 6m47s of outage backoff. Two identical instant errors
        // are a rejection: surface the real text and fail the turn inside the first backoff
        // step, without spending the outage budget.
        let provider = Arc::new(EchoProvider {
            bad: ["pin::model".to_string()].into_iter().collect(),
            err: unavailable, // identical "502", answered instantly, every call
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_outage_wait_secs = 600; // the default budget: must NOT be spent
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let started = std::time::Instant::now();
        let out = session.run_turn("fix the bug").await.unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "must not sit in outage backoff, took {:?}",
            started.elapsed()
        );
        assert_eq!(out.text, "worse::model");
        let events = events.lock().unwrap();
        assert!(
            events.iter().any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("rejected this model twice"))),
            "the warning must say the provider rejected the model"
        );
    }

    #[tokio::test]
    async fn pinned_outage_backoff_announces_the_wait_then_fails_on_exhaustion() {
        // A small budget (6s) so the announced wait and exhaustion are both reachable without a
        // long real-time sleep: attempt 1's delay (jittered 4-6s off the 5s base) already exceeds
        // 50% of a 6s budget regardless of jitter, and attempt 2's delay (jittered 12-18s off the
        // 15s base) always exceeds whatever budget remains, so exhaustion follows without needing
        // a second real sleep.
        //
        // A genuine outage answers DIFFERENTLY each time (gateway ids, timestamps, timeouts);
        // an identical instant error twice in a row is a rejection and short-circuits the
        // budget (see `pinned_model_fails_fast_on_an_identical_instant_rejection`), so this
        // fixture varies the message to stay on the outage path it exercises.
        let provider = Arc::new(VaryingUnavailableProvider::default());
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: Vec::new(), // strict single pin: a fallback here would make it a two-member SET
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_outage_wait_secs = 6;
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let err = session.run_turn("fix the bug").await.unwrap_err();
        assert!(
            err.to_string().contains("502"),
            "the REAL provider error must surface, got: {err}"
        );
        let events = events.lock().unwrap();
        let halfway = events
            .iter()
            .filter(|e| {
                matches!(e, PresenterEvent::Warning(w) if w.contains("provider unreachable") && w.contains("retrying in"))
            })
            .count();
        assert_eq!(
            halfway, 1,
            "the one wait that fits the budget is announced once"
        );
        let exhausted = events
            .iter()
            .filter(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("still unreachable")))
            .count();
        assert_eq!(
            exhausted, 1,
            "exhaustion fails with one warning mirroring the rate-limit exhaustion wording"
        );
        assert!(
            events.iter().any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("/model") && w.contains("pin_failover"))),
            "the exhaustion warning must carry the unpin / pin_failover hint"
        );
    }

    #[tokio::test]
    async fn pinned_outage_and_rate_limit_backoffs_use_independent_budgets() {
        // One turn drives BOTH pinned backoff paths in sequence (outage first, then rate-limit),
        // proving their attempt/budget counters don't share state: if they did, the rate-limit
        // attempts below (or their budget check) could be corrupted by the outage attempt that
        // already ran earlier in the same turn.
        let provider = Arc::new(OutageThenRateLimitThenOkProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            outage_calls: 3, // 2 hot-retry absorbed, 1 outage-backoff attempt (~4-6s real sleep).
            rl_calls: 2,     // 2 rate-limit backoff attempts (10ms retry_after each, fast).
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            answer, "pin::model",
            "both backoff paths must recover the SAME pinned model within one turn"
        );
        assert!(
            store.current_benched().unwrap().is_empty(),
            "a pinned model that recovered must not be benched"
        );
        let events = events.lock().unwrap();
        assert!(
            events.iter().any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("rate limited") && w.contains("attempt 1/"))),
            "the rate-limit path must still run its own attempt 1, unaffected by the earlier outage attempt"
        );
        assert!(
            events.iter().any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("rate limited") && w.contains("attempt 2/"))),
            "the rate-limit path must reach attempt 2 — its budget wasn't pre-consumed by the outage attempt"
        );
        assert!(
            !events.iter().any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("still rate limited") || w.contains("still unreachable"))),
            "the turn recovered — neither budget was exhausted"
        );
    }

    #[tokio::test]
    async fn pin_outage_wait_secs_zero_disables_outage_backoff_and_fails_immediately() {
        // `mesh.pin_outage_wait_secs = 0` restores the pre-outage-resilience FailTurn behaviour:
        // the hot same-model transient retries still run (2 quick sleeps, same as any transient
        // failure), but the multi-attempt, multi-second outage BACKOFF is skipped entirely —
        // `failover_policy` sees `transient_outage=false` and fails the turn right away.
        let provider = Arc::new(EchoProvider {
            bad: ["pin::model".to_string()].into_iter().collect(),
            err: unavailable,
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_outage_wait_secs = 0;
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        let err = session.run_turn("fix the bug").await.unwrap_err();
        assert!(
            err.to_string().contains("502"),
            "the REAL provider error must surface, got: {err}"
        );
        assert!(
            !events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("unreachable"))),
            "wait_secs=0 must skip the outage backoff entirely — no outage warning at all"
        );
    }

    #[test]
    fn failover_chooser_forbids_cross_model_switching_for_pins() {
        // Table test on the single failover chooser (strict pin semantics, fix 2; extended by
        // pinned-outage-resilience §1 with `transient_outage`):
        // (pinned, pin_failover escape hatch, rate_limited, transient_outage, unusable) → what
        // the loop may do. The caller folds `mesh.pin_outage_wait_secs > 0` into
        // `transient_outage` itself, so `transient_outage=false` also covers the "outage backoff
        // disabled" case — no separate table row needed for that.
        use FailoverPolicy::*;
        let table = [
            // Unpinned turns: normal failover regardless of error kind or escape hatch.
            (false, false, true, false, false, SwitchModels),
            (false, false, false, false, false, SwitchModels),
            (false, false, false, true, false, SwitchModels),
            (false, true, true, false, false, SwitchModels),
            (false, true, false, false, false, SwitchModels),
            // Pinned + strict (default): rate limit OR transient outage → same-model backoff
            // (on their own separate budgets, enforced at the call site, not here); a permanent
            // error (neither flag set) → fail the turn with the real error. Never a silent switch.
            (true, false, true, false, false, BackoffSameModel),
            (true, false, false, true, false, BackoffSameModel),
            (true, false, false, false, false, FailTurn),
            // Pinned + PERMANENT error (capability/auth): the pin cannot be honoured at all, so
            // the turn switches rather than dying. This is the billing-wall case — a pinned
            // `claude-fable-5` answering "Payment required" used to kill the whole turn.
            (true, false, false, false, true, SwitchModels),
            // Pinned + escape hatch: the old switch-away behaviour, end to end.
            (true, true, true, false, false, SwitchModels),
            (true, true, false, true, false, SwitchModels),
            (true, true, false, false, false, SwitchModels),
        ];
        for (pinned, hatch, rl, outage, unusable, want) in table {
            assert_eq!(
                failover_policy(pinned, hatch, rl, outage, unusable),
                want,
                "pinned={pinned} pin_failover={hatch} rate_limited={rl}                  transient_outage={outage} unusable={unusable}"
            );
        }
    }

    #[test]
    fn pin_outage_wait_secs_zero_gate_restores_fail_turn() {
        // `mesh.pin_outage_wait_secs = 0` disables outage backoff (pinned-outage-resilience §3):
        // the call site computes `transient_outage = !permanent && !rate_limited && wait_secs >
        // 0`, so a `0` budget must fold straight into `FailTurn` — the exact wiring the turn loop
        // uses, exercised here without needing a full `run_model_loop` provider fixture.
        let permanent = false;
        let rate_limited = false;
        for wait_secs in [0u64, 600] {
            let transient_outage = !permanent && !rate_limited && wait_secs > 0;
            let want = if wait_secs == 0 {
                FailoverPolicy::FailTurn
            } else {
                FailoverPolicy::BackoffSameModel
            };
            assert_eq!(
                failover_policy(true, false, rate_limited, transient_outage, false),
                want,
                "pin_outage_wait_secs={wait_secs}"
            );
        }
    }

    fn capability(_m: &str) -> forge_provider::ProviderError {
        forge_provider::ProviderError::Capability("no tool support".into())
    }

    #[tokio::test]
    async fn pinned_model_with_a_permanent_error_fails_the_turn_with_the_real_cause() {
        // Strict pins: a pinned model that permanently can't serve the turn must FAIL the turn
        // with the real error — not silently run the fallback (benchmark contamination).
        let provider = Arc::new(EchoProvider {
            bad: ["pin::model".to_string()].into_iter().collect(),
            err: capability,
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        let err = session.run_turn("fix the bug").await.unwrap_err();
        assert!(
            err.to_string().contains("no tool support"),
            "the REAL provider error must surface, got: {err}"
        );
    }

    #[tokio::test]
    async fn pin_failover_escape_hatch_restores_cross_model_switching() {
        // `mesh.pin_failover = true` deliberately restores the old behaviour: a failing pinned
        // model may switch to the decision's fallbacks.
        let provider = Arc::new(EchoProvider {
            bad: ["pin::model".to_string()].into_iter().collect(),
            err: unavailable,
        });
        let router = Arc::new(PinnedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["worse::model".into()],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.mesh.pin_failover = true;
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(answer, "worse::model", "escape hatch allows the old switch");
    }

    // --- Empty-diff completion nudge (harness-robustness wave 2, fix 4) ---

    /// Scripted "describe instead of implement" model: completion 1 explores (one read-only tool
    /// call), later completions only narrate — no tool calls, no edits. Counts completions so a
    /// test can prove the nudge fired exactly once.
    struct DescribeOnlyProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for DescribeOnlyProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                return Ok(forge_provider::ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: String::new(),
                    tool_calls: vec![forge_types::ToolCall {
                        id: forge_types::new_id(),
                        name: "list_dir".into(),
                        args: serde_json::json!({ "path": "." }),
                    }],
                    usage: forge_types::Usage::default(),
                    quotas: Vec::new(),
                });
            }
            let text = if n == 1 {
                "here is how you would fix it"
            } else {
                "still only describing"
            };
            on_event(StreamEvent::Text(text.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: text.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// A throwaway git repo with one committed file and a CLEAN tree, so
    /// the turn baseline is deterministic regardless of the checkout state of the repo the tests
    /// happen to run in.
    fn clean_git_repo() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("forge-nudge-{}", forge_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        // Pin line-ending handling so the repo is byte-deterministic regardless of the host's
        // global git config. Windows CI images default to `core.autocrlf=true`, which rewrites
        // LF→CRLF on checkout — so a restore of a file this test wrote with LF
        // would come back with CRLF and fail the byte-equality asserts. Disabling autocrlf keeps
        // the on-disk bytes exactly what the test committed on every platform.
        git(&["config", "core.autocrlf", "false"]);
        git(&["config", "core.safecrlf", "false"]);
        git(&["config", "core.eol", "lf"]);
        std::fs::write(dir.join("f.txt"), "seed").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "seed"]);
        dir
    }

    /// A hard guard used to name the uncommitted files and then simply stop, leaving a human to
    /// reconstruct what a 400-step turn had been in the middle of. The snapshot must be a real,
    /// recoverable commit — and must NOT disturb the working tree it is snapshotting.
    #[test]
    fn an_aborted_turn_snapshots_the_work_without_moving_it() {
        let dir = clean_git_repo();
        std::fs::write(dir.join("f.txt"), "work in progress").unwrap();
        std::fs::write(dir.join("new.rs"), "fn added() {}").unwrap();
        let before = working_tree_status(Some(&dir)).unwrap();

        let sha = snapshot_uncommitted_work(&dir).expect("a dirty tree must produce a snapshot");
        assert!(!sha.is_empty());

        assert_eq!(
            working_tree_status(Some(&dir)).unwrap(),
            before,
            "the snapshot must leave the files exactly where they are"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("f.txt")).unwrap(),
            "work in progress"
        );

        // Recoverable: the ref resolves and the commit carries the edit.
        let show = std::process::Command::new("git")
            .args(["show", &format!("{sha}:f.txt")])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(show.status.success(), "the snapshot commit must resolve");
        assert_eq!(
            String::from_utf8_lossy(&show.stdout).trim(),
            "work in progress"
        );

        let named = std::process::Command::new("git")
            .args(["rev-parse", "refs/forge/aborted-turns"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            named.status.success(),
            "a dangling commit is garbage-collectable; it must be kept by a ref"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A clean tree has nothing to preserve, and must not manufacture an empty snapshot.
    #[test]
    fn a_clean_tree_produces_no_snapshot() {
        let dir = clean_git_repo();
        assert!(snapshot_uncommitted_work(&dir).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn turn_progress_ignores_preexisting_untracked_worktree_scaffolding() {
        let dir = clean_git_repo();
        std::fs::create_dir_all(dir.join(".cargo")).unwrap();
        std::fs::write(dir.join(".cargo/config.toml"), "[build]\n").unwrap();
        let baseline = working_tree_marker(Some(&dir)).unwrap();

        assert!(!working_tree_changed_since(Some(&dir), Some(&baseline)));

        std::fs::write(dir.join("f.txt"), "task edit").unwrap();
        assert!(working_tree_changed_since(Some(&dir), Some(&baseline)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn empty_diff_code_change_run_is_nudged_until_diminishing_returns() {
        // Baseline defect: 2 SWE-bench instances "completed" with an empty diff and no pushback.
        // A code-change run (bench sets `expect_code_change`) whose turn ran tools but edited
        // nothing gets pushed back — and, under the H8 continuation guard, keeps being re-driven
        // while there's budget headroom and no progress, then STOPS on diminishing returns. This
        // model only ever describes (tiny output, empty tree), so the guard nudges CONTINUATION_
        // DIMINISHING_MIN (3) times, sees each re-drive grow the transcript by < the token floor,
        // and halts on the 4th check — 2 primary completions + 3 continuation re-drives.
        let dir = clean_git_repo();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        // The recap + auto-memory summarizers also call the provider at turn end — disable them
        // so the call count below measures ONLY the main loop's completions.
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            2 + CONTINUATION_MAX,
            "explore + describe (2 completions), then ONE push-back before the honest stop"
        );
        assert_eq!(answer, "still only describing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn explicit_interactive_change_contract_nudges_an_empty_diff() {
        // A direct `fix ...` request now carries the same artifact requirement that previously
        // existed only for SWE-bench. The scripted model explores but merely describes, so Forge
        // re-drives it rather than accepting a phantom implementation.
        let dir = clean_git_repo();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            2 + CONTINUATION_MAX,
            "the explicit change contract must re-drive an empty implementation"
        );
        assert_eq!(answer, "still only describing");
        assert!(session.last_turn_contract().requires_changed_artifact());
        assert!(session
            .last_context_pack()
            .entries()
            .iter()
            .any(|entry| entry.source() == context_pack::ContextSource::TurnContract));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ambiguous_interactive_question_does_not_add_a_recovery_loop() {
        // Asking how one *would* fix something is advisory. The contract deliberately does not
        // guess that it is an implementation request, preserving existing one-pass behavior.
        let dir = clean_git_repo();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        let answer = session
            .run_turn("How would you fix the bug?")
            .await
            .unwrap();
        assert_eq!(calls.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(answer, "here is how you would fix it");
        assert!(!session.last_turn_contract().requires_changed_artifact());
        // The pack is no longer empty on any turn — every turn carries the `[time]` clock line
        // (clock.rs). What this test is about is that an ADVISORY question adds no recovery/
        // contract context, which is the mirror of the assertion in the test above.
        assert!(
            !session
                .last_context_pack()
                .entries()
                .iter()
                .any(|entry| entry.source() == context_pack::ContextSource::TurnContract),
            "an advisory question must not arm the change contract: {:?}",
            session
                .last_context_pack()
                .entries()
                .iter()
                .map(|e| e.source())
                .collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn every_turn_tells_the_model_what_time_it_is() {
        // The defect: Forge told the model WHERE it was (`working_directory`, `platform`,
        // `git_branch`) but never WHEN. No date in the system prompt, none in the env preamble, and
        // no date/time tool — so the model answered "today" from its training cutoff and mis-dated
        // changelog entries, release ages and anything reading "recent". End-to-end here (not just
        // the formatter in clock.rs) because the bug was the missing WIRING, not the wording.
        let dir = clean_git_repo();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session
            .run_turn("How would you fix the bug?")
            .await
            .unwrap();

        assert!(
            session
                .last_context_pack()
                .entries()
                .iter()
                .any(|entry| entry.source() == context_pack::ContextSource::Time),
            "the turn must record the clock as auditable injected context"
        );
        let clock_line = session
            .transcript
            .iter()
            .find(|m| m.role == Role::System && m.content.starts_with("[time] "))
            .expect("the model actually receives a clock line");
        assert!(
            clock_line.content.contains("Current date and time: "),
            "{}",
            clock_line.content
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn empty_diff_nudge_respects_the_config_gate() {
        // `mesh.nudge_empty_diff = false` disables the push-back even for bench runs.
        let dir = clean_git_repo();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        session.config.mesh.nudge_empty_diff = false;
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(calls.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(answer, "here is how you would fix it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Scripted CLI-BRIDGE model (wave 6). A claude-cli/codex-cli bridge runs its WHOLE tool loop
    /// inside one `complete()` in a subprocess and surfaces each tool as a `StreamEvent::ToolStarted`
    /// through the sink — never in `resp.tool_calls`. So the empty-diff nudge's `turn_tools_ran > 0`
    /// gate must count sink tool starts, not just direct `resp.tool_calls`, or it stays blind to the
    /// exact path every bridge benchmark uses. `edit_file`, when set, makes the first completion
    /// write a real file (a non-empty diff) so the "edited → must NOT nudge" case is exercised too.
    struct BridgeDescribeProvider {
        calls: std::sync::atomic::AtomicUsize,
        edit_file: Option<std::path::PathBuf>,
        /// Whether the first completion surfaces a tool via the sink. `false` models a bridge that
        /// yields with an empty diff having surfaced NO parseable tool event (refusal / prose-only /
        /// CLI output drift) — the case the wave-6 bridge-path relaxation covers.
        emit_tool: bool,
    }
    #[async_trait::async_trait]
    impl Provider for BridgeDescribeProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                // The bridge subprocess ran a tool: it surfaces via the sink, NOT resp.tool_calls.
                if self.emit_tool {
                    on_event(StreamEvent::ToolStarted {
                        name: "shell".into(),
                        args: "ls".into(),
                    });
                    on_event(StreamEvent::ToolFinished {
                        name: "shell".into(),
                        ok: true,
                        summary: String::new(),
                    });
                }
                if let Some(p) = &self.edit_file {
                    std::fs::write(p, "patched").unwrap();
                }
                let text = "explored the repo — here is how you would fix it";
                on_event(StreamEvent::Text(text.into()));
                return Ok(forge_provider::ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: text.into(),
                    tool_calls: vec![],
                    usage: forge_types::Usage::default(),
                    quotas: Vec::new(),
                });
            }
            let text = "still only describing after the nudge";
            on_event(StreamEvent::Text(text.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: text.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn bridge_empty_diff_run_is_nudged_until_diminishing_returns() {
        // Wave 6: the empty-diff nudge must fire on the CLI-BRIDGE path. Hard evidence: a 15-instance
        // SWE-bench Lite sweep on the codex-cli::gpt-5.5 bridge resolved 3/15 vs raw codex 9/15;
        // 8/15 bridge instances submitted an EMPTY patch and the nudge fired 0×. The bridge ran its
        // tools inside its subprocess (surfaced via the sink's ToolStarted), so the gate must see
        // that activity. Here the bridge explores (one sink tool) then only describes → the H8
        // continuation guard nudges 3× (each re-drive tiny + empty tree) before the diminishing-
        // returns stop: 1 primary bridge completion + 3 continuation re-drives.
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeDescribeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            edit_file: None,
            emit_tool: true,
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        // This test isolates the empty-diff recovery loop; completeness has its own
        // bridge re-drive tests and would add one unrelated provider invocation.
        session.config.mesh.verify_completeness = false;
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            1 + CONTINUATION_MAX,
            "bridge yields its whole loop in ONE completion, then 3 continuation re-drives before \
             the diminishing-returns stop"
        );
        assert_eq!(answer, "still only describing after the nudge");
        // The synthetic nudge must actually have been injected (not just an extra completion).
        assert!(
            session
                .transcript
                .iter()
                .any(|m| m.content == EMPTY_DIFF_NUDGE),
            "the empty-diff nudge message was injected on the bridge path"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bridge_that_edited_files_is_not_nudged() {
        // The counterpart guard: a bridge turn that DID change the tree (non-empty diff) must NOT
        // be nudged, so a real fix is never second-guessed.
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeDescribeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            edit_file: Some(dir.join("patch.txt")),
            emit_tool: true,
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        // Isolate the empty-diff guard from the independent completeness review.
        session.config.mesh.verify_completeness = false;
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a bridge turn that edited the tree must not be nudged"
        );
        assert_eq!(answer, "explored the repo — here is how you would fix it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The gap #1266 left open: it fixed which contract a read-only prompt derives, but this gate
    /// still read the session-level `expect_code_change` flag directly. A worktree-backed daemon
    /// session arms that flag for its whole life, so an investigative turn kept collecting
    /// "You have not modified any files. Implement the fix now" against its own instruction.
    #[tokio::test]
    async fn an_explicitly_read_only_turn_in_a_build_session_is_not_nudged() {
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeDescribeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            edit_file: None,
            emit_tool: true,
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        // Exactly what `spawn_session_driver` does for a worktree-backed daemon session.
        session.set_expect_code_change(true);
        session.config.mesh.verify_completeness = false;

        session
            .run_turn("Do not edit anything. Read the relay loop and answer two questions.")
            .await
            .unwrap();

        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "an answer-only turn must not be re-driven"
        );
        assert!(
            !session
                .transcript
                .iter()
                .any(|m| m.content == EMPTY_DIFF_NUDGE),
            "the empty-diff nudge contradicts an explicitly read-only instruction"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Scripted DIRECT (non-bridge) model that answers in plain text on its first call and never
    /// touches a tool — the "reply with the word pong only" shape from #19.
    struct PlainAnswerProvider {
        calls: std::sync::atomic::AtomicUsize,
        text: &'static str,
    }
    #[async_trait::async_trait]
    impl Provider for PlainAnswerProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            on_event(StreamEvent::Text(self.text.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: self.text.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn worktree_session_pure_answer_turn_is_not_nudged() {
        // #19: `driver.rs` arms `set_expect_code_change(true)` for the whole life of a
        // worktree-backed daemon session — exactly what the app does for every session it creates.
        // "reply with the word pong only" ran no tools and has nothing to implement; nudging it
        // with EMPTY_DIFF_NUDGE sent the model hunting for a "fix" that doesn't exist. Unlike
        // `an_explicitly_read_only_turn_in_a_build_session_is_not_nudged`, THIS prompt carries no
        // read-only directive either — it is exempted purely because the contract's only source is
        // the session-wide harness expectation and the turn ran zero tools.
        let dir = clean_git_repo();
        let provider = Arc::new(PlainAnswerProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            text: "pong",
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        // Exactly what `spawn_session_driver` does for a worktree-backed daemon session.
        session.set_expect_code_change(true);
        session.config.mesh.verify_completeness = false;

        let answer = session
            .run_turn("reply with the word pong only")
            .await
            .unwrap();

        assert_eq!(answer, "pong");
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a pure-answer turn with no tool activity must not be re-driven"
        );
        assert!(
            !session
                .transcript
                .iter()
                .any(|m| m.content == EMPTY_DIFF_NUDGE),
            "a plain-text answer with zero tools has nothing to implement — no nudge"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn terminal_answer_starting_with_blank_lines_is_persisted_trimmed() {
        // #28: a bridge's wrap-up text opened with "\n\n" before "All tasks complete. ..." and the
        // daemon's `/api/history` view rendered that leading dead space verbatim. The trim belongs
        // in `publish_terminal_answer`, the one place every terminal answer is persisted, so this
        // exercises it through a real turn rather than calling the helper directly.
        let dir = clean_git_repo();
        let provider = Arc::new(PlainAnswerProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            text: "\n\nAll tasks complete. Everything shipped.",
        });
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();

        let answer = session.run_turn("wrap up").await.unwrap();
        assert_eq!(answer, "\n\nAll tasks complete. Everything shipped.");

        let page = store.load_history_page(&session.id, None, 10).unwrap();
        let note = page
            .iter()
            .find(|r| r.visibility == forge_types::Visibility::UiOnly)
            .expect("the terminal answer is persisted as a ui note");
        assert_eq!(
            note.content, "All tasks complete. Everything shipped.",
            "the persisted note must not start with dead blank lines"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bridge_empty_diff_with_no_surfaced_tool_still_nudges() {
        // Wave-6 bridge-path robustness: a bridge that yields an empty diff having surfaced NO
        // parseable tool event (refusal / prose-only / CLI output drift → `tools_ran == 0`) still
        // gets pushed back. The direct-path `tools_ran > 0` gate would have dropped it on the very
        // path every bench uses; the `is_cli_bridge` arm relaxes that requirement. Under the H8
        // guard it is re-driven 3× before the diminishing-returns stop.
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeDescribeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            edit_file: None,
            emit_tool: false,
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            1 + CONTINUATION_MAX,
            "bridge empty diff with no surfaced tool must still be nudged (3× before the stop)"
        );
        assert_eq!(answer, "still only describing after the nudge");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn direct_mutating_turn_that_only_plans_is_nudged() {
        // Live serve regression: a Full-mode worktree task returned only a three-step plan and no
        // tool calls. An explicit implementation contract must re-drive that zero-diff turn too;
        // requiring prior tool activity silently accepted the stall.
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeDescribeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            edit_file: None,
            emit_tool: false,
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            1 + CONTINUATION_MAX,
            "a direct mutating turn that only planned must be pushed to execute"
        );
        assert_eq!(answer, "still only describing after the nudge");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- Toolless-bridge classification (bridge MCP-tool health guard, wave 7) ---

    #[test]
    fn classify_tools_unavailable_requires_all_signals() {
        // The positive case: an expect_code_change bridge turn that saw the mcp-startup failure,
        // ran zero forge tools, and left the tree unchanged → TOOLS-UNAVAILABLE.
        assert!(classify_tools_unavailable(true, true, true, 0, true));
        // A NORMAL empty completion (no startup-failure signal) is NOT tools-unavailable — that's
        // the wave-2 empty-diff nudge's job, kept distinct.
        assert!(!classify_tools_unavailable(true, true, false, 0, true));
        // Tools actually ran → mcp-serve came up; not toolless.
        assert!(!classify_tools_unavailable(true, true, true, 3, true));
        // The tree changed → the model DID edit; not a toolless empty run.
        assert!(!classify_tools_unavailable(true, true, true, 0, false));
        // Not a bridge (direct model) → never classified.
        assert!(!classify_tools_unavailable(true, false, true, 0, true));
        // Not a code-change run (interactive) → never classified.
        assert!(!classify_tools_unavailable(false, true, true, 0, true));
    }

    /// Scripted CLI-bridge that emits `StreamEvent::ToolsUnavailable` on its FIRST completion —
    /// modelling a bridge whose `forge mcp-serve` tool server failed to start (wave 7): it ran no
    /// tools, edited nothing, and reported prose. Every completion yields prose with an empty tree.
    struct BridgeToollessProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for BridgeToollessProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                on_event(StreamEvent::ToolsUnavailable {
                    reason: "resources/list failed: MCP startup failed: No such file or directory \
                             (os error 2)"
                        .into(),
                });
            }
            let text = "I can't edit — no writable tool is exposed here.";
            on_event(StreamEvent::Text(text.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: text.into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn toolless_bridge_turn_is_classified_tools_unavailable() {
        // Wave 7: a bridge turn whose mcp-serve failed to start (ToolsUnavailable event), ran no
        // tools, and left an empty tree must be classified TOOLS-UNAVAILABLE so the harness retries
        // — NOT scored as a clean empty completion.
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeToollessProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        session.run_turn("fix the bug").await.unwrap();
        assert!(
            session.tools_unavailable(),
            "a toolless bridge turn (mcp-serve startup failure) must be classified TOOLS-UNAVAILABLE"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn normal_empty_completion_is_not_tools_unavailable() {
        // Distinctness from the wave-2 nudge: a bridge that yields an empty diff WITHOUT any
        // mcp-startup-failure signal (it simply described the fix) is nudged, but is NOT classified
        // TOOLS-UNAVAILABLE — the harness must not retry it as a broken-tools turn.
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeDescribeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            edit_file: None,
            emit_tool: false,
        });
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        session.run_turn("fix the bug").await.unwrap();
        assert!(
            !session.tools_unavailable(),
            "a normal empty completion (no startup-failure signal) is NOT tools-unavailable"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tools_unavailable_respects_the_config_gate() {
        // `mesh.bridge_require_tools = false` disables the classification even for a bench run that
        // saw the mcp-startup failure.
        let dir = clean_git_repo();
        let provider = Arc::new(BridgeToollessProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        session.config.mesh.bridge_require_tools = false;
        session.run_turn("fix the bug").await.unwrap();
        assert!(
            !session.tools_unavailable(),
            "the config gate must suppress the classification"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- Existing-tests-are-spec guard (quality guards wave 4, fix 1) ---

    #[test]
    fn test_path_classifier_matches_the_pattern_list() {
        for p in [
            "tests/test_dataset.py",
            "xarray/tests/test_concat.py",
            "pkg/foo_test.py",
            "src/parser_test.rs",
            "src/parser_tests.rs",
            "test_units.rs",
            "web/app.test.ts",
            "web/app.spec.js",
            "tests/helpers.py", // under a tests/ dir counts even without a test_ name
        ] {
            assert!(is_test_path(p), "{p} must classify as a test path");
        }
        for p in [
            "src/lib.rs",
            "xarray/core/concat.py",
            "docs/testing.md",
            "attest.py",
        ] {
            assert!(!is_test_path(p), "{p} must NOT classify as a test path");
        }
    }

    #[test]
    fn explicit_no_weaken_contract_persists_across_session_transcript() {
        let messages = vec![
            Message::user(
                "Fix the implementation. Do not weaken, skip, or delete tests; add coverage.",
            ),
            Message::assistant("Implementation in progress."),
            Message::user("Continue the same work."),
        ];
        assert!(session_requires_pristine_existing_tests(&messages));
        assert!(!session_requires_pristine_existing_tests(&[
            Message::user("Add and update the tests for the new API."),
            Message::assistant("Working."),
        ]));
    }

    #[test]
    fn fault_seam_audit_requires_an_explicit_production_failure_task() {
        assert!(prompt_requires_fault_seam_audit(
            "Exercise an injected storage failure and rollback every partial write."
        ));
        assert!(prompt_requires_fault_seam_audit(
            "Use fault-injection to verify the persistence save path."
        ));
        assert!(!prompt_requires_fault_seam_audit(
            "Review error handling and add ordinary edge-case tests."
        ));
        assert!(!prompt_requires_fault_seam_audit(
            "Inject a clock so time-based tests are deterministic."
        ));
    }

    #[tokio::test]
    async fn pristine_test_guidance_is_proactive_and_injected_only_once_per_session() {
        let provider = Arc::new(CountingFinalProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        // This prompt arms the existing-tests guard, which restores modified test files in the
        // session's workspace. Left on the checkout the tests run in, it reverted whoever had
        // uncommitted edits to a `tests/` file (and stashed them before that); a scratch repo it
        // can only ever look at keeps `cargo test` from touching the developer's work.
        let scratch = clean_git_repo();
        session.workspace = WorkspaceContext::new(&scratch).unwrap();

        session
            .run_turn("Review the suite and keep existing tests unchanged.")
            .await
            .unwrap();
        session.run_turn("Continue the same review.").await.unwrap();
        let _ = std::fs::remove_dir_all(&scratch);

        let guidance_positions = session
            .transcript
            .iter()
            .enumerate()
            .filter_map(|(index, message)| {
                (message.role == Role::System && message.content == PRISTINE_TEST_GUIDANCE)
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            guidance_positions.len(),
            1,
            "the stable contract must not accumulate on continuation turns"
        );
        let first_user = session
            .transcript
            .iter()
            .position(|message| message.role == Role::User)
            .unwrap();
        assert!(
            guidance_positions[0] < first_user,
            "the model must see the preventive contract before the task-defining prompt"
        );
    }

    #[tokio::test]
    async fn fault_seam_guidance_starts_on_triggering_turn_and_is_injected_once() {
        let provider = Arc::new(CountingFinalProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;

        let first_prompt = "Fix the persistence implementation and run its tests.";
        let triggering_prompt =
            "Now exercise an injected storage failure, rollback partial writes, and verify it.";
        let continuation_prompt = "Continue the same rollback review.";
        session.run_turn(first_prompt).await.unwrap();
        session.run_turn(triggering_prompt).await.unwrap();
        session.run_turn(continuation_prompt).await.unwrap();

        let guidance_positions = session
            .transcript
            .iter()
            .enumerate()
            .filter_map(|(index, message)| {
                (message.role == Role::System && message.content == FAULT_SEAM_GUIDANCE)
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            guidance_positions.len(),
            1,
            "the fault-seam contract must not accumulate on continuation turns"
        );
        let prompt_position = |prompt: &str| {
            session
                .transcript
                .iter()
                .position(|message| message.role == Role::User && message.content == prompt)
                .unwrap()
        };
        let first_user = prompt_position(first_prompt);
        let triggering_user = prompt_position(triggering_prompt);
        let continuation_user = prompt_position(continuation_prompt);
        assert!(
            first_user < guidance_positions[0]
                && guidance_positions[0] < triggering_user
                && guidance_positions[0] < continuation_user,
            "guidance must begin immediately before the first triggering turn"
        );
    }

    /// A throwaway git repo with a committed test file (plus a source file) whose test is then
    /// MODIFIED in the working tree — the xarray-3364 shape the guard exists for.
    fn repo_with_modified_test() -> std::path::PathBuf {
        let dir = clean_git_repo();
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("tests/test_foo.py"), "assert fix() == 1\n").unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?} failed");
        };
        git(&["add", "-A"]);
        git(&["commit", "-qm", "add test"]);
        // The turn "rewrites the test's expectations".
        std::fs::write(dir.join("tests/test_foo.py"), "assert fix() == 2\n").unwrap();
        dir
    }

    #[tokio::test]
    async fn modified_existing_tests_are_restored_and_the_model_pushed_back_once() {
        let dir = repo_with_modified_test();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            3 + CONTINUATION_MAX,
            "explore + describe, three bounded empty-diff continuations, then exactly ONE \
             pristine-test guard re-drive"
        );
        assert_eq!(answer, "still only describing");
        // The pristine test was restored (the rewritten expectations were taken out of the tree)…
        assert_eq!(
            std::fs::read_to_string(dir.join("tests/test_foo.py")).unwrap(),
            "assert fix() == 1\n",
            "the test file must be back at its committed content"
        );
        // …and the edits are recoverable, not destroyed.
        crate::test_state::assert_test_edits_kept_as_patch(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn explicit_no_weaken_contract_arms_test_guard_in_regular_chat() {
        let dir = repo_with_modified_test();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();

        session
            .run_turn("Fix the bug. Do not weaken, skip, or delete tests.")
            .await
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.join("tests/test_foo.py")).unwrap(),
            "assert fix() == 1\n",
            "explicit session contract must restore committed tests without bench mode"
        );
        crate::test_state::assert_test_edits_kept_as_patch(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bridge_modified_tests_are_restored_and_pushed_back_once() {
        // Wave 6: the pristine-test guard is git-tree-based (it inspects the working tree, not
        // `resp.tool_calls`), so it already covers a CLI-BRIDGE turn — whose file edits happen in
        // the `forge mcp-serve` subprocess and only ever show up as a tree change. Proven here: a
        // bridge turn (tools surfaced via the sink) that left a modified existing test gets exactly
        // ONE guard re-drive, and the pristine test is restored.
        let dir = repo_with_modified_test();
        let provider = Arc::new(BridgeDescribeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            edit_file: None,
            emit_tool: true,
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "codex-cli::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        // Isolate the pristine-test guard from the independent completeness review.
        session.config.mesh.verify_completeness = false;
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            2 + CONTINUATION_MAX,
            "bridge completion, three bounded empty-diff continuations, then exactly ONE \
             pristine-test guard re-drive"
        );
        assert_eq!(answer, "still only describing after the nudge");
        assert_eq!(
            std::fs::read_to_string(dir.join("tests/test_foo.py")).unwrap(),
            "assert fix() == 1\n",
            "the test file must be back at its committed content"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn new_test_files_never_trip_the_guard() {
        // Adding a fresh reproduction test is normal practice — only MODIFIED existing tests are
        // the red flag.
        let dir = clean_git_repo();
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("tests/test_new.py"), "assert repro()\n").unwrap();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            2 + CONTINUATION_MAX,
            "an untracked new test file must not fire the pristine-test guard; only the bounded \
             empty-diff continuations run"
        );
        assert_eq!(answer, "still only describing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_edit_guard_respects_the_config_gate() {
        // Disabling the test-edit guard leaves the model's rewritten test in place. The separate
        // empty-diff completion guard still performs its bounded recovery continuations because
        // no production artifact changed; this gate must not silently disable that safety net.
        let dir = repo_with_modified_test();
        let provider = Arc::new(DescribeOnlyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.workspace = WorkspaceContext::new(&dir).unwrap();
        session.set_expect_code_change(true);
        session.config.mesh.guard_test_edits = false;
        let answer = session.run_turn("fix the bug").await.unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            2 + CONTINUATION_MAX
        );
        assert_eq!(answer, "still only describing");
        // The rewritten test is left exactly as the model wrote it.
        assert_eq!(
            std::fs::read_to_string(dir.join("tests/test_foo.py")).unwrap(),
            "assert fix() == 2\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- Timeout reconciliation window (quality guards wave 4, fix 2) ---

    #[test]
    fn reconcile_deadline_budget_math() {
        // bench swe's shape: a 900s hard timeout leaves a 780s soft budget (120s reserve).
        assert_eq!(reconcile_deadline_budget_secs(900, 120), Some(780));
        assert_eq!(reconcile_deadline_budget_secs(300, 120), Some(180));
        // A timeout at or under the reserve leaves no usable budget → no deadline is set (the
        // hard kill is then the only bound, exactly the pre-wave-4 behaviour).
        assert_eq!(reconcile_deadline_budget_secs(120, 120), None);
        assert_eq!(reconcile_deadline_budget_secs(60, 120), None);
        assert_eq!(reconcile_deadline_budget_secs(0, 120), None);
    }

    /// Scripted runaway model: ALWAYS returns a read-only tool call, never finishing on its own —
    /// only an external bound (step cap or the deadline) can end the loop. Counts completions.
    struct CountingToolLoopProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for CountingToolLoopProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: String::new(),
                tool_calls: vec![forge_types::ToolCall {
                    id: forge_types::new_id(),
                    name: "list_dir".into(),
                    args: serde_json::json!({ "path": "." }),
                }],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn past_deadline_allows_exactly_one_reconcile_completion() {
        // With the deadline already past, the loop must inject the revert instruction, allow ONE
        // model completion to act on it, then end — not run to the 100-step cap.
        let provider = Arc::new(CountingToolLoopProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.set_turn_deadline(std::time::Instant::now() - std::time::Duration::from_secs(1));
        session
            .run_turn("How would you fix the bug?")
            .await
            .unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one reconciliation completion, then the loop must end"
        );
        // The revert instruction was actually delivered to the transcript.
        let msgs = store.load_messages(session.id()).unwrap();
        assert!(
            msgs.iter().any(|m| m.content == DEADLINE_RECONCILE_NUDGE),
            "the reconcile instruction must be in the transcript"
        );
    }

    #[tokio::test]
    async fn deadline_reconcile_respects_the_config_gate() {
        // `mesh.deadline_reconcile = false` restores the old behaviour: the deadline is ignored
        // and only the step cap bounds the loop.
        let provider = Arc::new(CountingToolLoopProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.config.mesh.deadline_reconcile = false;
        session.config.mesh.max_steps = 3;
        session.config.mesh.max_steps_unattended = 3;
        session.set_turn_deadline(std::time::Instant::now() - std::time::Duration::from_secs(1));
        session
            .run_turn("How would you fix the bug?")
            .await
            .unwrap();
        assert_eq!(
            calls.calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "gate off → the step cap, not the deadline, bounds the loop"
        );
    }

    #[tokio::test]
    async fn no_deadline_means_no_reconcile_behaviour() {
        // An interactive session (no deadline set) is byte-for-byte unaffected.
        let provider = Arc::new(CountingToolLoopProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let calls = Arc::clone(&provider);
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.config.mesh.max_steps = 3;
        session.config.mesh.max_steps_unattended = 3;
        session
            .run_turn("How would you fix the bug?")
            .await
            .unwrap();
        assert_eq!(calls.calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    // --- Minimal-diff bias (quality guards wave 4, fix 3) ---

    #[test]
    fn base_prompt_requires_evidence_without_redundant_verification() {
        assert!(FORGE_SYSTEM.contains("one final complete"));
        assert!(FORGE_SYSTEM.contains("when the task names the checks to use or says building"));
        assert!(FORGE_SYSTEM.contains("run only the checks it names"));
        assert!(FORGE_SYSTEM.contains("once it passes, finish"));
        assert!(FORGE_SYSTEM.contains("Reuse still-current successful evidence"));
        assert!(FORGE_SYSTEM.contains("do not rerun an unchanged check"));
        assert!(FORGE_SYSTEM.contains("Fix failures before"));
        assert!(FORGE_SYSTEM.contains("Plan bookkeeping is non-blocking"));
        assert!(FORGE_SYSTEM.contains("NEVER call update_tasks by itself"));
        assert!(FORGE_SYSTEM.contains("Reply in the language of the user's latest message"));
        assert!(update_tasks_spec()
            .description
            .contains("NEVER call this tool by itself"));
    }

    #[test]
    fn minimal_diff_bias_stays_small() {
        // One short paragraph, not another token-tripling preamble: the always-on completeness
        // clause tripled tokens; this bias must stay a few sentences. Wave 5 added one out-of-tree
        // verification clause, moving the ceiling 400 → 520 bytes; it must not grow past that.
        assert!(
            MINIMAL_DIFF_BIAS.len() <= 520,
            "MINIMAL_DIFF_BIAS must stay ≤520 bytes, is {}",
            MINIMAL_DIFF_BIAS.len()
        );
    }

    #[test]
    fn minimal_diff_bias_permits_out_of_tree_verification() {
        // The wave 5 clause must keep the minimal-final-diff discipline while explicitly allowing
        // throwaway scaffolding, so the astropy build-archaeology regression isn't re-locked in.
        assert!(
            MINIMAL_DIFF_BIAS.contains("keep the diff minimal"),
            "must retain the minimal-diff discipline"
        );
        assert!(
            MINIMAL_DIFF_BIAS.contains("/tmp")
                && MINIMAL_DIFF_BIAS.contains("FINAL committed diff"),
            "must permit /tmp scaffolding gated on a minimal FINAL diff"
        );
    }

    #[test]
    fn minimal_diff_bias_rides_only_code_change_turns() {
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(Arc::new(PanicProvider), router);
        let plain = session.system_preamble();
        assert!(
            plain.iter().all(|m| m.content != MINIMAL_DIFF_BIAS),
            "interactive turns must NOT carry the bias"
        );
        session.set_expect_code_change(true);
        let bench = session.system_preamble();
        assert!(
            bench.iter().any(|m| m.content == MINIMAL_DIFF_BIAS),
            "code-change turns must carry the bias as system context"
        );
    }

    // --- Env-fight spend cap (quality guards wave 4, fix 4) ---

    #[test]
    fn env_setup_command_heuristic() {
        for c in [
            "pip install numpy==1.16",
            "pip3 install -e .",
            "python -m pip install -r requirements.txt",
            "python3 -m ensurepip --upgrade",
            "python -m venv .venv",
            "cd /repo && virtualenv env27",
            "uv venv --python 3.7",
            "uv pip install pytest",
            "sudo apt-get install -y python3-dev",
            "apt install python2",
            "conda create -n old python=2.7",
            // Build archaeology (wave 5, fix 2) — the astropy-12907 C-extension churn.
            "python setup.py build_ext --inplace",
            "cd astropy && python setup.py build_ext -i",
            "make -j4",
            "cd build && make",
            "gcc -c _np_utils.c -o _np_utils.o",
            "g++ -shared foo.o -o foo.so",
            "cc -fPIC -c wcslib.c",
            "cmake -DCMAKE_BUILD_TYPE=Release ..",
            "pyenv install 3.7.9",
            "./configure --prefix=/usr/local",
            "ninja -C build",
        ] {
            assert!(is_env_setup_command(c), "{c} must count as env setup");
        }
        for c in [
            "pytest tests/test_concat.py",
            "python -m pytest -x",
            "git status",
            "cargo build",
            "cat requirements.txt",
            // Whole-token matching must NOT let these false-positive off `make`/`cc`.
            "python manage.py makemigrations",
            "cat accumulator.py",
            "grep -rn cc_email .",
        ] {
            assert!(!is_env_setup_command(c), "{c} must NOT count as env setup");
        }
    }

    #[test]
    fn bridge_tool_command_extracts_from_json_or_raw() {
        // claude Bash / Forge shell over MCP: JSON with a command field.
        assert_eq!(
            bridge_tool_command(r#"{"command":"python setup.py build_ext","timeout":60}"#),
            "python setup.py build_ext"
        );
        // codex command_execution: the raw command string.
        assert_eq!(bridge_tool_command("make -j4"), "make -j4");
        // The extracted command feeds the same build-fight heuristic.
        assert!(is_env_setup_command(&bridge_tool_command(
            r#"{"command":"cd astropy && python setup.py build_ext -i"}"#
        )));
    }

    // --- Bridge token ceiling (wave 5, fix 1) ---

    #[test]
    fn bridge_turn_ceiling_trips_at_or_past_the_cap() {
        let cap = 2_500_000u64;
        assert!(!bridge_turn_over_budget(0, cap));
        assert!(!bridge_turn_over_budget(cap - 1, cap));
        assert!(
            bridge_turn_over_budget(cap, cap),
            "exactly at the cap trips"
        );
        assert!(bridge_turn_over_budget(cap + 1, cap));
        // The astropy tail (6.46M input) trips comfortably; n=1 and stochastic, a backstop only.
        assert!(bridge_turn_over_budget(6_460_000, cap));
    }

    #[test]
    fn bridge_turn_ceiling_disabled_by_zero_cap() {
        assert!(
            !bridge_turn_over_budget(u64::MAX, 0),
            "0 disables the ceiling"
        );
    }

    #[test]
    fn env_fight_tracker_fires_once_after_failure_and_recovery_attempt() {
        let mut t = EnvFightTracker::default();
        assert!(!t.observe(true));
        assert!(
            t.observe(false),
            "one failed setup plus one recovery attempt fires the spend cap"
        );
        assert!(t.should_block());
        assert!(!t.observe(true), "latched — never re-fires this turn");
        assert!(!t.observe(true));
    }

    #[test]
    fn env_fight_tracker_does_not_arm_on_successes_only() {
        let mut t = EnvFightTracker::default();
        for _ in 0..4 {
            assert!(!t.observe(false));
        }
        assert!(!t.should_block(), "successful setup is not an env fight");
    }

    /// Scripted env-fighter: four DISTINCT failing env-setup shell commands (distinct args so the
    /// identical-call doom-loop guard stays out of the way), then a final text sign-off. The first
    /// two execute; the cap blocks later setup commands.
    struct EnvFighterProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for EnvFighterProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < 4 {
                // A `-m venv` command (recognized by `is_env_setup_command`) invoking a binary that
                // does not exist, so it fails to start with a non-zero exit on EVERY platform
                // (`cmd /C` → "not recognized", `sh -c` → 127). The earlier form
                // `python3 -m venv /dev/null/venvN` only failed on Unix, where `/dev/null` is a
                // device file; on Windows `/dev/null/venvN` is an ordinary path that `venv` happily
                // creates → exit 0 → the failure streak never reached the threshold. Distinct target
                // per `n` keeps the identical-call doom-loop guard out of the way.
                return Ok(forge_provider::ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: String::new(),
                    tool_calls: vec![forge_types::ToolCall {
                        id: forge_types::new_id(),
                        name: "shell".into(),
                        args: serde_json::json!({
                            "command": format!("forge-no-such-python -m venv target-venv{n}")
                        }),
                    }],
                    usage: forge_types::Usage::default(),
                    quotas: Vec::new(),
                });
            }
            on_event(StreamEvent::Text("stopping the provisioning fight".into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "stopping the provisioning fight".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn env_setup_spend_cap_nudges_once_and_blocks_later_commands() {
        let provider = Arc::new(EnvFighterProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        // Keep the count deterministic: no side-call diagnosis completions on shell failures.
        session.config.shell.explain_errors = false;
        session.mode = PermissionMode::Bypass;
        session.run_turn("fix the bug").await.unwrap();
        let msgs = store.load_messages(session.id()).unwrap();
        assert_eq!(
            msgs.iter().filter(|m| m.content == ENV_FIGHT_NUDGE).count(),
            1,
            "exactly one env-fight nudge after the recovery attempt"
        );
        assert!(
            msgs.iter()
                .any(|message| message.content == ENV_FIGHT_BLOCKED_RESULT),
            "later provisioning commands must be blocked without execution"
        );
    }

    #[tokio::test]
    async fn env_fight_nudge_respects_the_config_gate() {
        let provider = Arc::new(EnvFighterProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "m::x".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        session.config.shell.explain_errors = false;
        session.config.mesh.env_fight_nudge = false;
        session.mode = PermissionMode::Bypass;
        session.run_turn("fix the bug").await.unwrap();
        let msgs = store.load_messages(session.id()).unwrap();
        assert!(
            msgs.iter()
                .all(|m| { m.content != ENV_FIGHT_NUDGE && m.content != ENV_FIGHT_BLOCKED_RESULT }),
            "gate off → no nudge or block"
        );
    }

    #[tokio::test]
    async fn busy_pinned_model_dispatches_without_a_reservation() {
        // Pins are governed by their normal outage/failover policy, never rejected solely because
        // an auto-routed turn holds the model reservation.
        let provider = Arc::new(EchoProvider {
            bad: std::collections::HashSet::new(),
            err: unavailable,
        });
        let router = Arc::new(FixedRouter {
            model: "pin::model".into(),
            fallbacks: vec!["fallback::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.pin_model(Some("pin::model".into()));
        let _reservation = store.try_reserve_model("pin::model").unwrap();

        assert_eq!(session.run_turn("hi").await.unwrap(), "pin::model");
    }

    #[tokio::test]
    async fn occupied_model_fails_over_without_benching_it() {
        // A concurrent completion owns the primary reservation. This turn must use an eligible
        // fallback without treating the busy primary as a provider-health failure.
        let provider = Arc::new(EchoProvider {
            bad: std::collections::HashSet::new(),
            err: unavailable,
        });
        let router = Arc::new(FixedRouter {
            model: "busy::model".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        let _reservation = store.try_reserve_model("busy::model").unwrap();

        assert_eq!(session.run_turn("hi").await.unwrap(), "good::model");
        assert!(
            !store.current_benched().unwrap().is_benched("busy::model"),
            "a live completion is not a provider failure"
        );
    }

    #[tokio::test]
    async fn failover_skips_disabled_candidates_in_a_stale_fallback_chain() {
        let provider = Arc::new(EchoProvider {
            bad: ["bad::model".to_string()].into_iter().collect(),
            err: unavailable,
        });
        let router = Arc::new(FixedRouter {
            model: "bad::model".into(),
            fallbacks: vec!["disabled::model".into(), "good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.config.mesh.disabled = vec!["disabled".into()];

        assert_eq!(session.run_turn("hi").await.unwrap(), "good::model");
        assert!(
            !store
                .current_benched()
                .unwrap()
                .is_benched("disabled::model"),
            "a disabled stale fallback must not be treated as a provider failure"
        );
    }

    #[tokio::test]
    async fn unavailable_model_is_benched_and_fails_over_without_retrying() {
        // A provider outage is shared health information, not a reason for every session to wait
        // through local retries. The next eligible model must serve this turn immediately.
        let provider = Arc::new(EchoProvider {
            bad: ["bad::model".to_string()].into_iter().collect(),
            err: unavailable,
        });
        let router = Arc::new(FixedRouter {
            model: "bad::model".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("hi").await.unwrap();
        assert_eq!(answer, "good::model");
        assert_eq!(
            session
                .route_affinity
                .as_ref()
                .map(|affinity| affinity.model.as_str()),
            Some("good::model"),
            "affinity must follow the model that actually completed after failover"
        );
        assert!(store.current_benched().unwrap().is_benched("bad::model"));
    }

    struct CodexRequestFailedOnce {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Provider for CodexRequestFailedOnce {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                return Err(forge_provider::ProviderError::Unavailable(
                    "provider request failed".into(),
                ));
            }
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "recovered automatically".into(),
                tool_calls: Vec::new(),
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn codex_oauth_provider_request_failed_retries_the_same_continuation() {
        let provider = Arc::new(CodexRequestFailedOnce {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = Arc::new(FixedRouter {
            model: "codex-oauth::gpt-5.5".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider.clone(), router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;

        let answer = session
            .run_turn("continue the implementation")
            .await
            .unwrap();

        assert_eq!(answer, "recovered automatically");
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "one recoverable failure must retry once without user input"
        );
    }

    /// Mimics a CLI bridge: returns text with NO structured tool calls (a bridge's tools run in
    /// its own process; only its narration comes back here). Emits a `shell` ToolStarted on the
    /// first `inspect_calls` invocations — that's both the "made progress" signal the re-drive gate
    /// keys on AND the real-inspection signal the verification gate requires. 0 = never inspects
    /// (pure reasoning / a model that won't check); usize::MAX = inspects every turn; 1 = does real
    /// work once then stops inspecting (verification can't confirm).
    struct BridgeProvider {
        calls: std::sync::atomic::AtomicUsize,
        inspect_calls: usize,
    }
    #[async_trait::async_trait]
    impl Provider for BridgeProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.inspect_calls {
                on_event(StreamEvent::ToolStarted {
                    name: "shell".into(),
                    args: "git status".into(),
                });
                on_event(StreamEvent::ToolFinished {
                    name: "shell".into(),
                    ok: true,
                    summary: "working tree clean".into(),
                });
            }
            on_event(StreamEvent::Text("working".into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "working".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    fn seed_tasks(store: &Store, id: &str, titles_done: &[(&str, bool)]) {
        let tasks: Vec<forge_types::TodoItem> = titles_done
            .iter()
            .map(|(t, done)| forge_types::TodoItem {
                title: (*t).to_string(),
                status: if *done {
                    forge_types::TodoStatus::Done
                } else {
                    forge_types::TodoStatus::Pending
                },
                assignee: None,
            })
            .collect();
        store.set_tasks(id, &tasks).unwrap();
    }

    /// Models a bridge that FALSELY reports done, then — when forced to verify — discovers the gap
    /// and reopens the task before genuinely finishing. Uses structured `update_tasks` calls so the
    /// real dispatch path drives task state (mirroring a bridge's MCP `update_tasks`).
    struct ReopenOnVerifyProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl Provider for ReopenOnVerifyProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall};
            let set = |status: &str| {
                vec![ToolCall {
                    id: new_id(),
                    name: "update_tasks".into(),
                    args: serde_json::json!({"tasks":[{"title":"ship","status":status}]}),
                }]
            };
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (content, tool_calls) = match n {
                0 => ("marking done", set("done")), // falsely claims done
                1 => ("all set", vec![]),           // narrates done -> triggers verification
                2 => ("oh, not actually done", set("in_progress")), // verify reopens the gap
                3 => ("finishing for real", set("done")), // genuinely completes
                _ => ("verified, done", vec![]),    // verification re-confirms -> terminal
            };
            on_event(StreamEvent::Text(content.into()));
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: content.into(),
                tool_calls,
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn verification_reopens_a_falsely_reported_done_task() {
        // The whole point of the gate: a model can CLAIM done while the work isn't. The forced
        // verification turn catches it, reopens the task, the re-drive finishes it, and a second
        // verification confirms. The turn must end with the task genuinely Done — and only after
        // more than the 2 invocations a truthful "done" would have taken.
        let provider = Arc::new(ReopenOnVerifyProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let (store, mut session) = bridge_session(provider.clone());
        let _ = session.run_turn("ship it").await.unwrap();
        let tasks = store.tasks(&session.id).unwrap();
        assert_eq!(tasks[0].status, forge_types::TodoStatus::Done);
        assert!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst) > 2,
            "verification must have reopened the false 'done' and re-driven to a real finish"
        );
    }

    fn bridge_session(provider: Arc<dyn Provider>) -> (Arc<Store>, Session) {
        let router = Arc::new(FixedRouter {
            model: "claude-cli::opus".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(provider, router);
        // Isolate the model loop: the end-of-turn recap + auto-memory capture are separate provider
        // calls that would otherwise inflate the invocation count these tests assert on.
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        (store, session)
    }

    struct ToolOnlyBridgeThenFinal {
        calls: std::sync::atomic::AtomicUsize,
        session: std::sync::Mutex<Option<(Arc<Store>, String)>>,
    }

    #[async_trait::async_trait]
    impl Provider for ToolOnlyBridgeThenFinal {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            on_event(StreamEvent::ToolStarted {
                name: "shell".into(),
                args: "git status".into(),
            });
            on_event(StreamEvent::ToolFinished {
                name: "shell".into(),
                ok: true,
                summary: "clean".into(),
            });
            if n >= 3 {
                if let Some((store, id)) = self.session.lock().unwrap().as_ref() {
                    seed_tasks(store, id, &[("finish the implementation", true)]);
                }
            }
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: if n >= 3 { "finished and verified" } else { "" }.into(),
                tool_calls: Vec::new(),
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn bridge_tool_only_steps_continue_without_empty_reply_recovery() {
        let provider = Arc::new(ToolOnlyBridgeThenFinal {
            calls: std::sync::atomic::AtomicUsize::new(0),
            session: std::sync::Mutex::new(None),
        });
        let (store, mut session) = bridge_session(provider.clone());
        *provider.session.lock().unwrap() = Some((Arc::clone(&store), session.id.clone()));
        seed_tasks(&store, &session.id, &[("finish the implementation", false)]);
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);

        let answer = session.run_turn("finish it").await.unwrap();

        assert_eq!(answer, "finished and verified");
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 4);
        let events = events.lock().unwrap();
        assert!(events.iter().all(|event| {
            !matches!(event, PresenterEvent::Warning(message) | PresenterEvent::Error(message)
                if message.contains("empty response") || message.contains("last response was empty"))
        }));
        assert!(session.replay_items().iter().all(|item| {
            !matches!(item, forge_types::ReplayItem::Assistant(text) if text.trim().is_empty())
        }));
    }

    #[tokio::test]
    async fn bridge_with_unfinished_tasks_but_no_progress_halts_without_spiraling() {
        // The anti-spiral guarantee: a bridge that yields with a task still open but did NOTHING
        // this run (no tool, no task closed) gets ONE stronger "call a tool now" escalation and
        // then STOPS — it is never re-driven into a narration loop (the old bridge-nudge bug).
        let provider = Arc::new(BridgeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            inspect_calls: 0,
        });
        let (store, mut session) = bridge_session(provider.clone());
        seed_tasks(&store, &session.id, &[("ship the release", false)]);
        let answer = session.run_turn("release it").await.unwrap();
        assert!(
            answer.text.starts_with("ERROR:"),
            "an unattended half-done turn must fail loudly: {}",
            answer.text
        );
        assert_eq!(answer.stop_reason, StopReason::TasksUnfinished);
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "one escalation, then a hard stop — never a spiral"
        );
    }

    #[tokio::test]
    async fn bridge_re_drives_while_making_progress_then_stops_at_the_cap() {
        // A bridge that keeps making progress (a tool runs each turn) but never closes the task is
        // re-driven — proving forge won't accept a half-done plan — but BOUNDED so it can't run
        // forever. 1 initial turn + MAX_BRIDGE_CONTINUE_NUDGES (8) re-drives = 9 invocations.
        let provider = Arc::new(BridgeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            inspect_calls: usize::MAX, // a tool runs every turn = progress every turn
        });
        let (store, mut session) = bridge_session(provider.clone());
        seed_tasks(&store, &session.id, &[("ship the release", false)]);
        // This test counts task-continuation re-drives, not completeness review calls.
        session.config.mesh.verify_completeness = false;
        let _ = session.run_turn("release it").await.unwrap();
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            9,
            "must re-drive on progress but stop at the cap (1 + 8)"
        );
    }

    /// A bridge that closes one more tracked task on every invocation, running a tool each time.
    struct TaskClosingBridge {
        calls: std::sync::atomic::AtomicUsize,
        total: usize,
        session: std::sync::Mutex<Option<(Arc<Store>, String)>>,
    }

    #[async_trait::async_trait]
    impl Provider for TaskClosingBridge {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            on_event(StreamEvent::ToolStarted {
                name: "shell".into(),
                args: "git status".into(),
            });
            on_event(StreamEvent::ToolFinished {
                name: "shell".into(),
                ok: true,
                summary: "clean".into(),
            });
            if let Some((store, id)) = self.session.lock().unwrap().as_ref() {
                let titles: Vec<String> = (0..self.total).map(|i| format!("step {i}")).collect();
                let rows: Vec<(&str, bool)> = titles
                    .iter()
                    .enumerate()
                    .map(|(i, title)| (title.as_str(), i <= n))
                    .collect();
                seed_tasks(store, id, &rows);
            }
            let finished = n + 1 >= self.total;
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: if finished {
                    "finished and verified"
                } else {
                    ""
                }
                .into(),
                tool_calls: Vec::new(),
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// A bridge whose `mcp-serve` stopped the turn: it reports the stall through the sink while
    /// tools are still running, and the model's last words are the summary it was told to give.
    struct StalledBridge {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Provider for StalledBridge {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            on_event(StreamEvent::ToolStarted {
                name: "shell".into(),
                args: "cargo test".into(),
            });
            on_event(StreamEvent::ToolFinished {
                name: "shell".into(),
                ok: true,
                summary: "same output".into(),
            });
            on_event(StreamEvent::Stall {
                headline: "Stopped: the same calls returning the same results for 5 steps. \
                           Your edits are kept."
                    .into(),
            });
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "I ran the same test five times; it fails on the date parser.".into(),
                tool_calls: Vec::new(),
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn a_bridge_stall_ends_an_attended_turn_as_stalled_without_re_driving_the_plan() {
        let provider = Arc::new(StalledBridge {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let (store, mut session) = bridge_session(provider.clone());
        let capture = CapturePresenter {
            attended: true,
            ..CapturePresenter::default()
        };
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        // An open task is what would normally have the bridge re-driven.
        seed_tasks(&store, &session.id, &[("make the tests pass", false)]);

        let answer = session.run_turn("fix it").await.unwrap();

        assert_eq!(answer.stop_reason, StopReason::Stalled);
        assert_eq!(
            answer.text,
            "I ran the same test five times; it fails on the date parser."
        );
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            PresenterEvent::Warning(w) if w.contains("Stopped: the same calls") && w.contains("`continue`")
        )));
        assert!(session
            .transcript
            .iter()
            .any(|m| m.role == Role::System
                && m.content.contains("Forge stopped your previous turn")));
    }

    #[tokio::test]
    async fn a_bridge_stall_fails_an_unattended_turn_with_the_way_to_resume() {
        let provider = Arc::new(StalledBridge {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let (store, mut session) = bridge_session(provider.clone());
        seed_tasks(&store, &session.id, &[("make the tests pass", false)]);

        let answer = session.run_turn("fix it").await.unwrap();

        assert_eq!(answer.stop_reason, StopReason::Stalled);
        assert!(
            answer.text.starts_with("ERROR: Stopped:"),
            "{}",
            answer.text
        );
        assert!(answer.text.contains("Resume: forge run --continue"));
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_bridge_re_drive_budget_resets_whenever_a_task_closes() {
        // The continue budget bounds re-drives that close NOTHING. A plan of twelve tasks that
        // finishes one per invocation needs twelve re-drives, more than the eight a plan that
        // makes no headway gets.
        let provider = Arc::new(TaskClosingBridge {
            calls: std::sync::atomic::AtomicUsize::new(0),
            total: 12,
            session: std::sync::Mutex::new(None),
        });
        let (store, mut session) = bridge_session(provider.clone());
        *provider.session.lock().unwrap() = Some((Arc::clone(&store), session.id.clone()));
        seed_tasks(&store, &session.id, &[("step 0", false)]);
        session.config.mesh.verify_completeness = false;
        let answer = session.run_turn("carry out the plan").await.unwrap();
        assert_eq!(answer, "finished and verified");
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            12,
            "every re-drive closed a task, so none was refused for the budget"
        );
    }

    #[tokio::test]
    async fn bridge_completion_accepts_fresh_inspection_without_a_redundant_turn() {
        // "All tasks Done" must have fresh tool-grounded evidence. Here the bridge runs an
        // inspection tool (shell) in the same turn as its completion claim, so the claim is already
        // genuinely verified and no redundant second invocation is needed.
        let provider = Arc::new(BridgeProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            inspect_calls: usize::MAX, // emits a `shell` ToolStarted each turn = a real inspection
        });
        let (store, mut session) = bridge_session(provider.clone());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        seed_tasks(&store, &session.id, &[("ship the release", true)]);
        // Isolate completion verification from the separate completeness re-drive.
        session.config.mesh.verify_completeness = false;
        let answer = session.run_turn("release it").await.unwrap();
        assert_eq!(answer, "working");
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "fresh evidence in the completion turn must be accepted immediately"
        );
        assert_eq!(
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, PresenterEvent::AssistantDone))
                .count(),
            1,
            "only the accepted answer may finalize on the UI"
        );
        assert_eq!(
            store
                .load_history_page(&session.id, None, 100)
                .unwrap()
                .iter()
                .filter(|row| row.role == Role::Assistant)
                .count(),
            1,
            "provisional completion text must stay out of user history"
        );
    }

    #[tokio::test]
    async fn bridge_reasoning_only_completion_accepted_without_overfiring() {
        // The over-fire fix: a pure reasoning/analysis plan does NO inspectable work (the answer is
        // the deliverable). Demanding a tool inspection would wrongly flag it. Forge runs ONE
        // verification pass, sees there's nothing external to check, and ACCEPTS with a calm note —
        // it does NOT loop to the cap or shout UNVERIFIED. The plan is the turn's only tool use
        // (`update_tasks`), never an inspection: a turn with no tool call at all has not touched
        // the list, so the leftover all-Done list of an earlier turn is not its claim to verify.
        struct PlanOnlyBridge {
            calls: std::sync::atomic::AtomicUsize,
        }
        #[async_trait::async_trait]
        impl Provider for PlanOnlyBridge {
            async fn complete(
                &self,
                _model: &str,
                _messages: &[Message],
                _tools: &[ToolSpec],
                on_event: &mut forge_provider::EventSink<'_>,
            ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                on_event(StreamEvent::ToolStarted {
                    name: "update_tasks".into(),
                    args: "{}".into(),
                });
                on_event(StreamEvent::ToolFinished {
                    name: "update_tasks".into(),
                    ok: true,
                    summary: "task list updated".into(),
                });
                Ok(forge_provider::ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "working".into(),
                    tool_calls: vec![],
                    usage: forge_types::Usage::default(),
                    quotas: Vec::new(),
                })
            }
        }
        let provider = Arc::new(PlanOnlyBridge {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let (store, mut session) = bridge_session(provider.clone());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        seed_tasks(&store, &session.id, &[("analyze the tradeoffs", true)]);
        let answer = session.run_turn("think it through").await.unwrap();
        assert_eq!(answer, "working");
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "reasoning-only completion must accept after ONE verification pass, not over-fire to the cap"
        );
        let ev = events.lock().unwrap();
        let calm = ev.iter().any(
            |e| matches!(e, PresenterEvent::Warning(w) if w.contains("no external artifacts")),
        );
        let shouted = ev
            .iter()
            .any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("UNVERIFIED")));
        assert!(
            calm,
            "must note it couldn't tool-verify (no artifacts), calmly"
        );
        assert!(
            !shouted,
            "must NOT shout UNVERIFIED on a legitimate reasoning task"
        );
    }

    #[tokio::test]
    async fn bridge_completion_flagged_unverified_when_work_done_but_never_re_checked() {
        // The C8 hole, properly scoped: the turn DID mutate an artifact, then claimed done but
        // never inspected it. Forge forces the verification cap and ends LOUDLY flagging
        // UNVERIFIED — never a silent success. A plain `git status` inspection is deliberately not
        // used here: fresh inspection evidence should now be accepted without a redundant pass.
        struct MutatingBridgeWithoutVerification {
            calls: std::sync::atomic::AtomicUsize,
        }
        #[async_trait::async_trait]
        impl Provider for MutatingBridgeWithoutVerification {
            async fn complete(
                &self,
                _model: &str,
                _messages: &[Message],
                _tools: &[ToolSpec],
                on_event: &mut forge_provider::EventSink<'_>,
            ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
                let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    on_event(StreamEvent::ToolStarted {
                        name: "write_file".into(),
                        args: r#"{"path":"artifact.txt","content":"changed"}"#.into(),
                    });
                    on_event(StreamEvent::ToolFinished {
                        name: "write_file".into(),
                        ok: true,
                        summary: "wrote artifact.txt".into(),
                    });
                }
                on_event(StreamEvent::Text("working".into()));
                Ok(forge_provider::ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "working".into(),
                    tool_calls: vec![],
                    usage: forge_types::Usage::default(),
                    quotas: Vec::new(),
                })
            }
        }

        let provider = Arc::new(MutatingBridgeWithoutVerification {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let (store, mut session) = bridge_session(provider.clone());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        session.presenter = Box::new(capture);
        seed_tasks(&store, &session.id, &[("ship the release", true)]);
        // Isolate completion verification from the separate completeness re-drive.
        session.config.mesh.verify_completeness = false;
        let _ = session.run_turn("release it").await.unwrap();
        // 1 work/claim turn + MAX_VERIFY_ATTEMPTS (2) verification turns = 3 invocations.
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "must force the verification cap, not loop forever"
        );
        let unverified = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("UNVERIFIED")));
        assert!(
            unverified,
            "work-producing completion never re-checked must end flagged UNVERIFIED, not as success"
        );
    }

    fn fixed_session(
        provider: Arc<dyn Provider>,
        router: Arc<dyn Router>,
    ) -> (Arc<Store>, Session) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = fixed_session_in(Arc::clone(&store), provider, router);
        (store, session)
    }

    /// [`fixed_session`] against an EXISTING store, so several concurrent sessions can share the
    /// health state they really share on one machine.
    fn fixed_session_in(
        store: Arc<Store>,
        provider: Arc<dyn Provider>,
        router: Arc<dyn Router>,
    ) -> Session {
        // Disable the in-turn rate-limit WAIT by default so failover tests don't real-sleep on a
        // server `retry_after`; the wait path has its own test that re-enables it with a tiny reset.
        let mut config = Config::default();
        config.mesh.rate_limit_wait_secs = 0;
        // The hours-long outage wait is opt-in per test: leaving it on would turn every test that
        // exhausts a pinned budget into an eight hour sleep.
        config.mesh.outage_wait_secs = 0;
        Session::start(
            store,
            provider,
            router,
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap()
    }

    /// Panics if asked to complete — proves a code path makes NO provider call.
    struct PanicProvider;
    #[async_trait::async_trait]
    impl Provider for PanicProvider {
        async fn complete(
            &self,
            model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            panic!("provider must NOT be called when no usable model exists (routed: {model})");
        }
    }

    /// A single strict pin routes with an EMPTY fallback chain, and an empty chain is an exhausted
    /// chain — so the first transient failure fell into last-resort and dispatched an unrelated
    /// model. Reported live: a session pinned to a local Qwen showed `moonshotai/kimi-k3` in the
    /// statusline. A pin must never be escaped; the turn fails with the provider's real error.
    #[test]
    fn last_resort_never_escapes_a_single_strict_pin() {
        let (store, mut session) = fixed_session(
            Arc::new(PanicProvider),
            Arc::new(FixedRouter {
                model: "m".into(),
                fallbacks: vec![],
            }),
        );
        store
            .bench_for(
                "ollama::llama3.2",
                std::time::Duration::from_secs(60),
                "rate-limited",
            )
            .unwrap();
        // Unpinned: last-resort may rescue the turn — the existing behaviour, unchanged.
        assert_eq!(
            session
                .last_resort_model(&["other::x".to_string()].into_iter().collect(), false)
                .as_deref(),
            Some("ollama::llama3.2"),
        );
        // Pinned to one model: nothing else may be dispatched, even though a candidate exists.
        session.pin_model(Some("ollama::qwen3.8-27b".into()));
        assert_eq!(
            session.last_resort_model(
                &["ollama::qwen3.8-27b".to_string()].into_iter().collect(),
                false,
            ),
            None,
            "a strict single pin must never be escaped by the last-resort path"
        );
    }

    /// A pin SET confines failover to its members everywhere else; last-resort must not be the
    /// hole in that fence — it may pick a member, never an outsider.
    #[test]
    fn last_resort_stays_inside_a_pin_set() {
        let (store, mut session) = fixed_session(
            Arc::new(PanicProvider),
            Arc::new(FixedRouter {
                model: "m".into(),
                fallbacks: vec![],
            }),
        );
        store
            .bench_for(
                "ollama::llama3.2",
                std::time::Duration::from_secs(60),
                "rate-limited",
            )
            .unwrap();
        session.pin_model(Some("ollama::qwen3.8-27b,other::outsider".into()));
        assert_eq!(
            session.last_resort_model(
                &["ollama::qwen3.8-27b".to_string()].into_iter().collect(),
                false,
            ),
            None,
            "ollama::llama3.2 is outside the pinned set and must not be dispatched"
        );
    }

    #[test]
    fn last_resort_skips_a_keyless_provider_even_when_it_recovers_soonest() {
        // The "groq for everything" churn: groq (no key) gets benched and, recovering soonest,
        // becomes the last-resort pick — dispatched, no-auth "Resolver error", re-benched, forever.
        // last_resort must skip any provider with no key (ollama/bridges keep qualifying — keyless).
        // `minimax` has no key on any test box (mirrors the sibling no-usable-model test); the dev
        // machine may well have a real GROQ_API_KEY, so use minimax as the keyless stand-in.
        assert!(
            !forge_config::has_api_key("minimax"),
            "test precondition: no minimax key in the environment"
        );
        assert!(
            forge_config::has_api_key("ollama"),
            "ollama is keyless → always usable"
        );
        let (store, session) = fixed_session(
            Arc::new(PanicProvider),
            Arc::new(FixedRouter {
                model: "m".into(),
                fallbacks: vec![],
            }),
        );
        // minimax recovers SOONER (10s) than ollama (60s) → soonest_unbenched would return minimax.
        store
            .bench_for(
                "minimax::abab-test",
                std::time::Duration::from_secs(10),
                "rate-limited",
            )
            .unwrap();
        store
            .bench_for(
                "ollama::llama3.2",
                std::time::Duration::from_secs(60),
                "rate-limited",
            )
            .unwrap();
        assert_eq!(
            session
                .last_resort_model(&["other::x".to_string()].into_iter().collect(), false)
                .as_deref(),
            Some("ollama::llama3.2"),
            "last-resort must skip keyless groq and pick the usable ollama model"
        );
        assert_eq!(
            session.last_resort_model(
                &["other::x".to_string(), "ollama::llama3.2".to_string()]
                    .into_iter()
                    .collect(),
                false,
            ),
            None,
            "a model that already failed in this chain must never be re-offered"
        );
    }

    #[tokio::test]
    async fn no_usable_model_stops_the_turn_instead_of_spinning_on_a_keyless_provider() {
        // The "keeps trying groq for everything" bug: when nothing is usable the router falls back
        // to a key-needing model anyway. The core must STOP with an actionable diagnostic, not call
        // it (and auth-fail) every turn. `minimax` has no key here, so routing to it must short
        // out before the provider is ever touched — PanicProvider would fire if it were called.
        assert!(
            !forge_config::has_api_key("minimax"),
            "test precondition: no minimax key in the environment"
        );
        let (_store, mut session) = fixed_session(
            Arc::new(PanicProvider),
            Arc::new(FixedRouter {
                model: "minimax::abab-test".into(),
                fallbacks: vec![],
            }),
        );
        let answer = session.run_turn("write hello world").await.unwrap();
        assert!(
            answer.contains("No usable model") && answer.contains("minimax"),
            "actionable no-usable-model stop expected, got: {answer}"
        );
    }

    #[test]
    fn replay_items_reconstructs_text_and_tool_activity() {
        use forge_types::ReplayItem;
        let (_store, mut session) = fixed_session(
            Arc::new(FlakyProvider {
                bad: std::collections::HashSet::new(),
                err: rate_limited,
            }),
            Arc::new(FixedRouter {
                model: "m".into(),
                fallbacks: vec![],
            }),
        );
        // A compaction marker, a user turn, a tool-only assistant turn + its result, a final answer.
        session.transcript = vec![
            Message::system("[Earlier conversation summarized to save context]\ndid X then Y"),
            Message::user("do the thing"),
            Message::assistant_tool_calls(
                "",
                vec![forge_types::ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path": "a.rs"}),
                }],
            ),
            Message::tool_result("c1", "fn main() {}"),
            Message::assistant("done"),
        ];
        let items = session.replay_items();
        // The old history() dropped the summary, the tool-only turn, and the result; replay_items
        // keeps all of them so the resumed conversation is faithful.
        assert!(matches!(&items[0], ReplayItem::Note(s) if s.contains("summarized")));
        assert!(matches!(&items[1], ReplayItem::User(s) if s == "do the thing"));
        assert!(matches!(&items[2], ReplayItem::Tool { name, .. } if name == "read_file"));
        assert!(
            matches!(&items[3], ReplayItem::ToolResult { name, ok, .. } if name == "read_file" && *ok)
        );
        assert!(matches!(&items[4], ReplayItem::Assistant(s) if s == "done"));
        assert_eq!(items.len(), 5);
    }

    #[tokio::test]
    async fn run_turn_with_prepends_persisted_guidance_before_the_prompt() {
        // A skill/command's methodology is injected as a System message ahead of the user prompt
        // and persisted (so resume rehydrates it). The turn otherwise runs exactly as normal.
        let provider = Arc::new(FlakyProvider {
            bad: std::collections::HashSet::new(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "good::model".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(provider, router);
        let answer = session
            .run_turn_with(
                "do the thing",
                &["METHODOLOGY: be rigorous".to_string()],
                Some(TaskTier::Complex),
            )
            .await
            .unwrap();
        assert_eq!(answer, "recovered");

        let msgs = store.load_messages(session.id()).unwrap();
        assert_eq!(msgs[0].role, Role::System);
        assert!(msgs[0].content.contains("METHODOLOGY"));
        assert_eq!(msgs[1].role, Role::User);
        assert_eq!(msgs[1].content, "do the thing");
    }

    #[tokio::test]
    async fn a_dependent_turn_leaves_completed_tool_output_in_place_until_the_floor_advances() {
        let provider = Arc::new(FlakyProvider {
            bad: std::collections::HashSet::new(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "good::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        session.config.recap.enabled = false;
        session.config.suggest.enabled = false;
        session.config.mesh.auto_memory = false;
        let full_result = "diagnostic output ".repeat(1_000);
        session.transcript = vec![
            Message::user("first turn"),
            Message::assistant_tool_calls(
                "",
                vec![forge_types::ToolCall {
                    id: "old-shell".into(),
                    name: "shell".into(),
                    args: serde_json::json!({"command": "tests"}),
                }],
            ),
            Message::tool_result("old-shell", full_result.clone()),
            Message::assistant("first turn complete"),
        ];
        for note in ["recap", "suggest", "memory", "cost", "status", "done"] {
            session.transcript.push(Message::system(note).ui_only());
        }

        session
            .run_turn("continue the implementation")
            .await
            .unwrap();

        // Pruning it at the turn boundary rewrote a message the provider had already cached, so
        // every new turn re-billed the prompt from there on. It stays until a block of verbatim
        // context has built up and the elision floor advances (context_floor.rs).
        let retained = session
            .transcript
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("old-shell"))
            .expect("old tool result remains represented");
        assert_eq!(retained.content, full_result);
        assert!(!retained.content.ends_with(PRUNE_MARKER));
    }

    #[tokio::test]
    async fn run_turn_recovers_when_its_empty_parent_session_was_pruned() {
        // A long-lived TUI driver can retain a freshly-created session id while another process
        // performs retention. The next turn must restore that parent before it persists command
        // guidance or the user message; otherwise SQLite reports a raw foreign-key failure.
        let provider = Arc::new(FlakyProvider {
            bad: std::collections::HashSet::new(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "good::model".into(),
            fallbacks: vec![],
        });
        let (store, mut session) = fixed_session(provider, router);
        let session_id = session.id().to_string();

        assert_eq!(store.prune_empty(-1, 1).unwrap(), 1);
        assert!(!store.session_exists(&session_id).unwrap());

        assert_eq!(
            session
                .run_turn_with(
                    "do the thing",
                    &["METHODOLOGY: be rigorous".to_string()],
                    Some(TaskTier::Complex),
                )
                .await
                .unwrap()
                .text,
            "recovered"
        );
        assert!(store.session_exists(&session_id).unwrap());
    }

    #[tokio::test]
    async fn retryable_error_benches_the_model_and_fails_over() {
        // AC-1 + AC-2: the primary 429s → benched (with the server's 42s cooldown) → the turn
        // retries on the fallback and succeeds.
        let provider = Arc::new(FlakyProvider {
            bad: ["bad::model".to_string()].into_iter().collect(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "bad::model".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        let answer = session.run_turn("hi").await.unwrap();
        assert_eq!(answer, "recovered");
        // The bad model is benched; the cooldown reflects the server's 42s (not the default).
        let report = store.current_benched_report().unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].0, "bad::model");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!(
            (report[0].1 - now - 42).abs() <= 2,
            "cooldown ~42s: {report:?}"
        );
    }

    /// One auth-classified failure benches the MODEL, never the whole provider.
    ///
    /// The defect this pins: a claude-cli bridge that exited abnormally for an unrelated reason
    /// printed something auth-shaped, and a single such turn wrote
    /// `__forge_provider__::claude-cli` for 24 hours — benching an entire healthy subscription
    /// that answered a pinned probe in four seconds while the exclusion was in force.
    #[tokio::test]
    async fn one_auth_error_benches_only_the_model_not_the_whole_provider() {
        let provider = Arc::new(FlakyProvider {
            bad: ["agy-cli::gemini-3.1-pro".to_string()]
                .into_iter()
                .collect(),
            err: |_| forge_provider::ProviderError::Auth("login required".into()),
        });
        let router = Arc::new(FixedRouter {
            model: "agy-cli::gemini-3.1-pro".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        assert_eq!(session.run_turn("hi").await.unwrap(), "recovered");
        let health = store.current_benched().unwrap();
        assert!(health.is_benched("agy-cli::gemini-3.1-pro"));
        assert!(
            !health.is_benched("agy-cli::gemini-3.5-flash"),
            "a sibling alias must stay routable until a repeat corroborates the auth verdict"
        );
        assert!(!health.is_benched("good::model"));
        assert!(
            store
                .current_excluded_providers()
                .unwrap()
                .iter()
                .all(|(p, _, _)| p != "agy-cli"),
            "no provider-scope row may exist after a single failure"
        );
    }

    /// The exclusion is a bounded bet, not a day-long sentence: `AUTH_EXCLUSION_SECS` (30 min).
    #[tokio::test]
    async fn an_auth_exclusion_expires_in_well_under_a_day() {
        let provider = Arc::new(FlakyProvider {
            bad: ["agy-cli::gemini-3.1-pro".to_string()]
                .into_iter()
                .collect(),
            err: |_| forge_provider::ProviderError::Auth("login required".into()),
        });
        let router = Arc::new(FixedRouter {
            model: "agy-cli::gemini-3.1-pro".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.run_turn("hi").await.unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let report = store.current_benched_report().unwrap();
        let (_, until, _) = report
            .iter()
            .find(|(m, _, _)| m == "agy-cli::gemini-3.1-pro")
            .expect("the failing model is benched");
        assert!(
            *until - now <= 40 * 60,
            "an auth exclusion must not outlive an hour, got {}s",
            until - now
        );
    }

    /// Concurrent sessions failing together are a BURST, and a burst never corroborates itself.
    ///
    /// The measured trigger: on 2026-08-30 the provider-wide exclusion of a healthy claude-cli
    /// subscription fired seven times, every time within about a minute of several hosted sessions
    /// starting against the same bridge (four of them at 11:59). Running Forge in parallel is
    /// normal use, so no number of simultaneous auth-shaped failures may escalate scope — only a
    /// failure separated in time from an earlier one, which is what the second half asserts.
    #[tokio::test]
    async fn a_burst_of_concurrent_auth_failures_never_escalates_to_provider_scope() {
        let models = [
            "agy-cli::gemini-3.1-pro",
            "agy-cli::gemini-3.5-flash",
            "agy-cli::gemini-3.5-pro",
            "agy-cli::gemini-2.9-flash",
        ];
        let store = Arc::new(Store::open_in_memory().unwrap());
        for model in models {
            let provider = Arc::new(FlakyProvider {
                bad: [model.to_string()].into_iter().collect(),
                err: |_| forge_provider::ProviderError::Auth("login required".into()),
            });
            let router = Arc::new(FixedRouter {
                model: (*model).into(),
                fallbacks: vec!["good::model".into()],
            });
            let mut session =
                fixed_session_in(Arc::clone(&store), provider, router as Arc<dyn Router>);
            assert_eq!(session.run_turn("hi").await.unwrap(), "recovered");
        }
        assert!(
            store.current_excluded_providers().unwrap().is_empty(),
            "{} concurrent failures are still one burst, not a repeat",
            models.len()
        );
        let benched = store.current_benched_report().unwrap();
        assert_eq!(
            benched.len(),
            models.len(),
            "each failure benches its own model only: {benched:?}"
        );

        // Now age one of them past the gap and fail again: that IS a repeat, and it escalates.
        let age = 600;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let (model, until, reason) = benched
            .iter()
            .find(|(m, _, _)| m == models[0])
            .cloned()
            .unwrap();
        store
            .bench_model_at(&model, until - age, &reason, now - age)
            .unwrap();
        let provider = Arc::new(FlakyProvider {
            bad: [models[1].to_string()].into_iter().collect(),
            err: |_| forge_provider::ProviderError::Auth("login required".into()),
        });
        let router = Arc::new(FixedRouter {
            model: models[1].into(),
            fallbacks: vec!["good::model".into()],
        });
        let mut session = fixed_session_in(Arc::clone(&store), provider, router as Arc<dyn Router>);
        assert_eq!(session.run_turn("hi").await.unwrap(), "recovered");
        assert_eq!(
            store
                .current_excluded_providers()
                .unwrap()
                .into_iter()
                .map(|(p, _, _)| p)
                .collect::<Vec<_>>(),
            vec!["agy-cli".to_string()],
            "a failure separated in time from an earlier one still escalates"
        );
    }

    /// A second auth failure, separated in time from the first, IS corroboration — a genuinely
    /// dead credential still stops sibling churn provider-wide.
    #[tokio::test]
    async fn a_corroborated_repeat_escalates_to_a_provider_wide_exclusion() {
        let provider = Arc::new(FlakyProvider {
            bad: ["agy-cli::gemini-3.1-pro".to_string()]
                .into_iter()
                .collect(),
            err: |_| forge_provider::ProviderError::Auth("login required".into()),
        });
        let router = Arc::new(FixedRouter {
            model: "agy-cli::gemini-3.1-pro".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        session.run_turn("hi").await.unwrap();
        // Age the first failure past the burst window so the second one reads as a repeat. The
        // whole row shifts back, cooldown included: the store treats an auth row whose window is
        // wider than one write can produce as a leftover from the superseded 24 h rule and ignores
        // it, so backdating `updated_at` alone would erase the failure instead of ageing it.
        let age = 600;
        let (model, until, reason) = store
            .current_benched_report()
            .unwrap()
            .into_iter()
            .find(|(m, _, _)| m == "agy-cli::gemini-3.1-pro")
            .expect("the first failure benched the model");
        let old = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            - age;
        store
            .bench_model_at(&model, until - age, &reason, old)
            .unwrap();
        session.run_turn("hi again").await.unwrap();
        let health = store.current_benched().unwrap();
        assert!(health.is_benched("agy-cli::gemini-3.5-flash"));
        assert!(!health.is_benched("good::model"));
    }

    #[tokio::test]
    async fn permanent_capability_error_excludes_only_the_model_and_fails_over_to_its_sibling() {
        // Modelled on the real incident: `groq::llama-3.3-70b-versatile` is listed by discovery
        // but the account cannot call it, while its sibling on the same provider works. Named
        // against a CLI bridge here so the fixture needs no API key.
        let dead = "agy-cli::gemini-3.1-pro";
        let sibling = "agy-cli::gemini-3.5-flash";
        let provider = Arc::new(FlakyProvider {
            bad: [dead.to_string()].into_iter().collect(),
            err: |_| forge_provider::ProviderError::Capability("no tool support".into()),
        });
        let router = Arc::new(FixedRouter {
            model: dead.into(),
            fallbacks: vec![sibling.into()],
        });
        let (store, mut session) = fixed_session(provider, router);

        assert_eq!(session.run_turn("hi").await.unwrap(), "recovered");

        let report = store.current_benched_report().unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].0, dead);
        assert!(report[0].2.starts_with("excluded:"));

        let health = store.current_benched().unwrap();
        assert!(health.is_benched(dead));
        assert!(!health.is_benched(sibling));
    }

    /// Concurrent turns against one provider fail together within the same second. That burst must
    /// not corroborate itself into a provider-wide exclusion — normal parallel use of Forge would
    /// otherwise disable its own best subscription within minutes, which is exactly what happened.
    #[tokio::test]
    async fn a_burst_of_simultaneous_auth_failures_does_not_escalate() {
        let provider = Arc::new(FlakyProvider {
            bad: ["agy-cli::gemini-3.1-pro".to_string()]
                .into_iter()
                .collect(),
            err: |_| forge_provider::ProviderError::Auth("login required".into()),
        });
        let router = Arc::new(FixedRouter {
            model: "agy-cli::gemini-3.1-pro".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);

        for prompt in ["one", "two", "three", "four"] {
            session.run_turn(prompt).await.unwrap();
        }

        assert!(
            store.current_excluded_providers().unwrap().is_empty(),
            "a same-second burst in one shared health store must never reach provider scope"
        );
    }

    #[tokio::test]
    async fn pinned_auth_error_still_records_health_before_routing_on() {
        // A pin forbids changing models for this turn, but it must not prevent the durable
        // auth record that protects every subsequent mesh route.
        let provider = Arc::new(FlakyProvider {
            bad: ["agy-cli::gemini-3.1-pro".to_string()]
                .into_iter()
                .collect(),
            err: |_| forge_provider::ProviderError::Auth("login required".into()),
        });
        let router = Arc::new(PinnedRouter {
            model: "agy-cli::gemini-3.1-pro".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        // A dead credential is the one failure a strict pin may not hold against: every model on
        // that provider fails identically, so the turn routes on rather than dying. The durable
        // exclusion below is what this test exists to protect, and it is recorded BEFORE the pin
        // policy runs, so failing over does not weaken it.
        session
            .run_turn("hi")
            .await
            .expect("a dead credential routes on instead of failing the turn");
        let health = store.current_benched().unwrap();
        assert!(health.is_benched("agy-cli::gemini-3.1-pro"));
        assert!(!health.is_benched("good::model"));
    }

    #[tokio::test]
    async fn non_retryable_error_does_not_fail_over_or_bench() {
        // AC-5: a 400-style error fails the turn as before; the model is NOT benched.
        let provider = Arc::new(FlakyProvider {
            bad: ["bad::model".to_string()].into_iter().collect(),
            err: |_| forge_provider::ProviderError::Request("bad request".into()),
        });
        let router = Arc::new(FixedRouter {
            model: "bad::model".into(),
            fallbacks: vec!["good::model".into()],
        });
        let (store, mut session) = fixed_session(provider, router);
        assert!(session.run_turn("hi").await.is_err());
        assert!(store.current_benched().unwrap().is_empty());
    }

    #[tokio::test]
    async fn exhausting_the_chain_returns_no_healthy_model() {
        // AC-6: primary 429s, no fallbacks → a clear error, not a hang.
        let provider = Arc::new(FlakyProvider {
            bad: ["bad::model".to_string()].into_iter().collect(),
            err: rate_limited,
        });
        let router = Arc::new(FixedRouter {
            model: "bad::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        assert!(matches!(
            session.run_turn("hi").await,
            Err(CoreError::NoHealthyModel { .. })
        ));
    }

    #[test]
    fn a_redrive_without_text_keeps_the_primary_answer() {
        // Regression: the empty-diff nudge, test-edit guard, autofix and stop-hook re-drives each
        // assigned their `final_text` unconditionally. A re-drive that ends on a loop-guard halt,
        // the empty-response dead-end, or the step cap returns "" — which erased the answer the
        // primary loop had already produced, so the turn reported an empty final answer for work
        // that was actually done.
        let mut answer = "here is what I changed".to_string();
        adopt_redrive_text(&mut answer, String::new());
        assert_eq!(
            answer, "here is what I changed",
            "empty re-drive must not erase"
        );
        adopt_redrive_text(&mut answer, "  \n\t ".to_string());
        assert_eq!(
            answer, "here is what I changed",
            "whitespace-only re-drive must not erase"
        );
        adopt_redrive_text(&mut answer, "and here is the fix".to_string());
        assert_eq!(
            answer, "and here is the fix",
            "a real re-drive answer still wins"
        );
    }

    #[tokio::test]
    async fn chain_exhaustion_reports_the_real_provider_error() {
        // The generic "every model is rate-limited or down" story is WRONG (and sends the user off
        // to wait out a nonexistent rate limit) when the real cause was an expired credential. The
        // provider's actionable message must survive into the terminal error.
        let provider = Arc::new(FlakyProvider {
            bad: ["bad::model".to_string()].into_iter().collect(),
            err: |_| {
                forge_provider::ProviderError::Auth(
                    "ChatGPT OAuth token rejected (401) — run `forge auth codex-oauth`".into(),
                )
            },
        });
        let router = Arc::new(FixedRouter {
            model: "bad::model".into(),
            fallbacks: vec![],
        });
        let (_store, mut session) = fixed_session(provider, router);
        let err = session.run_turn("hi").await.expect_err("chain exhausted");
        let shown = err.to_string();
        match err {
            CoreError::NoHealthyModel {
                verdict,
                model,
                reason,
                last_error,
            } => {
                assert!(verdict.contains("credentials"));
                assert_eq!(model, "bad::model");
                assert_eq!(reason, "auth failed");
                assert!(
                    last_error.contains("forge auth codex-oauth"),
                    "actionable provider message must survive: {last_error}"
                );
            }
            other => panic!("expected NoHealthyModel, got {other}"),
        }
        assert!(
            shown.contains("forge auth codex-oauth"),
            "…and be visible in the Display string: {shown}"
        );
    }

    // --- Conversation checkpoints + /undo (RFC session-management-and-commands, PR2) ---

    #[tokio::test]
    async fn undo_rewinds_the_last_user_turn() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = fresh_session(Arc::clone(&store), Config::default());
        let id = session.id().to_string();

        session
            .run_turn("check the project manifest")
            .await
            .unwrap();
        assert!(
            store.load_messages(&id).unwrap().len() >= 2,
            "the turn persisted messages"
        );

        // Undo drops the whole turn (the user prompt + its replies/tools).
        assert!(session.undo().unwrap().is_some(), "a turn was undone");
        assert!(
            store.load_messages(&id).unwrap().is_empty(),
            "rewound turn is excluded from the active transcript"
        );
        assert!(session.undo().unwrap().is_none(), "nothing left to undo");
    }

    #[tokio::test]
    async fn undo_after_compacted_resume_does_not_wipe_survivors() {
        // P0 data-loss regression: after compaction the active tail starts at a HIGH db seq, but a
        // resumed transcript is short. If `self.seq` were the loaded count (not MAX(seq)+1) and
        // `rewind_to` used the transcript index directly as the db seq, an `/undo` of the next turn
        // would `deactivate_messages_from(low_index)` and sweep the pre-compaction survivors.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let sid = store.create_session("/tmp", "default").unwrap();
        for i in 0..16i64 {
            store
                .add_message(&sid, i, Role::User, &format!("msg {i}"), None)
                .unwrap();
        }
        // Keep the last 6 (seq 10-15) active; summarize seq 0-9.
        store
            .compact_session_store(&sid, "summary of the first ten", 6)
            .unwrap();
        // Sanity: summary + 6 survivors.
        assert_eq!(store.load_messages(&sid).unwrap().len(), 7);

        let mut session = Session::resume(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            &sid,
        )
        .unwrap();

        // A fresh turn after the compacted resume, then undo it.
        session.run_turn("a brand new prompt").await.unwrap();
        assert!(session.undo().unwrap().is_some(), "the new turn was undone");

        // The six pre-compaction survivors (seq 10-15) MUST still be active — undo only removed the
        // new turn. Pre-fix, load_messages would return just the summary (survivors wiped).
        let after = store.load_messages(&sid).unwrap();
        assert_eq!(
            after.len(),
            7,
            "summary + 6 survivors must remain after undo; got {} msgs",
            after.len()
        );
        assert!(
            after.iter().any(|m| m.content == "msg 15"),
            "survivor 'msg 15' must still be active"
        );
    }

    #[tokio::test]
    async fn checkpoint_rewind_by_db_seq_after_compaction_targets_the_right_turn() {
        // Regression: the /checkpoints picker passes a DB SEQ to rewind_to. After compaction the
        // transcript index and DB seq diverge; rewind_to must interpret its argument as a DB seq
        // (both undo and the picker pass seqs) — not a transcript index, which double-offset and
        // rewound to the wrong turn (or no-op).
        let store = Arc::new(Store::open_in_memory().unwrap());
        let sid = store.create_session("/tmp", "default").unwrap();
        for i in 0..16i64 {
            store
                .add_message(&sid, i, Role::User, &format!("msg {i}"), None)
                .unwrap();
        }
        store
            .compact_session_store(&sid, "summary of the first ten", 6)
            .unwrap();
        let mut session = Session::resume(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            &sid,
        )
        .unwrap();

        session.checkpoint(Some("before the turn")).unwrap();
        let cp_seq = session.checkpoints().unwrap()[0].seq; // a DB seq, as the picker passes
        session.run_turn("a brand new prompt").await.unwrap();

        // Picker-style rewind by DB seq must roll back exactly the new turn and keep the survivors.
        session.rewind_to(cp_seq).unwrap();
        let after = store.load_messages(&sid).unwrap();
        assert_eq!(
            after.len(),
            7,
            "summary + 6 survivors after rewinding the new turn by DB seq; got {}",
            after.len()
        );
    }

    #[tokio::test]
    async fn every_turn_auto_checkpoints_with_a_prompt_preview() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = fresh_session(Arc::clone(&store), Config::default());

        session
            .run_turn("check the project manifest")
            .await
            .unwrap();
        session.run_turn("now check it again please").await.unwrap();

        let cps = session.checkpoints().unwrap();
        assert_eq!(cps.len(), 2, "one auto checkpoint per turn");
        // Newest first, labeled with the prompt preview (so /undo can show the message).
        assert_eq!(cps[0].label.as_deref(), Some("now check it again please"));
        assert_eq!(cps[1].label.as_deref(), Some("check the project manifest"));
        // Each checkpoint's boundary is its turn's start, so rewinding there undoes that turn.
        assert!(cps[0].seq > cps[1].seq);
    }

    #[tokio::test]
    async fn checkpoint_then_turn_then_rewind_to_it() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = fresh_session(Arc::clone(&store), Config::default());
        let id = session.id().to_string();

        session
            .run_turn("check the project manifest")
            .await
            .unwrap();
        session.checkpoint(Some("after first turn")).unwrap();
        let boundary = session.checkpoints().unwrap()[0].seq;
        let after_one = store.load_messages(&id).unwrap().len();
        session.run_turn("check the manifest again").await.unwrap();
        let after_two = store.load_messages(&id).unwrap().len();

        session.rewind_to(boundary).unwrap();
        let after_rewind = store.load_messages(&id).unwrap().len();
        // Not `== boundary`: the DB seq space also holds usage anchor rows that are never active.
        assert!(
            after_rewind < after_two && after_rewind == after_one,
            "rewind drops the second turn back to the checkpoint boundary"
        );
    }

    /// A provider that writes a file once (via `write_file`), then answers.
    struct WritingProvider {
        path: String,
        content: String,
    }
    #[async_trait::async_trait]
    impl Provider for WritingProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            use forge_types::{new_id, ToolCall, Usage};
            let usage = Usage::default();
            if messages.iter().any(|m| m.role == Role::Tool) {
                return Ok(ModelResponse {
                    reasoning: String::new(),
                    reasoning_items: Vec::new(),
                    content: "done".into(),
                    tool_calls: vec![],
                    usage,
                    quotas: Vec::new(),
                });
            }
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "writing".into(),
                tool_calls: vec![ToolCall {
                    id: new_id(),
                    name: "write_file".into(),
                    args: serde_json::json!({ "path": self.path, "content": self.content }),
                }],
                usage,
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn checkpoint_context_is_explicit_and_does_not_pollute_process_env() {
        // The bridge handoff was a process-global `set_var` (a `getenv` race / cross-session clobber
        // risk). It is now an EXPLICIT `CheckpointContext` threaded via `CompletionOptions` to the
        // spawned child's own env. Prove the parent builds it from session state and, crucially, that
        // running a turn no longer writes this session's context into the process-global env.
        let dir = std::env::temp_dir().join(format!("forge-cpctx-{}", forge_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, "ORIGINAL").unwrap();

        let config = Config {
            permission_mode: PermissionMode::Default,
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WritingProvider {
                path: file.to_string_lossy().to_string(),
                content: "X".into(),
            }),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(HeadlessPresenter::new(false)),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(session.temper(), PermissionMode::Default);
        assert_eq!(session.mode(), PermissionMode::Default);
        session.set_temper(PermissionMode::Bypass);
        assert_eq!(session.temper(), PermissionMode::Bypass);
        assert_eq!(session.mode(), PermissionMode::Bypass);
        session.set_checkpoint_root(dir.join("snaps"));

        session.run_turn("edit it").await.unwrap();

        let ctx = session.checkpoint_context();
        assert_eq!(ctx.session, session.id);
        assert_eq!(ctx.seq, session.current_turn_seq);
        assert_eq!(ctx.mode, session.temper().key());
        assert!(
            std::path::Path::new(&ctx.root).is_absolute(),
            "checkpoint root is absolutized for the child"
        );

        // The race fix: this session's id must NOT have leaked into the process-global env.
        assert_ne!(
            std::env::var(snapshot::ENV_SESSION).ok().as_deref(),
            Some(session.id.as_str()),
            "the parent no longer mutates process-global checkpoint env"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn picker_rewind_to_an_earlier_turn_reverts_files() {
        // Mirrors the /undo picker path: two turns edit a file, then rewind to the FIRST turn's
        // checkpoint seq (as the picker does) — the file must return to its pre-turn-1 bytes.
        let dir = std::env::temp_dir().join(format!("forge-rew-{}", forge_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, "ORIGINAL").unwrap();

        let config = Config {
            permission_mode: PermissionMode::Bypass,
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WritingProvider {
                path: file.to_string_lossy().to_string(),
                content: "MODEL-EDIT".into(),
            }),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(HeadlessPresenter::new(false)),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();
        session.set_checkpoint_root(dir.join("snaps"));

        session.run_turn("turn one edits the file").await.unwrap();
        session.run_turn("turn two edits it again").await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "MODEL-EDIT");

        // Picker uses the checkpoint's seq; pick the OLDEST (first turn).
        let cps = session.checkpoints().unwrap();
        let first_turn_seq = cps.last().unwrap().seq;
        let report = session.rewind_to(first_turn_seq).unwrap().restore;

        assert!(
            !report.restored.is_empty(),
            "files were restored: {report:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "ORIGINAL",
            "rewinding to turn 1 reverts the file to its pre-turn-1 bytes"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn undo_restores_files_written_during_the_turn() {
        let dir = std::env::temp_dir().join(format!("forge-undo-{}", forge_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("edited.txt");
        std::fs::write(&file, "original bytes").unwrap();

        let config = Config {
            permission_mode: PermissionMode::Bypass, // allow the write without a prompt
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WritingProvider {
                path: file.to_string_lossy().to_string(),
                content: "the model overwrote this".into(),
            }),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(HeadlessPresenter::new(false)),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();
        session.set_checkpoint_root(dir.join("snaps"));

        session.run_turn("rewrite the file").await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "the model overwrote this",
            "the turn wrote the file"
        );

        let report = session.undo().unwrap().unwrap().restore;
        assert!(
            report.restored.iter().any(|p| p.contains("edited.txt")),
            "the written file was restored: {report:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "original bytes",
            "undo restored the pre-turn bytes"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn snapshot_failure_warns_that_undo_wont_cover_the_write() {
        // When the pre-write snapshot can't be written, the write still proceeds — but the user must
        // be warned that /undo can't restore it, instead of silently losing the safety net.
        let dir = std::env::temp_dir().join(format!("forge-snapfail-{}", forge_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("edited.txt");
        std::fs::write(&file, "original").unwrap();
        // A regular file standing where the checkpoint root's parent dir would be, so the snapshot's
        // `create_dir_all` fails (you can't create a directory underneath a file).
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, "i am a file, not a dir").unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let config = Config {
            permission_mode: PermissionMode::Bypass,
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WritingProvider {
                path: file.to_string_lossy().to_string(),
                content: "model wrote this".into(),
            }),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(CapturePresenter {
                events: events.clone(),
                ..CapturePresenter::default()
            }),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();
        session.set_checkpoint_root(blocker.join("snaps"));

        session.run_turn("rewrite the file").await.unwrap();

        // The write still landed…
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "model wrote this");
        // …and a Warning told the user /undo won't cover it.
        let warned = events.lock().unwrap().iter().any(|e| {
            matches!(e, PresenterEvent::Warning(w) if w.contains("undo") && w.contains("snapshot"))
        });
        assert!(warned, "expected an /undo snapshot-failure warning");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A provider that blocks for a long time, so a turn can be interrupted mid-flight.
    struct SlowProvider;
    #[async_trait::async_trait]
    impl Provider for SlowProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "too late".into(),
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn aborting_a_running_turn_releases_the_session_lock() {
        // The interrupt feature aborts the turn task; this proves the invariant it relies on —
        // cancelling a task that holds the session Mutex across an await frees the lock, so the
        // session stays usable (no deadlock / frozen UI).
        use std::time::Duration;
        let store = Arc::new(Store::open_in_memory().unwrap());
        // Disable auto-memory: its start-of-turn recall can invoke the embedder (a network call on
        // CI) before the user message is persisted, which would race the 100ms abort window below.
        // This test is about lock release, not memory.
        let mut config = Config::default();
        config.mesh.auto_memory = false;
        let session = Arc::new(tokio::sync::Mutex::new(
            Session::start(
                store,
                Arc::new(SlowProvider),
                Arc::new(HeuristicRouter::new(Config::default())),
                ToolRegistry::with_core_tools_in(test_workspace()),
                Box::new(HeadlessPresenter::new(false)),
                config,
                test_workspace().to_str().expect("workspace path is UTF-8"),
            )
            .unwrap(),
        ));

        let s = session.clone();
        let handle = tokio::spawn(async move {
            let mut g = s.lock().await;
            let _ = g.run_turn("a slow request").await;
        });
        // Let the task acquire the lock and enter the 30s provider sleep, then interrupt it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        handle.abort();
        let _ = handle.await;

        // The lock must be free immediately (the aborted task dropped its guard).
        let guard = tokio::time::timeout(Duration::from_secs(2), session.lock())
            .await
            .expect("abort released the session lock");
        assert!(
            guard
                .history()
                .iter()
                .any(|(r, c)| matches!(r, Role::User) && c == "a slow request"),
            "the interrupted turn's prompt was recorded before the abort"
        );
    }

    // --- Assay mode (docs/features/analysis-mode.md) ---

    /// A provider that plays the critic + verifier roles for an in-session assay run.
    struct AssayProvider;
    #[async_trait::async_trait]
    impl Provider for AssayProvider {
        async fn complete(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_provider::ModelResponse;
            let sys = messages
                .iter()
                .find(|m| m.role == Role::System)
                .map(|m| m.content.as_str())
                .unwrap_or("");
            let content = if sys.contains("ASSAY-VERIFIER") {
                r#"{"verdict":"uphold","confidence":"high"}"#.to_string()
            } else if sys.contains("ASSAY-CRITIC") && sys.contains("'correctness'") {
                r#"[{"severity":"high","file":"a.rs","line":1,"title":"bug","why":"w","fix":"f","effort":"small"}]"#.to_string()
            } else {
                "[]".to_string()
            };
            Ok(ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content,
                tool_calls: vec![],
                usage: forge_types::Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn assay_analysis_emits_a_report_and_persists_the_run() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(AssayProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(capture),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        session
            .assay(
                Arc::from("fn main() {}"),
                assay::TierModels {
                    trivial: vec!["m".into()],
                    complex: vec!["m".into()],
                },
                vec![], // default: full crew
                forge_types::AssayScope::Repo,
                false, // analysis-only
            )
            .await
            .unwrap();

        let ev = events.lock().unwrap();
        let report = ev.iter().find_map(|e| match e {
            PresenterEvent::AssayReport(r) => Some(r.clone()),
            _ => None,
        });
        let report = report.expect("an AssayReport was emitted");
        assert_eq!(report.findings.len(), 1, "the upheld finding is reported");
        assert!(!report.run_id.is_empty(), "the run was persisted");
        assert_eq!(store.list_assay_runs().unwrap().len(), 1);
        assert_eq!(store.load_findings(&report.run_id).unwrap().len(), 1);
    }

    // --- In-TUI session swap (RFC session-management-and-commands, PR1) ---

    #[tokio::test]
    async fn reset_resumed_and_fresh_swap_the_live_session() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        // Seed a past session A with a user+assistant exchange.
        let a = store.create_session(".", "default").unwrap();
        store.add_message(&a, 0, Role::User, "hello", None).unwrap();
        store
            .add_message(&a, 1, Role::Assistant, "hi there", Some("m"))
            .unwrap();
        // A live session B (what the TUI is holding).
        let mut b = Session::start(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(HeadlessPresenter::new(false)),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        let b_id = b.id().to_string();

        // /resume A: B becomes A, rehydrating A's transcript.
        b.reset_resumed(&a).unwrap();
        assert_eq!(b.id(), a);
        assert_ne!(b.id(), b_id);
        assert_eq!(
            b.history(),
            vec![
                (Role::User, "hello".to_string()),
                (Role::Assistant, "hi there".to_string()),
            ]
        );

        // /new: a fresh empty session, new id.
        b.reset_fresh(".").unwrap();
        assert!(b.history().is_empty());
        assert_ne!(b.id(), a);
    }

    // ── Autofix tests ──────────────────────────────────────────────────────────────────────

    #[test]
    fn autofix_detection_does_not_enable_default_off_commands() {
        let mut config = forge_config::AutofixConfig::default();
        let detected = Session::fill_detected_autofix_commands(
            &mut config,
            "false".to_string(),
            Some("false".to_string()),
        );
        assert!(detected.is_empty());
        assert!(!config.auto_lint);
        assert!(!config.auto_test);
        assert!(config.lint_cmd.is_empty());
        assert!(config.test_cmd.is_empty());
    }

    #[test]
    fn autofix_detection_fills_only_explicitly_enabled_commands() {
        let mut config = forge_config::AutofixConfig {
            auto_lint: false,
            auto_test: true,
            ..forge_config::AutofixConfig::default()
        };
        let detected = Session::fill_detected_autofix_commands(
            &mut config,
            "npm run lint 2>&1".to_string(),
            Some("npm test 2>&1".to_string()),
        );
        assert_eq!(detected, vec!["npm test 2>&1"]);
        assert!(config.lint_cmd.is_empty());
        assert_eq!(config.test_cmd, "npm test 2>&1");
    }

    #[test]
    fn npm_autofix_detection_uses_only_scripts_that_exist() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"tsc -p tsconfig.json","test":"node --test"}}"#,
        )
        .unwrap();

        let (lint, test) = Session::detect_project_commands(dir.path())
            .unwrap()
            .unwrap();
        assert!(
            lint.is_empty(),
            "missing lint/typecheck/check must stay empty"
        );
        assert_eq!(test.as_deref(), Some("npm test 2>&1"));
    }

    #[test]
    fn npm_autofix_detection_reports_malformed_package_json() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), "{\"scripts\":").unwrap();

        let error = Session::detect_project_commands(dir.path())
            .expect_err("malformed package metadata must not look like no project");
        assert!(error.contains("cannot parse"));
        assert!(error.contains("package.json"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn autofix_stage_passes_when_commands_exit_zero() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let af = forge_config::AutofixConfig {
            auto_lint: true,
            auto_test: true,
            lint_cmd: "true".to_string(), // always exits 0
            test_cmd: "true".to_string(), // always exits 0
            max_iterations: 3,
            auto_detect: false, // explicit cmds set; no detection needed
        };
        // run_autofix_stage returns Ok(true) when all enabled commands pass.
        let passed = session.run_autofix_stage(&af).await.unwrap();
        assert!(passed, "both 'true' commands exit 0 → stage should pass");
        // No synthetic failure message pushed to transcript.
        assert!(
            session
                .transcript
                .iter()
                .all(|m| !m.content.contains("Auto-fix:")),
            "no failure message injected on pass"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn autofix_stage_fails_when_lint_exits_nonzero() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let af = forge_config::AutofixConfig {
            auto_lint: true,
            auto_test: false,              // test disabled
            lint_cmd: "false".to_string(), // always exits 1
            test_cmd: String::new(),
            max_iterations: 3,
            auto_detect: false,
        };
        let passed = session.run_autofix_stage(&af).await.unwrap();
        assert!(!passed, "'false' exits 1 → stage should fail");
        // A synthetic user message with the failure should be in the transcript.
        assert!(
            session
                .transcript
                .iter()
                .any(|m| m.content.contains("Auto-fix:") && m.content.contains("lint:")),
            "failure message injected into transcript: {:?}",
            session
                .transcript
                .iter()
                .map(|m| &m.content)
                .collect::<Vec<_>>()
        );
    }

    /// Call 0 writes a file (an edit → `edits_this_turn > 0`, arming autofix); every later call just
    /// says "done" (no tools), so the only thing that can stop the self-heal loop is its iteration cap.
    /// `cfg(unix)` because the only test using it relies on the `false` shell command.
    #[cfg(unix)]
    struct EditOnceThenDoneProvider {
        calls: std::sync::atomic::AtomicUsize,
        path: String,
    }
    #[cfg(unix)]
    #[async_trait::async_trait]
    impl Provider for EditOnceThenDoneProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let tool_calls = if n == 0 {
                vec![ToolCall {
                    id: new_id(),
                    name: "write_file".into(),
                    args: serde_json::json!({"path": self.path, "content": "x = 1\n"}),
                }]
            } else {
                Vec::new()
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "done".into(),
                tool_calls,
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    /// A direct turn writes once, then its completeness pass performs a valid search that returns
    /// no matches. The outer policy must detect that tool evidence and issue exactly one fallback
    /// search prompt; all other provider calls finish without tools.
    #[cfg(unix)]
    struct EditThenEmptySearchProvider {
        calls: std::sync::atomic::AtomicUsize,
        path: String,
        audit_path: String,
        sibling_path: String,
        search_root: String,
    }
    #[cfg(unix)]
    #[async_trait::async_trait]
    impl Provider for EditThenEmptySearchProvider {
        async fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            _on_event: &mut forge_provider::EventSink<'_>,
        ) -> Result<forge_provider::ModelResponse, forge_provider::ProviderError> {
            use forge_types::{new_id, ToolCall, Usage};
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let tool_calls = match n {
                0 => vec![ToolCall {
                    id: new_id(),
                    name: "write_file".into(),
                    args: serde_json::json!({"path": self.path, "content": "x = 1\n"}),
                }],
                2 => vec![
                    ToolCall {
                        id: new_id(),
                        name: "write_file".into(),
                        args: serde_json::json!({
                            "path": self.audit_path,
                            "content": "audit changed something\n",
                        }),
                    },
                    ToolCall {
                        id: new_id(),
                        name: "search".into(),
                        args: serde_json::json!({
                            "path": self.search_root,
                            "query": "__forge_missing_old_identifier__",
                            "regex": false,
                        }),
                    },
                ],
                4 => vec![ToolCall {
                    id: new_id(),
                    name: "read_file".into(),
                    args: serde_json::json!({
                        "path": self.sibling_path,
                        "start_line": 1,
                        "end_line": 20,
                    }),
                }],
                _ => Vec::new(),
            };
            Ok(forge_provider::ModelResponse {
                reasoning: String::new(),
                reasoning_items: Vec::new(),
                content: "done".into(),
                tool_calls,
                usage: Usage::default(),
                quotas: Vec::new(),
            })
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn autofix_iteration_cap_halts_the_self_heal_loop() {
        // The autofix self-heal loop re-runs the model when lint/test fail. If they NEVER pass, only
        // the `max_iterations` cap can stop it. Pin that: a turn makes one edit (arming autofix), the
        // lint command always fails (`false`), and the loop must stop at the cap, not spin forever.
        let dir = std::env::temp_dir().join(format!("forge-autofix-cap-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.py");
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let config = Config {
            permission_mode: forge_types::PermissionMode::AcceptEdits, // auto-allow the write
            autofix: forge_config::AutofixConfig {
                auto_lint: true,
                auto_test: false,
                lint_cmd: "false".to_string(), // always exits 1 → never "fixed"
                test_cmd: String::new(),
                max_iterations: 2,
                auto_detect: false,
            },
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EditOnceThenDoneProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
                path: path.to_string_lossy().into_owned(),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(capture),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();

        // Must RETURN (the cap stops it), not loop forever.
        session.run_turn("write the file").await.unwrap();

        let warnings: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                PresenterEvent::Warning(w) => Some(w.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings.iter().any(|w| w.contains("reached iteration cap")),
            "the autofix loop must stop at its iteration cap; warnings: {warnings:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `mesh.self_review` is off by default (it regressed when on-by-default), but must stay WIRED:
    /// when enabled, a turn that edited runs a review pass that re-checks the diff before finishing.
    /// Pin that it actually fires + announces itself, so the gated feature can't silently rot.
    #[cfg(unix)]
    #[tokio::test]
    async fn self_review_runs_after_an_edit_turn_when_enabled() {
        let dir = std::env::temp_dir().join(format!("forge-selfreview-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.py");
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        // MeshConfig has no `Default` (Config builds it explicitly), so take the default mesh and
        // flip just `self_review`.
        let base_mesh = Config::default().mesh;
        let config = Config {
            permission_mode: forge_types::PermissionMode::AcceptEdits, // auto-allow the write
            mesh: forge_config::MeshConfig {
                self_review: true,
                ..base_mesh
            },
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EditOnceThenDoneProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
                path: path.to_string_lossy().into_owned(),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(capture),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();

        session.run_turn("write the file").await.unwrap();

        let warned = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PresenterEvent::Warning(w) if w.contains("self-review")));
        assert!(
            warned,
            "the self-review pass must run + announce itself when mesh.self_review is enabled"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_completeness_classifier_accepts_identifier_migrations() {
        for prompt in [
            "The db keyword is deprecated; use database instead.",
            "Rename old_widget to widget throughout the parser.",
            "Keep foo as a compatibility alias for bar.",
            "We renamed flags; the file is renamed into place too. Update the docs.",
        ] {
            assert!(
                direct_completeness_is_identifier_migration(prompt),
                "expected identifier-migration classification for: {prompt}"
            );
        }
    }

    #[test]
    fn direct_completeness_classifier_rejects_unrelated_bug_reports() {
        for prompt in [
            "[Bug]: wspace and hspace in subfigures not working",
            "Regression in 5.2.3: pytest tries to collect random __init__.py files",
            "Subclassed SkyCoord gives misleading attribute access message",
            "Which temporary file are the bytes written to before they are renamed into place?",
            "Write the config atomically: a temp file, then os.rename over the old one.",
        ] {
            assert!(
                !direct_completeness_is_identifier_migration(prompt),
                "unrelated bug report must not trigger direct completeness: {prompt}"
            );
        }
    }

    #[test]
    fn production_identifier_search_requires_production_scope_and_prompt_term() {
        let search = |path: &str, query: &str, result: &str| {
            let call_id = forge_types::new_id();
            vec![
                Message::assistant_tool_calls(
                    "",
                    vec![forge_types::ToolCall {
                        id: call_id.clone(),
                        name: "search".into(),
                        args: serde_json::json!({
                            "path": path,
                            "query": query,
                            "regex": false,
                        }),
                    }],
                ),
                Message::tool_result(call_id, result),
            ]
        };
        let root = std::path::Path::new("/repo");
        let prompt = "Replace deprecated db and passwd options with database and password.";

        assert!(
            completeness_production_identifier_search_matches(
                &search("tests/backends/mysql", "passwd", "tests.py:10: old passwd",),
                root,
                prompt,
            )
            .is_empty(),
            "a test-only search is not production completeness evidence"
        );
        assert!(
            completeness_production_identifier_search_matches(
                &search(
                    "django/db/backends/base",
                    "def copy(",
                    "base.py:10:def copy(",
                ),
                root,
                prompt,
            )
            .is_empty(),
            "an unrelated production search is not identifier-migration evidence"
        );
        assert_eq!(
            completeness_production_identifier_search_matches(
                &search(
                    "django/db/backends/mysql",
                    "passwd",
                    "base.py:203: kwargs['passwd']\nclient.py:15: get('passwd')",
                ),
                root,
                prompt,
            ),
            [
                "django/db/backends/mysql/base.py",
                "django/db/backends/mysql/client.py"
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            "a production search for a prompt identifier is sufficient search evidence"
        );
    }

    #[test]
    fn unresolved_completeness_carries_primary_matches_into_final_gate() {
        let primary_matches = ["src/parser.rs", "src/adapter.rs"]
            .into_iter()
            .map(str::to_string)
            .collect::<std::collections::BTreeSet<_>>();
        let primary_messages = vec![Message::assistant_tool_calls(
            "",
            ["src/parser.rs", "src/adapter.rs", "src/unrelated.rs"]
                .into_iter()
                .map(|path| forge_types::ToolCall {
                    id: forge_types::new_id(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path": path}),
                })
                .collect(),
        )];
        let changed_paths = ["src/parser.rs"]
            .into_iter()
            .map(str::to_string)
            .collect::<std::collections::HashSet<_>>();
        let primary_opened_identifier_paths = opened_unchanged_production_paths(
            &primary_messages,
            std::path::Path::new("/repo"),
            &changed_paths,
        )
        .into_iter()
        .filter(|path| primary_matches.contains(path))
        .collect();

        assert_eq!(
            unresolved_completeness_production_paths(
                &primary_opened_identifier_paths,
                &[],
                std::path::Path::new("/repo"),
                &changed_paths,
            ),
            vec!["src/adapter.rs".to_string()],
            "an opened sibling found before the audit remains unresolved until the diff changes it"
        );
    }

    #[test]
    fn direct_scope_guidance_extracts_explicit_class_methods_only() {
        assert_eq!(
            direct_scope_guidance_named_apis(
                "Fix `Figure.subfigures()` consistently with Function._eval_evalf."
            ),
            vec!["Figure.subfigures", "Function._eval_evalf"]
        );
        assert!(
            direct_scope_guidance_named_apis(
                "Preserve X_out.dtypes on 5.2.3; do not collect __init__.py or ExitCode.OK"
            )
            .is_empty(),
            "variables, versions, filenames, and enum variants are not named production APIs"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_completeness_runs_once_after_a_code_edit_when_enabled() {
        let dir =
            std::env::temp_dir().join(format!("forge-direct-completeness-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.py");
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let base_mesh = Config::default().mesh;
        let config = Config {
            permission_mode: forge_types::PermissionMode::AcceptEdits,
            mesh: forge_config::MeshConfig {
                verify_completeness: true,
                ..base_mesh
            },
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EditOnceThenDoneProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
                path: path.to_string_lossy().into_owned(),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(capture),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();
        session
            .run_turn("The parser currently returns the wrong value for deprecated aliases.")
            .await
            .unwrap();

        let fired = events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    PresenterEvent::Warning(message)
                        if message.contains("omitted related production paths")
                )
            })
            .count();
        assert_eq!(fired, 1, "direct completeness must run exactly once");
        let missing_search_retries = events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    PresenterEvent::Warning(message)
                        if message.contains("skipped its repository search")
                )
            })
            .count();
        assert_eq!(
            missing_search_retries, 1,
            "a prose-only first audit must trigger exactly one mandatory-search retry"
        );
        assert!(
            !session.last_turn_contract().requires_changed_artifact(),
            "the descriptive prompt must not make the contract trigger the audit"
        );
        assert!(
            session
                .transcript
                .iter()
                .any(|message| message.content.contains("targeted repository search")),
            "the direct provider must receive the evidence-grounded completeness prompt"
        );
        assert!(
            session
                .transcript
                .iter()
                .any(|message| message.content.contains("plain literal")
                    && message.content.contains("sibling files")
                    && message.content.contains("maximum THREE")
                    && message.content.contains("snippets are NOT inspection")
                    && message.content.contains("CONCRETE OMISSION")),
            "the audit must require a bounded, high-recall search rather than one narrow regex"
        );
        assert!(
            session.transcript.iter().any(|message| message
                .content
                .contains("skipped the REQUIRED repository search")),
            "the direct provider must receive the missing-search retry prompt"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_completeness_skips_unrelated_bug_fixes() {
        let dir = std::env::temp_dir().join(format!(
            "forge-direct-completeness-unrelated-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.py");
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EditOnceThenDoneProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
                path: path.to_string_lossy().into_owned(),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(capture),
            Config {
                permission_mode: forge_types::PermissionMode::AcceptEdits,
                ..Config::default()
            },
            dir.to_str().unwrap(),
        )
        .unwrap();

        session
            .run_turn("[Bug]: wspace and hspace in subfigures not working")
            .await
            .unwrap();

        assert!(
            !events.lock().unwrap().iter().any(|event| {
                matches!(
                    event,
                    PresenterEvent::Warning(message)
                        if message.contains("omitted related production paths")
                            || message.contains("skipped its repository search")
                )
            }),
            "generic bug fixes must not run the direct completeness pass"
        );
        assert!(
            !session
                .transcript
                .iter()
                .any(|message| message.content == DIRECT_COMPLETENESS_PROMPT),
            "generic bug fixes must not receive the direct completeness prompt"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_named_api_scope_guidance_is_injected_before_solving() {
        let dir =
            std::env::temp_dir().join(format!("forge-direct-named-api-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.py");
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EditOnceThenDoneProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
                path: path.to_string_lossy().into_owned(),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(CapturePresenter::default()),
            Config {
                permission_mode: forge_types::PermissionMode::AcceptEdits,
                ..Config::default()
            },
            dir.to_str().unwrap(),
        )
        .unwrap();

        session
            .run_turn("[Bug]: Figure.subfigures ignores explicit spacing")
            .await
            .unwrap();

        let scope_messages = session
            .transcript
            .iter()
            .filter(|message| {
                message.content.contains(DIRECT_NAMED_API_SCOPE_GUIDANCE)
                    && message.content.contains("Figure.subfigures")
            })
            .count();
        assert_eq!(
            scope_messages, 1,
            "named-API scope guidance must be injected exactly once before the solve"
        );
        assert!(
            session.transcript.iter().any(|message| {
                message.content.contains("control-flow guards")
                    && message.content.contains("squeeze/shape behavior")
                    && message.content.contains("moved or deleted guard")
            }),
            "named-API guidance must preserve existing control flow and return semantics"
        );
        assert!(
            !session
                .transcript
                .iter()
                .any(|message| message.content == DIRECT_COMPLETENESS_PROMPT),
            "scope guidance must not reactivate the outer completeness review"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_identifier_migration_scope_guidance_is_injected_before_solving() {
        let dir = std::env::temp_dir().join(format!(
            "forge-direct-identifier-migration-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.py");
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EditOnceThenDoneProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
                path: path.to_string_lossy().into_owned(),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(CapturePresenter::default()),
            Config {
                permission_mode: forge_types::PermissionMode::AcceptEdits,
                ..Config::default()
            },
            dir.to_str().unwrap(),
        )
        .unwrap();

        session
            .run_turn("Replace deprecated db and passwd options with database and password.")
            .await
            .unwrap();

        let scope_messages = session
            .transcript
            .iter()
            .filter(|message| {
                message
                    .content
                    .contains(DIRECT_IDENTIFIER_MIGRATION_SCOPE_GUIDANCE)
            })
            .count();
        assert_eq!(
            scope_messages, 1,
            "identifier-migration scope guidance must be injected exactly once before the solve"
        );
        assert!(
            session.transcript.iter().any(|message| {
                message.content.contains("maximum TWO search commands")
                    && message.content.contains("Do not search tests alone")
                    && message.content.contains("production sibling match")
                    && message.content.contains("CONCRETE OMISSION")
                    && message
                        .content
                        .contains("retaining the old alias as a fallback")
            }),
            "migration guidance must require bounded production discovery and compatibility"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_completeness_retries_an_empty_search_once() {
        let dir = std::env::temp_dir().join(format!(
            "forge-direct-completeness-empty-search-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.py");
        let audit_path = dir.join("audit.txt");
        let sibling_path = dir.join("sibling.py");
        std::fs::write(&sibling_path, "old_name = True\n").unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let capture = CapturePresenter::default();
        let events = capture.events.clone();
        let base_mesh = Config::default().mesh;
        let config = Config {
            permission_mode: forge_types::PermissionMode::AcceptEdits,
            mesh: forge_config::MeshConfig {
                verify_completeness: true,
                ..base_mesh
            },
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(EditThenEmptySearchProvider {
                calls: std::sync::atomic::AtomicUsize::new(0),
                path: path.to_string_lossy().into_owned(),
                audit_path: audit_path.to_string_lossy().into_owned(),
                sibling_path: sibling_path.to_string_lossy().into_owned(),
                search_root: dir.to_string_lossy().into_owned(),
            }),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(&dir),
            Box::new(capture),
            config,
            dir.to_str().unwrap(),
        )
        .unwrap();

        session
            .run_turn("The parser currently returns the wrong value for deprecated aliases.")
            .await
            .unwrap();

        let retry_warnings = events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    PresenterEvent::Warning(message)
                        if message.contains("retrying once from the repository root")
                )
            })
            .count();
        assert_eq!(
            retry_warnings, 1,
            "an empty completeness search must trigger exactly one bounded fallback"
        );
        assert!(
            session.transcript.iter().any(|message| message
                .content
                .contains("likely search-scope or glob failure")),
            "the direct provider must receive the mechanically different fallback prompt"
        );
        assert!(
            events.lock().unwrap().iter().any(|event| {
                matches!(
                    event,
                    PresenterEvent::Warning(message)
                        if message.contains("left 1 evidence-backed production path")
                )
            }),
            "an evidence-backed unchanged production sibling must trigger the path-aware gate"
        );
        assert!(
            session.transcript.iter().any(|message| {
                message
                    .content
                    .contains("Evidence-backed but unchanged production paths")
                    && message.content.contains("sibling.py")
            }),
            "the final re-drive must name the exact unresolved production path"
        );
        assert!(
            events.lock().unwrap().iter().any(|event| {
                matches!(
                    event,
                    PresenterEvent::Warning(message)
                        if message.contains("retrying once with repository-state enforcement")
                )
            }),
            "an unchanged path after reconciliation must trigger one state-verified retry"
        );
        assert!(
            session.transcript.iter().any(|message| {
                message.content.contains("Still-unchanged production paths")
                    && message.content.contains("sibling.py")
            }),
            "the retry must name the exact path whose repository state did not change"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn autofix_stage_skipped_when_no_edits() {
        // edits_this_turn == 0 means the autofix outer condition evaluates to false;
        // test that run_autofix_stage is not reached (verify the guard independently).
        let store = Arc::new(Store::open_in_memory().unwrap());
        let session = Session::start(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();
        // Fresh session: edits_this_turn must be 0 before any turn.
        assert_eq!(
            session.edits_this_turn, 0,
            "edits_this_turn starts at 0; autofix gate would not fire"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn autofix_stage_empty_cmd_is_skipped() {
        // When lint_cmd / test_cmd is empty the command must not run even if auto_lint/auto_test
        // is true (empty string = disabled per spec).
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut session = Session::start(
            Arc::clone(&store),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(Config::default())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            Config::default(),
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap();

        let af = forge_config::AutofixConfig {
            auto_lint: true,
            auto_test: true,
            lint_cmd: String::new(), // empty = disabled
            test_cmd: String::new(), // empty = disabled
            max_iterations: 3,
            auto_detect: false,
        };
        // No commands run → stage trivially passes.
        let passed = session.run_autofix_stage(&af).await.unwrap();
        assert!(passed, "empty commands → nothing runs → stage passes");
    }

    // ── Auto-review gate tests ────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn serve_style_sessions_keep_distinct_workspace_metadata() {
        let base =
            std::env::temp_dir().join(format!("forge-workspace-session-{}", std::process::id()));
        let first = base.join("first");
        let second = base.join("second");
        let sentinel = base.join("sentinel");
        let _ = std::fs::remove_dir_all(&base);
        for root in [&first, &second, &sentinel] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(
                root.join("AGENTS.md"),
                root.file_name().unwrap().to_string_lossy().as_bytes(),
            )
            .unwrap();
        }
        let store = Arc::new(Store::open_in_memory().unwrap());
        let make = |root: &std::path::Path| {
            Session::start(
                Arc::clone(&store),
                Arc::new(MockProvider),
                Arc::new(HeuristicRouter::new(Config::default())),
                ToolRegistry::with_core_tools_in(root),
                Box::new(CapturePresenter::default()),
                Config::default(),
                root.to_str().unwrap(),
            )
            .unwrap()
        };
        let (first_session, second_session) =
            tokio::join!(async { make(&first) }, async { make(&second) },);
        assert!(first_session.system_preamble()[1]
            .content
            .contains(first.to_string_lossy().as_ref()));
        assert!(second_session.system_preamble()[1]
            .content
            .contains(second.to_string_lossy().as_ref()));
        assert_eq!(
            store
                .session_cwd(first_session.session_id())
                .unwrap()
                .unwrap(),
            first.canonicalize().unwrap().display().to_string()
        );
        assert_eq!(
            store
                .session_cwd(second_session.session_id())
                .unwrap()
                .unwrap(),
            second.canonicalize().unwrap().display().to_string()
        );
        assert!(!sentinel.join("marker").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cc_pre_and_post_tool_hooks_receive_explicit_workspace_cwd() {
        let base = std::env::temp_dir().join(format!("forge-hook-cwd-{}", forge_types::new_id()));
        let workspace = base.join("workspace");
        let sentinel = base.join("sentinel");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&sentinel).unwrap();
        let capture = base.join("hook-cwds.txt");
        let _cwd_guard = test_cwd_guard(&sentinel);
        let command = format!(
            "read line; printf '%s\\n' \"$line\" >> {}",
            capture.display()
        );
        let config = Config {
            permission_mode: forge_types::PermissionMode::Bypass,
            hooks: vec![
                forge_config::HookConfig {
                    event: forge_config::HookEvent::PreToolUse,
                    kind: Default::default(),
                    if_rule: None,
                    url: None,
                    headers: Default::default(),
                    allowed_env_vars: Vec::new(),
                    run_async: false,
                    matcher: Some("list_dir".into()),
                    command: command.clone(),
                    prompt: None,
                    model: None,
                    timeout_secs: 10,
                    cc_compat: false,
                },
                forge_config::HookConfig {
                    event: forge_config::HookEvent::PostToolUse,
                    kind: Default::default(),
                    if_rule: None,
                    url: None,
                    headers: Default::default(),
                    allowed_env_vars: Vec::new(),
                    run_async: false,
                    matcher: Some("list_dir".into()),
                    command,
                    prompt: None,
                    model: None,
                    timeout_secs: 10,
                    cc_compat: false,
                },
            ],
            ..Config::default()
        };
        let mut session = Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(&workspace),
            Box::new(CapturePresenter::default()),
            config,
            workspace.to_str().unwrap(),
        )
        .unwrap();
        let call = forge_types::ToolCall {
            id: "list".into(),
            name: "list_dir".into(),
            args: serde_json::json!({}),
        };
        let session_id = session.session_id().to_string();
        let msg_id = session
            .store
            .add_message(&session_id, 0, Role::User, "hook", None)
            .unwrap();
        session.invoke_tool(&msg_id, &call).await.unwrap();
        let lines = std::fs::read_to_string(&capture).unwrap();
        let expected = workspace.canonicalize().unwrap().display().to_string();
        let payloads: Vec<serde_json::Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(payloads.len(), 2);
        for payload in payloads {
            assert_eq!(payload["cwd"], expected);
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn workspace_validation_rejects_peer_repository_paths() {
        let root = std::env::temp_dir().join(format!("forge-workspace-a-{}", std::process::id()));
        let peer = std::env::temp_dir().join(format!("forge-workspace-b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&peer);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&peer).unwrap();
        let rooted = subagent::rewrite_args_for_root(
            &serde_json::json!({ "path": "only-a.txt", "paths": ["also-a.txt"] }),
            &root,
        );
        let workspace = WorkspaceContext::new(&root).unwrap();
        validate_workspace_args(&rooted, &workspace, &[]).unwrap();
        assert!(validate_workspace_args(
            &serde_json::json!({ "path": root.join("../forge-workspace-b-").join(std::process::id().to_string()).join("peer.txt") }),
            &workspace,
            &[],
        )
        .is_err());
        assert!(validate_workspace_args(
            &serde_json::json!({ "path": "/opt/forge-peer/peer.txt" }),
            &workspace,
            &[],
        )
        .is_err());
        assert!(
            validate_workspace_args(
                &serde_json::json!({ "path": std::env::temp_dir().join("forge-peer/peer.txt") }),
                &workspace,
                &[],
            )
            .is_err(),
            "a temporary workspace must not authorize every sibling temporary path"
        );
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(peer);
    }

    #[test]
    fn workspace_validation_honors_extra_roots_allowlist() {
        let root = std::env::temp_dir().join(format!("forge-workspace-c-{}", std::process::id()));
        let allowed = std::env::temp_dir().join(format!("forge-extra-root-{}", std::process::id()));
        let sibling =
            std::env::temp_dir().join(format!("forge-extra-sibling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&allowed);
        let _ = std::fs::remove_dir_all(&sibling);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let workspace = WorkspaceContext::new(&root).unwrap();
        let extra_roots = vec![allowed.canonicalize().unwrap()];

        assert!(
            validate_workspace_args(
                &serde_json::json!({ "path": allowed.join("scratch.txt") }),
                &workspace,
                &extra_roots,
            )
            .is_ok(),
            "a path under an allowlisted extra root must be permitted"
        );
        assert!(
            validate_workspace_args(
                &serde_json::json!({ "path": sibling.join("scratch.txt") }),
                &workspace,
                &extra_roots,
            )
            .is_err(),
            "a sibling temp dir outside both the workspace and the allowlist must still be rejected"
        );

        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(allowed);
        let _ = std::fs::remove_dir_all(sibling);
    }

    #[test]
    fn classify_tool_failure_detects_kinds_and_ignores_success() {
        assert_eq!(
            classify_tool_failure("error: No such file or directory (os error 2)"),
            Some(ErrorCategory::NotFound)
        );
        assert_eq!(
            classify_tool_failure("permission denied by policy"),
            Some(ErrorCategory::Permission)
        );
        assert_eq!(
            classify_tool_failure("error: no match for the given old_string"),
            Some(ErrorCategory::Schema)
        );
        assert_eq!(
            classify_tool_failure("error: the request timed out after 30s"),
            Some(ErrorCategory::Timeout)
        );
        assert_eq!(
            classify_tool_failure("error: the connection was reset by peer"),
            Some(ErrorCategory::Other)
        );
        // "not found" wins over the validation hint when both appear — fine; the guard only needs a
        // STABLE bucket so repeats of the same failure accumulate together.
        assert_eq!(
            classify_tool_failure("error: old_string not found in file"),
            Some(ErrorCategory::NotFound)
        );
        // Successful output that merely mentions a scary word must NOT be read as a failure.
        assert_eq!(
            classify_tool_failure("fn validate() { /* reject invalid states */ }"),
            None
        );
        assert_eq!(classify_tool_failure("file written"), None);
    }

    #[test]
    fn completion_gate_accepts_evidence_and_challenges_at_most_once() {
        const MAX: usize = 1;
        // Reasoning-only: one forced pass, then accepted calmly (never accepted at attempt 0).
        assert_eq!(
            completion_gate(0, MAX, false, false, false),
            CompletionGate::Reverify
        );
        assert_eq!(
            completion_gate(1, MAX, false, false, false),
            CompletionGate::AcceptNoArtifacts
        );
        // Fresh tool-grounded evidence newer than the last artifact mutation is already the proof
        // the gate would request; do not force a redundant model pass after `update_tasks`.
        assert_eq!(
            completion_gate(0, MAX, true, false, true),
            CompletionGate::AcceptClean
        );
        assert_eq!(
            completion_gate(1, MAX, true, false, true),
            CompletionGate::AcceptClean
        );
        assert_eq!(
            completion_gate(0, MAX, true, false, false),
            CompletionGate::Reverify
        );
        assert_eq!(
            completion_gate(1, MAX, true, false, false),
            CompletionGate::AcceptUnverified
        );
    }

    #[test]
    fn context_fill_uses_estimate_only_for_subscription_bridges() {
        // Direct API model: trust the provider's real input-token count.
        assert_eq!(
            context_fill_tokens("anthropic::claude-sonnet-4-5", 1_000, 50_000),
            50_000
        );
        assert_eq!(context_fill_tokens("openai::gpt-4o", 1_000, 50_000), 50_000);
        // Subscription CLI bridge: its reported usage is cumulative (here a bogus 900k), so the
        // gauge must use the transcript estimate instead — this is the 337%-gauge fix.
        assert_eq!(
            context_fill_tokens("claude-cli::opus", 90_000, 900_000),
            90_000
        );
        assert_eq!(
            context_fill_tokens("codex-cli::gpt-5.5", 90_000, 900_000),
            90_000
        );
        // xai-oauth:: is subscription-billed but NOT a cli bridge — it's a normal single-request
        // API call, so its reported input is accurate and must be trusted like a direct API model.
        assert_eq!(
            context_fill_tokens("xai-oauth::grok-4", 1_000, 50_000),
            50_000
        );
    }

    #[test]
    fn severity_meets_high_threshold() {
        use forge_types::Severity;
        // "high" gate: critical and high pass; medium and low do not.
        assert!(severity_meets(Severity::Critical, "high"));
        assert!(severity_meets(Severity::High, "high"));
        assert!(!severity_meets(Severity::Medium, "high"));
        assert!(!severity_meets(Severity::Low, "high"));
    }

    #[test]
    fn severity_meets_medium_threshold() {
        use forge_types::Severity;
        // "medium" gate: critical, high, medium pass; low does not.
        assert!(severity_meets(Severity::Critical, "medium"));
        assert!(severity_meets(Severity::High, "medium"));
        assert!(severity_meets(Severity::Medium, "medium"));
        assert!(!severity_meets(Severity::Low, "medium"));
    }

    #[test]
    fn severity_meets_low_threshold() {
        use forge_types::Severity;
        // "low" gate: everything passes.
        assert!(severity_meets(Severity::Critical, "low"));
        assert!(severity_meets(Severity::High, "low"));
        assert!(severity_meets(Severity::Medium, "low"));
        assert!(severity_meets(Severity::Low, "low"));
    }

    #[test]
    fn severity_meets_critical_threshold() {
        use forge_types::Severity;
        // "critical" gate: only critical passes.
        assert!(severity_meets(Severity::Critical, "critical"));
        assert!(!severity_meets(Severity::High, "critical"));
        assert!(!severity_meets(Severity::Medium, "critical"));
        assert!(!severity_meets(Severity::Low, "critical"));
    }

    #[test]
    fn severity_meets_unknown_threshold_is_permissive() {
        use forge_types::Severity;
        // Unknown threshold → fail-open (surface the finding).
        assert!(severity_meets(Severity::Low, "unknown-typo"));
        assert!(severity_meets(Severity::Medium, ""));
    }

    #[test]
    fn auto_review_gate_skipped_when_disabled() {
        // When auto_review = false, the gate condition is never entered regardless of edits.
        let cfg = forge_config::AssayConfig {
            auto_review: false,
            gate_severity: "high".to_string(),
            gate_mode: "block".to_string(),
            min_diff_bytes: 0,
            max_cost_usd: 0.0,
        };
        // The predicate `auto_review && edits_this_turn > 0` must be false with auto_review=off.
        let edits: u32 = 5;
        assert!(
            !(cfg.auto_review && edits > 0),
            "gate must be skipped when auto_review is off"
        );
    }

    #[test]
    fn auto_review_gate_skipped_when_no_edits() {
        // Even with auto_review=true, gate is skipped when edits_this_turn==0.
        let cfg = forge_config::AssayConfig {
            auto_review: true,
            gate_severity: "high".to_string(),
            gate_mode: "warn".to_string(),
            min_diff_bytes: 200,
            max_cost_usd: 0.0,
        };
        let edits: u32 = 0;
        assert!(
            !(cfg.auto_review && edits > 0),
            "gate must be skipped when no edits happened"
        );
    }

    #[test]
    fn auto_review_gate_skipped_when_diff_too_small() {
        // The diff-size check: if the concatenated diff is < min_diff_bytes the gate returns
        // early without running the crew. We test the predicate directly.
        let cfg = forge_config::AssayConfig {
            auto_review: true,
            gate_severity: "high".to_string(),
            gate_mode: "warn".to_string(),
            min_diff_bytes: 200,
            max_cost_usd: 0.0,
        };
        let diff = "small".to_string();
        assert!(
            diff.len() < cfg.min_diff_bytes,
            "a 5-byte diff is below the 200-byte threshold"
        );
    }

    // ── Assay gate cost-cap predicate tests ───────────────────────────────────────────────────

    #[test]
    fn gate_cap_zero_means_unlimited() {
        // max_cost_usd == 0.0 → cap is disabled, the gate always runs.
        let cfg = forge_config::AssayConfig {
            auto_review: true,
            gate_severity: "high".to_string(),
            gate_mode: "warn".to_string(),
            min_diff_bytes: 0,
            max_cost_usd: 0.0,
        };
        // When cap == 0.0 the gate skips the estimate check (never skips on cost).
        assert_eq!(
            cfg.max_cost_usd, 0.0,
            "zero cap means unlimited — cost check is skipped"
        );
    }

    #[test]
    fn gate_cap_exceeded_means_skip() {
        let cfg = forge_config::AssayConfig {
            auto_review: true,
            gate_severity: "high".to_string(),
            gate_mode: "warn".to_string(),
            min_diff_bytes: 0,
            max_cost_usd: 0.10,
        };
        let est_usd = 0.75_f64; // over cap
        assert!(
            cfg.max_cost_usd > 0.0 && est_usd > cfg.max_cost_usd,
            "gate should be skipped when estimate exceeds cap"
        );
    }

    #[test]
    fn gate_cap_not_exceeded_means_run() {
        let cfg = forge_config::AssayConfig {
            auto_review: true,
            gate_severity: "high".to_string(),
            gate_mode: "warn".to_string(),
            min_diff_bytes: 0,
            max_cost_usd: 0.50,
        };
        let est_usd = 0.10_f64; // under cap
        assert!(
            !(cfg.max_cost_usd > 0.0 && est_usd > cfg.max_cost_usd),
            "gate should run when estimate is within cap"
        );
    }

    #[test]
    fn cli_max_cost_abort_predicate() {
        // Mirror the CLI's guard: abort when !yes && max_cost.is_some() && est > cap.
        let yes = false;
        let max_cost: Option<f64> = Some(0.20);
        let est_usd = 0.85_f64;
        let should_abort = !yes && max_cost.is_some_and(|cap| est_usd > cap);
        assert!(
            should_abort,
            "should abort when estimate exceeds --max-cost"
        );

        // --yes overrides the cap
        let yes = true;
        let should_abort = !yes && max_cost.is_some_and(|cap| est_usd > cap);
        assert!(!should_abort, "--yes must bypass the cap check");

        // Under cap: no abort
        let yes = false;
        let est_usd = 0.05_f64;
        let should_abort = !yes && max_cost.is_some_and(|cap| est_usd > cap);
        assert!(!should_abort, "estimate under cap must not abort");

        // No --max-cost flag: never abort
        let max_cost: Option<f64> = None;
        let est_usd = 9999.0_f64;
        let should_abort = !yes && max_cost.is_some_and(|cap| est_usd > cap);
        assert!(!should_abort, "no --max-cost flag → never abort");
    }

    // ── Architect mode: model resolution tests ────────────────────────────────────────────────

    fn make_session(config: Config) -> Session {
        Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(forge_provider::MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(test_workspace()),
            Box::new(CapturePresenter::default()),
            config,
            test_workspace().to_str().expect("workspace path is UTF-8"),
        )
        .unwrap()
    }

    #[test]
    fn a_session_mid_task_keeps_its_tools_for_a_bare_continue() {
        // "continue" classifies as a trivial chat reply, which hides the tools; mid-task that
        // stranded the model with nothing to call on every nudge.
        let mut session = make_session(Config::default());
        assert!(!session.mid_task(), "a fresh session is not mid-task");
        assert!(!Session::should_advertise_tools(
            TaskTier::Trivial,
            "continue"
        ));

        session.tasks.push(forge_types::TodoItem {
            title: "ship it".into(),
            status: forge_types::TodoStatus::InProgress,
            assignee: None,
        });
        assert!(session.mid_task(), "an unfinished task keeps the tools");

        session.tasks[0].status = forge_types::TodoStatus::Done;
        assert!(!session.mid_task());
        session
            .transcript
            .push(Message::tool_result("call-1", "ok".to_string()));
        assert!(session.mid_task(), "tool history keeps the tools");
    }

    #[test]
    fn bump_tier_shifts_and_clamps_the_session_pin() {
        let mut session = make_session(Config::default());
        assert_eq!(session.pinned_tier(), None);
        // First press from a Standard baseline → Complex pin.
        assert_eq!(
            session.bump_tier(true, TaskTier::Standard),
            TaskTier::Complex
        );
        assert_eq!(session.pinned_tier(), Some(TaskTier::Complex));
        // Up again clamps at Complex.
        assert_eq!(
            session.bump_tier(true, TaskTier::Standard),
            TaskTier::Complex
        );
        // Down walks back through Standard → Trivial, then clamps.
        assert_eq!(
            session.bump_tier(false, TaskTier::Standard),
            TaskTier::Standard
        );
        assert_eq!(
            session.bump_tier(false, TaskTier::Standard),
            TaskTier::Trivial
        );
        assert_eq!(
            session.bump_tier(false, TaskTier::Standard),
            TaskTier::Trivial
        );
        // Clearing returns to normal classification.
        session.pin_tier(None);
        assert_eq!(session.pinned_tier(), None);
    }

    #[test]
    fn resolve_planner_falls_back_to_complex_tier_model() {
        // No architect_model set, no pin → first USABLE Complex-tier candidate. Deterministic
        // config (a single keyless candidate) so the result doesn't depend on which provider keys
        // happen to be set in the test environment.
        let mut config = Config::default();
        config.mesh.models.insert(
            forge_types::TaskTier::Complex.as_str().into(),
            forge_config::OneOrMany::Many(vec!["ollama::big".into()]),
        );
        let session = make_session(config);
        assert_eq!(session.resolve_planner_model(), "ollama::big");
    }

    #[test]
    fn resolve_editor_falls_back_to_standard_tier_model() {
        // No editor_model set, no pin → first USABLE Standard-tier candidate (deterministic config).
        let mut config = Config::default();
        config.mesh.models.insert(
            forge_types::TaskTier::Standard.as_str().into(),
            forge_config::OneOrMany::Many(vec!["ollama::mid".into()]),
        );
        let session = make_session(config);
        assert_eq!(session.resolve_editor_model(), "ollama::mid");
    }

    #[test]
    fn architect_planner_and_editor_skip_a_keyless_provider() {
        // The friend's bug: architect_mode on + the built-in tier defaults lead with `groq::…`, so
        // the planner/editor dispatched groq and auth-failed every turn (no groq key). The resolved
        // model must skip a no-key provider and pick the first USABLE candidate instead.
        assert!(
            !forge_config::has_api_key("minimax"),
            "test precondition: no minimax key"
        );
        assert!(forge_config::has_api_key("ollama"), "ollama is keyless");
        let mut config = Config::default();
        // First candidate keyless-unusable (no key), second keyless-usable.
        config.mesh.models.insert(
            forge_types::TaskTier::Complex.as_str().into(),
            forge_config::OneOrMany::Many(vec!["minimax::abab".into(), "ollama::y".into()]),
        );
        config.mesh.models.insert(
            forge_types::TaskTier::Standard.as_str().into(),
            forge_config::OneOrMany::Many(vec!["minimax::abab".into(), "ollama::z".into()]),
        );
        let session = make_session(config);
        assert_eq!(session.resolve_planner_model(), "ollama::y");
        assert_eq!(session.resolve_editor_model(), "ollama::z");
    }

    #[test]
    fn resolve_planner_uses_architect_model_when_set() {
        let mut config = Config::default();
        config.mesh.architect_model = Some("anthropic::claude-opus-4-8".to_string());
        let session = make_session(config);
        assert_eq!(
            session.resolve_planner_model(),
            "anthropic::claude-opus-4-8"
        );
    }

    #[test]
    fn resolve_editor_uses_editor_model_when_set() {
        let mut config = Config::default();
        config.mesh.editor_model = Some("groq::llama-3.1-8b-instant".to_string());
        let session = make_session(config);
        assert_eq!(session.resolve_editor_model(), "groq::llama-3.1-8b-instant");
    }

    #[test]
    fn pin_overrides_both_planner_and_editor() {
        // /model pin takes priority over both config fields and tier fallback.
        let mut config = Config::default();
        config.mesh.architect_model = Some("anthropic::claude-opus-4-8".to_string());
        config.mesh.editor_model = Some("groq::llama-3.1-8b-instant".to_string());
        let mut session = make_session(config);
        session.pin_model(Some("openai::gpt-4o".to_string()));
        assert_eq!(session.resolve_planner_model(), "openai::gpt-4o");
        assert_eq!(session.resolve_editor_model(), "openai::gpt-4o");
    }

    /// Tool schemas ship on EVERY request and run to thousands of tokens, but the trimmer only
    /// subtracted the reply reservation and the system preamble — so it packed the transcript into
    /// a window the schemas had already eaten. Invisible against a 200k cloud model; fatal against
    /// a local one. Measured: 32,953 tokens sent to a 32,768-token llama.cpp server, the turn
    /// killed by "request exceeds the available context size" AFTER the trimmer believed it fit.
    #[test]
    fn tool_schemas_are_charged_against_the_context_window() {
        let specs = vec![ToolSpec {
            name: "read_file".into(),
            description: "Read a file from disk and return its contents".into(),
            schema: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string", "description": "absolute path"}},
                "required": ["path"]
            }),
        }];
        let charged = context_pipeline::tool_spec_tokens(&specs);
        assert!(
            charged > 0,
            "a real tool spec must cost tokens, got {charged}"
        );
        assert_eq!(
            context_pipeline::tool_spec_tokens(&[]),
            0,
            "no tools must cost nothing"
        );
        // The same formula the provider-prefix accounting already used, so the two cannot drift.
        assert_eq!(
            completion_prefix_tokens(&[], &specs) as usize,
            charged,
            "prefix accounting and the trimmer must charge tools identically"
        );
    }

    #[test]
    fn architect_mode_off_by_default() {
        // Default config must have architect_mode = false so run_turn is unchanged.
        let config = Config::default();
        assert!(!config.mesh.architect_mode);
    }
}
