// Typed HTTP client for the Forge daemon (`forge serve`). See BUILD_PLAN.md §1.2.
//
// Auth: the daemon token is a URL PATH SEGMENT, not a header — baseUrl already looks like
// `https://host:port/<token>`. Every function here takes `baseUrl` as its first argument;
// callers get it from `useAuth()` (src/lib/auth.tsx). No fetch happens outside this file
// (UI_RULES.md #3).
//
// Types mirror the serde struct field names VERBATIM (snake_case) — do not camelCase the
// wire (UI_RULES.md #4).

import { providerKeyPath } from "./providerKeys";
import { parseNoticesResponse, type NoticesResponse } from "./notices/core";
import type { Crew, CrewBody } from "./crews";
import { noteHostResponse } from "./hostStatus";
import { tFetch, TWebSocket } from "./transport";
import type { DaemonUpdateInfo } from "./updateBanner";
import { offsetChanges } from "./usageActivity";
import type { HostPressure, ReclaimOutcome, WorktreeGate } from "./hostPressure";

export class ApiError extends Error {
  status: number;
  body: unknown;

  constructor(status: number, message: string, body?: unknown) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.body = body;
  }
}

// ---------------------------------------------------------------------------
// Wire types (verbatim field names)
// ---------------------------------------------------------------------------

export interface ConfigResponse {
  fields: ConfigField[];
  /** A saved setting that cannot work yet (an expert model without its budget), keyed by field.
   * Absent on older daemons and when nothing is wrong. */
  warnings?: ConfigWarning[];
}

export interface ConfigWarning {
  key: string;
  text: string;
}

export interface HostIdentity {
  hostname: string;
  /** Added in Forge 0.1 diagnostics; optional so older daemons remain pairable. */
  version?: string;
  /** Remote session protocol spoken by this daemon. */
  protocol?: number;
  /** Newest release this daemon has seen when it is newer than the daemon itself. */
  update_available?: string | null;
  /** Disk and memory pressure on the host; absent from daemons that predate the sampler. */
  pressure?: HostPressure | null;
  /** What the host does for PRs and Ship over Anywhere; absent from a host that predates them. */
  ship?: { pr: boolean; over_relay: boolean };
}

export interface DiagnosticsResponse {
  checked_at: number;
  host: {
    hostname: string;
    version: string;
    protocol: number;
    pid: number;
    process_uptime_secs: number;
    os: string;
    arch: string;
  };
  resources: {
    process_memory_bytes: number;
    process_virtual_memory_bytes: number;
    system_total_memory_bytes: number;
    system_available_memory_bytes: number;
    cpu_count: number;
    load_average_one: number;
    load_average_five: number;
    load_average_fifteen: number;
  };
  runtime: {
    sessions: number;
    busy_sessions: number;
    waiting_sessions: number;
    terminals: number;
    terminal_clients: number;
    web_push_ready: boolean;
    native_push_ready: boolean;
  };
  checks: {
    id: string;
    status: "ok" | "warn";
    label: string;
    detail: string;
    fix: string | null;
  }[];
}

export interface ConfigField {
  key: string;
  group: string;
  field_type: "bool" | "int" | "float" | "enum" | "list" | "json" | "text";
  label: string;
  help: string | null;
  options: string[];
  value: string;
  default: string;
  modified: boolean;
  source: "project" | "user" | "default";
}

export interface UpdateConfigRequest {
  key: string;
  value?: string;
  scope: "user" | "project";
}

export interface SkillRow { name: string; description: string; scope: "builtin" | "user" | "project"; tier: string | null; resources: number; uses: number; pack: string | null; }

/** A declared workflow parameter (`meta.args`). `arg_type` is the author's free-form type word —
 * the wire field is not called `type` because that is a Rust keyword. */
export interface WorkflowArg { name: string; arg_type: string | null; required: boolean; description: string | null; default: string | null; }
/** One recorded run of a saved workflow, read from the `workflow_run` rows `run_saved_workflow`
 * writes — real runs only, never reconstructed.
 *
 * `status` is the honest verdict and the ONLY field that says whether a run is still going:
 * `finished_at` is null both while a run is live AND on a crash-interrupted one whose end moment
 * was never observed. `ok` is the coarse boolean (null for `running` and `interrupted`, which
 * reported no outcome at all). `phases`/`agents`/`cost_usd` are the run's own counts, closed out
 * when it finished — 0 on a run that is still going, and a real 0 on one that reported none. */
export interface WorkflowRun {
  started_at: number;
  finished_at: number | null;
  ok: boolean | null;
  summary: string | null;
  status: "running" | "ok" | "failed" | "interrupted";
  /** The session the run happened in, so its transcript can be opened. */
  session_id: string;
  phases: number;
  agents: number;
  cost_usd: number;
}
/** `runs` is newest-first and capped by the daemon (10 today). Empty for a workflow that has
 * never run on this machine, or that was only ever run inline via the `run_workflow` tool (which
 * authors an anonymous script belonging to no library entry). */
export interface WorkflowRow { name: string; description: string; when_to_use: string | null; phases: string[]; args: WorkflowArg[]; runs: WorkflowRun[]; }
export interface HookRow { event: string; matcher: string | null; command: string; timeout_secs: number; cc_compat: boolean; }
export interface ModelsResponse {
  catalog: "available" | "unavailable";
  providers: ModelProvider[];
  /** Epoch second the served catalog was discovered on the host. Absent from a daemon older than
   * this field — treat as "age unknown", not "stale". */
  refreshed_at?: number | null;
  /** The daemon is rediscovering behind this answer; a follow-up fetch returns a newer catalog. */
  refreshing?: boolean;
  /** `[mesh] disabled` entries (hidden models/providers). Disabled ids are absent from `providers`. */
  disabled?: string[];
  /** `[mesh] favorites` model ids. */
  favorites?: string[];
}
export interface ModelProvider {
  provider: string;
  models: ModelRow[];
  /** Set when the WHOLE provider is excluded from routing (a bad credential benches every alias
   * at once). Keyed by provider, so it matches no model id — see `catalogModels`. */
  excluded?: { until_epoch: number; reason: string } | null;
}
export interface ModelRow { id: string; name: string; frontier: boolean; free: boolean; paid: boolean; subscription: boolean; estimated_cost_usd: number; health: { until_epoch: number; reason: string } | null; tier?: "trivial" | "standard" | "complex"; benchmark_intelligence?: number | null; benchmark_coding?: number | null; context_window?: number | null; }
export interface SessionTreeRow { id: string; title: string | null; forked_from: string | null; forked_at_seq: number | null; created_at: number; }
export interface PlanRow { session_id: string; session_title: string; title: string; steps: { title: string; detail: string }[]; notes: string | null; }

// --- Direct-only provider/account management (crates/forge-cli/src/serve/serve_providers.rs) ---

export type ProviderKind = "api_key" | "custom" | "azure" | "oauth" | "cli" | "local";
export type ProviderAuthStatus = "configured" | "missing" | "expired" | "unverified" | "ready" | "stopped";
export interface ProviderOAuthAccount {
  id: string;
  active: boolean;
  expires_at: number | null;
  expiry_status: "valid" | "expired" | "unknown";
}
export interface ProviderRow {
  id: string;
  label: string;
  kind: ProviderKind;
  enabled: boolean;
  configured: boolean;
  auth_status: ProviderAuthStatus;
  keyless: boolean;
  env_var: string | null;
  environment_key_present: boolean;
  stored_key_fingerprints: string[];
  free: boolean;
  endpoint: string | null;
  azure_resource: string | null;
  azure_api_version: string | null;
  models: string[];
  accounts: ProviderOAuthAccount[];
  login_command: string | null;
  installed: boolean | null;
  version: string | null;
  serving: boolean | null;
  restart_required: boolean;
  /** Set when the provider itself refused this key; cleared by the next success. Optional so an
   * older daemon, which never sends it, still type-checks as "no verdict". */
  key_verdict?: ProviderKeyVerdict | null;
}
export interface ProviderKeyVerdict {
  status: "expired" | "rejected" | "quota";
  headline: string;
  reason: string;
  first_seen: number;
  last_seen: number;
}
export interface ProvidersResponse {
  direct_only: true;
  restart_required: boolean;
  notice: string | null;
  providers: ProviderRow[];
}
export interface StoreProviderKeyRequest { provider: string; key: string; mode: "append" | "replace"; }
export interface SetProviderEnabledRequest { provider: string; enabled: boolean; }
export interface OAuthAccountRequest { provider: "codex-oauth" | "xai-oauth"; account_id: string; }
export interface CustomProviderRequest {
  namespace: string;
  base_url: string;
  api_key_env?: string;
  free?: boolean;
  models?: string[];
  label?: string;
}
export interface AzureProviderRequest {
  resource?: string;
  endpoint?: string;
  api_version?: string;
  api_key_env?: string;
  deployments?: string[];
  free?: boolean;
  label?: string;
}

export interface CreateMcpServerRequest { name: string; transport: "stdio" | "http" | "sse"; command?: string; args?: string[]; url?: string; token_env?: string; }

export interface McpResponse { servers: McpServerRow[]; builtins?: McpBuiltinRow[]; allowed_servers: string[]; allowed_tools: string[]; call_timeout_secs: number; connect_timeout_secs: number; }
// `editable` is false for a server the daemon resolves from somewhere other than the mcp.toml
// files it writes (an imported `.mcp.json`) — PATCH would 404, so the row stays read-only.
// Optional: a pre-v9 daemon omits it, and an absent flag must not disable a working toggle.
export interface McpServerRow { name: string; transport: "stdio" | "http" | "sse"; enabled: boolean; auth_configured: boolean; secret_env_count: number; editable?: boolean;
  // v-P23 fields; a daemon that predates them omits all of these.
  scope?: "global" | "project"; status?: McpStatus; last_error?: string | null; tool_count?: number | null;
  disabled_tools?: string[]; command?: string | null; args?: string[]; url?: string | null; token_env?: string | null;
  /** True when the host masked secrets in `args`/`url` for this caller; never send them back as an edit. */
  redacted?: boolean; }
export type McpStatus = "connected" | "failed" | "unauthorized" | "reconnecting" | "slow" | "disabled" | "blocked" | "unknown";
export interface McpBuiltinRow { id: string; label: string; detail: string; enabled: boolean; toggleable: boolean; tool_count: number | null; }
/** `PATCH /api/mcp` — 404 when the server is configured somewhere the CLI does not write
 * (an imported `.mcp.json`); the daemon refuses to fork the source of truth. */
export interface UpdateMcpServerRequest { name: string; enabled?: boolean; disabled_tools?: string[]; }

// --- Git review dock (crates/forge-cli/src/serve_git.rs) ---

/** `status` is git's porcelain letter for the bucket the row sits in: `M`/`A`/`D`/`R`/`C`/`T`/`U`
 * for tracked changes, `?` for untracked. A file edited after staging appears in BOTH buckets. */
export interface GitFileRow { path: string; status: string; orig_path: string | null; adds: number; dels: number; binary: boolean; }
export interface GitStatusResponse {
  root: string;
  branch: string;
  base_branch: string | null;
  staged: GitFileRow[];
  unstaged: GitFileRow[];
  untracked: GitFileRow[];
  /** Paths with unresolved merge conflicts (absent from a daemon that predates the field). */
  conflicted?: GitFileRow[];
  truncated: number;
  upstream?: string | null;
  ahead?: number;
  behind?: number;
  /** `merge` / `rebase` / `cherry-pick` / `revert` while one is unfinished. */
  operation?: string | null;
  has_remote?: boolean;
}
export interface GitBranchRow {
  name: string;
  oid: string;
  upstream: string | null;
  remote: boolean;
  current: boolean;
  default: boolean;
  worktree: string | null;
}
export interface GitBranchesResponse {
  root: string;
  current: string | null;
  default_branch: string | null;
  managed_worktree: boolean;
  actions_blocked_reason: string | null;
  branches: GitBranchRow[];
  truncated: number;
}
export interface GitSwitchRequest { session: string; branch: string; }
export interface GitCreateBranchRequest { session: string; name: string; }
export interface GitBranchActionResponse { ok: boolean; branch: string; }
/** Same shape as the WS snapshot's `DiffHunk` — the first character of each line is the gutter. */
export interface GitDiffHunk {
  header: string;
  lines: string[];
  /** The daemon's verdict: "routine" hunks (lockfile churn, whitespace, import reorders) can be accepted in bulk. Absent from an older daemon. */
  risk?: HunkRisk;
  /** One line saying why: "lockfile churn", "deletes a test". */
  reason?: string;
}
export type HunkRisk = "routine" | "look";
export interface GitDiffFile {
  path: string;
  kind: "created" | "modified" | "deleted" | "renamed";
  orig_path: string | null;
  binary: boolean;
  adds: number;
  dels: number;
  hunks: GitDiffHunk[];
  skipped_lines: number;
  /** Every hunk line the file has, returned or not. Absent from a daemon that predates it. */
  total_lines?: number;
}
export interface GitDiffResponse { root: string; staged: boolean; files: GitDiffFile[]; }
export interface GitPathsRequest { session: string; paths: string[]; }
export interface GitCommitRequest { session: string; message: string; }
export interface GitCommitResponse { ok: boolean; sha: string; summary: string; }
/** `GET /api/sessions/{id}/diff` — a fork's worktree against its `merge-base`, uncommitted edits
 * included. 400 for a session with no worktree. */
export interface SessionDiffResponse { base: string; branch: string; worktree: string; files: GitDiffFile[]; }

// --- Workspace inspector/editor (crates/forge-cli/src/serve_workspace.rs) ---

export type WorkspaceEntryKind = "directory" | "file" | "symlink";
export interface WorkspaceEntry { name: string; path: string; kind: WorkspaceEntryKind; size: number; modified_ms: number | null; }
export interface WorkspaceEntriesResponse { root: string; path: string; entries: WorkspaceEntry[]; truncated: number; }
/** `path` is where the file really is, which can differ from the path asked for: a chat chip's
 * `SOLVER.md` resolves to `notes/SOLVER.md`, or to an absolute path outside the workspace that the
 * session's transcript names. Those outside files come back `read_only`. */
export interface WorkspaceFileResponse { root: string; path: string; name: string; content: string; size: number; modified_ms: number | null; hash: string; extension: string | null; read_only?: boolean; }
export type WorkspaceSearchMode = "files" | "content";
export interface WorkspaceSearchResult { path: string; kind: "file" | "match"; line: number | null; column: number | null; preview: string | null; }
export interface WorkspaceSearchResponse { query: string; mode: WorkspaceSearchMode; results: WorkspaceSearchResult[]; scanned_files: number; truncated: boolean; }
export interface WorkspaceWriteRequest { session: string; path: string; content: string; expected_hash: string; }

// --- Schedules (crates/forge-cli/src/serve_schedules.rs) ---

/** `cron` is the stored spec verbatim (`every:1800` / `daily:09:00` / `cron:<expr>`);
 * `spec_label` is the human rendering `forge schedule list` prints. */
export type ScheduleRunStatus = "running" | "ok" | "failed" | "interrupted" | "skipped";
/** One tick of a schedule. `session_id` links to the Fleet session the tick created. */
export interface ScheduleRun { id: string; schedule_id: string; started_at: number; finished_at: number | null; status: ScheduleRunStatus; trigger: "timer" | "manual"; attempt: number; session_id: string | null; summary: string | null; error: string | null; read: boolean; }
export interface SchedulePolicyFields { tz: string | null; max_runtime_secs: number | null; max_iterations: number | null; retries: number; backoff_secs: number; misfire: "run" | "skip"; stop_on_error: boolean; stop_when: string | null; }
export interface ScheduleRow extends SchedulePolicyFields { id: string; task: string; cwd: string; mode: string | null; model: string | null; cron: string; spec_label: string; enabled: boolean; created_at: number; last_run: number | null; latest_run: ScheduleRun | null; }
/** Exactly one of `every` / `at` / `cron` must be set. */
export interface CreateScheduleRequest { task: string; cwd?: string; every?: string; at?: string; cron?: string; mode?: string; model?: string; tz?: string; max_runtime_secs?: number; max_iterations?: number; retries?: number; backoff_secs?: number; misfire?: "run" | "skip"; stop_on_error?: boolean; stop_when?: string; }
export interface DeleteScheduleResponse { ok: true; deleted: true; }

// --- What's New (`GET /api/changelog`) ---

/** `section` is the `### Added` / `### Changed` / `### Fixed` heading the bullet sat under. */
export interface ChangelogEntry { section: string; text: string; }
/** `date` is null for the `Unreleased` section, which carries none. `headline` and `chips` come
 * from the optional `<!-- headline: … -->` / `<!-- chips: A | B -->` lines under a release heading;
 * a daemon that predates them (or a release without them) omits both. */
export interface ChangelogRelease { version: string; date: string | null; headline?: string; chips?: string[]; entries: ChangelogEntry[]; }

export interface UsageResponse {
  week: { sinceEpoch: number; combined: UsageTotals; providers: UsageProvider[] };
  /** Since the daemon host's local midnight. Absent on daemons that predate it. */
  today?: { sinceEpoch: number; combined: UsageTotals; providers: UsageProvider[] };
  session: { sessionId: string; combined: UsageTotals; providers: UsageProvider[] } | null;
  quota: UsageQuota[];
}
export interface UsageActivityDay { day: string; provider: string; inputTokens: number; outputTokens: number; costUsd: number; calls: number }
export interface UsageActivityResponse { utcOffsetSecs: number; sinceEpoch: number; days: UsageActivityDay[] }
export interface UsageTotals { inputTokens: number; cachedInputTokens: number; outputTokens: number; costUsd: number }
export interface UsageProvider extends UsageTotals { provider: string; kind: "bridge" | "oauth" | "api" }
export interface UsageQuota {
  provider: string;
  kind: "bridge" | "oauth" | "api";
  windowKind: string;
  status: string;
  resetsAt: number | null;
  fraction: number | null;
  /** Optional for compatibility with older daemons that predate quota observation timestamps. */
  updatedAt?: number;
  /** The mesh's own pacing verdict, only on the window routing is currently paced by. Absent on
   * the other windows and on daemons that predate it. */
  pacing?: UsagePacing | null;
}
/** Mirrors `SubscriptionPacing` in Rust: quoted verbatim, never re-derived on the client. */
export interface UsagePacing {
  fractionUsed: number;
  allowedFraction: number;
  elapsedFraction: number;
  overPace: boolean;
  /** No reset time was known, so the allowance is a guess and `summary` says "pace unknown". */
  usedNominalFallback: boolean;
  summary: string;
}
export interface SessionRow {
  id: string;
  title: string;
  cwd: string;
  worktree: string | null;
  busy: boolean;
  waiting: boolean;
  cost_usd: number;
  context_tokens: number;
  context_limit: number | null;
  model: string;
  permission_mode: "default" | "accept-edits" | "bypass" | "plan" | null;
  created_at: number;
  last_activity: number;
  /** No remote input path exists for this session, so never mount a composer for it. True for a
   * terminal session whose Forge build predates the control channel, or whose user set
   * `[remote] interactive_local_sessions = false`. Additive: absent from an older daemon, which
   * defaults it to drivable. */
  read_only?: boolean;
  /** The session runs in a terminal, not in this daemon — drivable or not. Gates the lifecycle
   * actions (archive/merge/discard), which stop a driver that does not exist here. Additive: an
   * older daemon emits `read_only` for exactly this set of sessions and never emits this key,
   * which is why the fallback below reads both. */
  terminal?: boolean;
  /** How the session's most recent turn ended. `null`/absent until one has (and always absent for
   * a `read_only` row). Without it, `busy: false` is the whole story: a session that did the work
   * and one that burned a turn producing nothing look identical. Additive. */
  last_turn_outcome?: "success" | "failed" | null;
  /** The precise reason behind `last_turn_outcome` (`final_answer`, `max_steps`,
   * `budget_exhausted`, `interrupted`, `no_output`, `stalled`). Additive. */
  last_stop_reason?: string | null;
  /** Set while the session's turn waits out a provider outage: which provider, since when (unix
   * seconds). Absent otherwise and from an older daemon. Additive. */
  outage?: SessionOutage | null;
  /** The model's namespace (`claude-cli`, `inferhub`), so a row can show its provider mark. Absent
   * from an older daemon; `providerFamily(row.model)` reads the same thing off the model id. */
  provider?: string | null;
  /** The session this one was forked from or spawned by. Additive. */
  parent_id?: string | null;
  /** Working-tree lines added/removed against HEAD; null until the daemon has measured them. */
  diff_added?: number | null;
  diff_removed?: number | null;
  /** The checked-out branch of the session's working directory. */
  branch?: string | null;
  /** Starred sessions float to the top of every list. Additive. */
  starred?: boolean;
  /** Unix seconds the session was marked done; absent or null while it is not. Additive. */
  done_at?: number | null;
  /** `fix` or `merge` while PR Watch is armed on the session. Additive. */
  pr_watch?: "fix" | "merge" | null;
  /** How many `/duel` candidates this session raced; absent or 0 when it never ran one. Additive. */
  duel_candidates?: number;
}

export interface SessionOutage {
  provider: string;
  model?: string;
  since_unix: number;
  next_try_unix?: number;
  until_unix?: number;
}

export interface PastSessionRow {
  id: string;
  title: string;
  cwd: string;
  worktree: string | null;
  archived: boolean;
  message_count: number;
  cost_usd: number;
  last_activity: number;
  created_at: number;
  preview: string | null;
  starred?: boolean;
  done_at?: number | null;
}

export interface SessionSearchResult {
  id: string;
  title: string;
  cwd: string;
  archived: boolean;
  running: boolean;
  message_count: number;
  cost_usd: number;
  last_activity: number;
  match_source: "title" | "cwd" | "id" | "message";
  match_seq: number | null;
  match_role: "user" | "assistant" | null;
  match_excerpt: string | null;
}

/** Mirrors `TranscriptKind` in lib/ws.ts — same vocabulary on both wires, declared here so the
 * HTTP client keeps no dependency on the socket module.
 *
 * `"nudge"` (additive) only ever appears on `/api/history`: a harness-injected continuation
 * nudge (e.g. the empty-response nudge) is stored `role: "user"` — the provider needs its next
 * request to end on a legal user turn — but is flagged `nudge=1` server-side (migration_0036) so
 * it reads as its own kind instead of claiming the person typed it. The live socket's
 * `transcript_rows` never sends it today (a nudge isn't echoed into the live scrollback), so
 * `lib/ws.ts`'s `TranscriptRow.kind` stays the same union for forward compatibility, not because
 * the server currently emits it there. */
export type TranscriptKind = "user" | "assistant" | "tool" | "system" | "nudge" | "job_notice" | "harness_notice";

export interface HistoryRow {
  seq: number;
  /** `"tool"` only ever appears on a page fetched with `include_tools` — the daemon serves the
   * stored role verbatim (remote_projection.rs `map_history_row`), and tool rows are the one
   * role the default page never selects. A `kind: "nudge"` row still carries `role: "user"` here
   * — the raw stored role, not the derived kind. */
  role: "user" | "assistant" | "system" | "tool";
  content: string;
  model: string | null;
  created_at: number;
  visibility: "llm" | "ui";
  /** v9 additive: the row's provenance, so a paged-in replay row renders like a live transcript
   * row. Absent from a pre-v9 daemon — derive from `role` in that case (see `isHarnessNudge`'s
   * text-match fallback for the one case a pre-v10 daemon needs it: a nudge). `"tool"` appears
   * ONLY on a page fetched with `include_tools`; without it the store selects just user/assistant
   * turns plus `ui` notes, leaving tool activity out of the stream. */
  kind?: TranscriptKind;
  /** The tool a `kind === "tool"` row belongs to — same field the live socket's transcript rows
   * use, so one renderer handles both. Null when the call carrier is no longer recoverable from
   * the store; absent on every page that asked for no tools. */
  tool?: string | null;
  /** Which half of the tool interaction the row is: `"call"` (the arguments the model sent, in
   * `content`) or `"result"` (what came back). The daemon omits the key entirely off an
   * `include_tools` page, and a pre-v10 daemon never sends it at all — absent means "render as
   * before", not "call". */
  tool_phase?: "call" | "result" | null;
  /** v9 additive: milliseconds from the session's FIRST visible row to this one — the zero point
   * a replay scrubber needs, which raw `created_at` epochs don't give. Second-resolution in fact
   * (`created_at` is stored in whole seconds). Absent from a pre-v9 daemon, null when the epoch
   * could not be read. */
  elapsed_ms?: number | null;
  /** Lines an edit call added and removed, counted by the daemon from the call's full arguments
   * (the stored copy is capped). Present on an edit-call row of an `include_tools` page. */
  adds?: number;
  dels?: number;
  /** What the model reply behind this row consumed and cost. Absent from older daemons and from
   * rows that were not produced by a billed reply. */
  input_tokens?: number;
  output_tokens?: number;
  cost_usd?: number;
}

export type PermissionMode = "default" | "accept-edits" | "bypass" | "plan";

export interface CreateSessionRequest {
  cwd?: string;
  worktree?: boolean;
  title?: string;
  model?: string;
  mode?: PermissionMode;
  resume?: string;
  temper?: string;
  /** MCP server names to leave out of this session only. */
  mcp_off?: string[];
  /** Name for the new worktree and its branch. Implies `worktree`; a friendly random name is
   * used when `worktree` is true and this is omitted. An older daemon rejects the field. */
  branch?: string;
  /** "low".."max", applied before the first prompt. */
  effort?: string;
  /** Run the new session's first turn with this text immediately, server-side — added so the
   * task composer's very first prompt survives even when this device's WebSocket to the new
   * session never reaches `open` before the screen unmounts (see mobile/src/app/new-session.tsx).
   * Ignored by the daemon on a `resume`. A pre-#1394 daemon rejects the WHOLE request with a 400
   * (`deny_unknown_fields` on the unrecognized field) rather than silently dropping it — see
   * `isUnsupportedPromptFieldError`, which callers use to detect that and retry without it. */
  prompt?: string;
}

/** True when `error` is the specific 400 a daemon predating `prompt` support in
 * `POST /api/sessions` returns for a request that includes it — `#[serde(deny_unknown_fields)]`
 * rejects the whole body rather than ignoring the one field. Callers retry without `prompt` and
 * fall back to queuing it client-side (`offlineQueue.ts`) instead of losing it. */
export function isUnsupportedPromptFieldError(error: unknown): boolean {
  return (
    error instanceof ApiError
    && error.status === 400
    && error.message.includes("unknown field")
    && error.message.includes("`prompt`")
  );
}

export interface ForkSessionRequest {
  at_seq: number;
  /** Pin the child to this model instead of inheriting the source's. Additive: an older daemon rejects it. */
  model?: string;
  effort?: string;
  temper?: string;
  /** First prompt, sent in the child as soon as it starts. */
  prompt?: string;
  title?: string;
  /** Fork every message, the latest turn included, instead of stopping before `at_seq`. Additive. */
  whole_thread?: boolean;
  /** Move the thread: the daemon hands the source's worktree to the child and archives the source
   * without snapshotting it. Additive: an older daemon rejects it. */
  move_source?: boolean;
}

/** The 400 an older daemon returns for a fork body carrying fields it predates
 * (`deny_unknown_fields`); the caller retries with the fork point alone. */
export function isUnsupportedForkFieldError(error: unknown): boolean {
  return error instanceof ApiError && (error.status === 400 || error.status === 422) && error.message.includes("unknown field");
}

export interface CreateSessionResponse {
  id: string;
  title: string;
  cwd: string;
  worktree: string | null;
  /** Set when the worktree was created while the host's disk was under its warn threshold. */
  pressure?: WorktreeGate | null;
}

export interface ProjectRow {
  path: string;
  name: string;
  is_git_repo: boolean;
  last_activity: number | null;
}

export interface ProjectCatalog {
  default_cwd: string;
  recent: ProjectRow[];
  roots: ProjectRow[];
  /** Projects the user switched off; absent from older daemons. */
  hidden?: ProjectRow[];
  /** Recent folders that no longer exist, listed so they can be relocated; absent from older daemons. */
  missing?: ProjectRow[];
}

export interface BrowseProjectsResponse {
  path: string;
  parent: string | null;
  entries: ProjectRow[];
  roots: ProjectRow[];
  truncated: boolean;
}

export interface OkResponse {
  ok: true;
}

export interface MergeSuccessResponse {
  ok: true;
  merged: true;
  branch: string;
  /** The repository the changes were staged in; absent from older daemons. */
  base?: string;
}

export interface MergeDirtyConflictResponse {
  error: string;
  dirty_files?: string[];
  conflicts?: string[];
  branch?: string;
  worktree?: string;
}

export interface DiscardResponse {
  ok: true;
  discarded: true;
  branch: string;
  warnings: string[];
}

export interface UploadedFile {
  name: string;
  path: string;
  image: boolean;
}

export interface UploadResponse {
  files: UploadedFile[];
}

export interface TranscribeResponse {
  text: string;
}

export interface AnswerRequest {
  session: string;
  seq: number;
  allow: boolean;
  /** One-line reason (deny) or instruction (allow) the model reads with the tool result. */
  note?: string;
}

export interface ErrorBody {
  error: string;
}

/** `GET /api/push/key` response — VAPID public key, base64url (§1.1). */
export interface PushKeyResponse {
  key: string;
}

/** Wire-verbatim mirror of the browser's `PushSubscription.toJSON()` shape. */
export interface PushSubscriptionKeys {
  p256dh: string;
  auth: string;
}

export interface WebPushSubscribeRequest {
  endpoint: string;
  keys: PushSubscriptionKeys;
}

/** A native device token (APNs) — the daemon's `SubscribeReq` discriminates by field
 * presence, not an explicit `kind` tag (see crates/forge-cli/src/serve.rs). */
export interface ApnsSubscribeRequest {
  device_token: string;
  environment: "sandbox" | "production";
  /** The device's end-to-end notification key (see lib/push/pushE2e.ts): lets the daemon seal
   * the real text so the lock screen can show it without the hosted relay ever reading it. */
  keys?: PushSubscriptionKeys;
}

/** A Live Activity's own push token — distinct from the general APNs device token above,
 * issued per-activity-instance (see crates/forge-cli/src/serve.rs's `SubscribeReq::LiveActivity`). */
export interface LiveActivitySubscribeRequest {
  session_id: string;
  push_token: string;
  environment: "sandbox" | "production";
}

export type PushSubscribeRequest =
  | WebPushSubscribeRequest
  | ApnsSubscribeRequest
  | LiveActivitySubscribeRequest;

export interface WebPushUnsubscribeRequest {
  endpoint: string;
}

export interface ApnsUnsubscribeRequest {
  device_token: string;
}

/** `push_token` is unused server-side for the delete (`session_id` is the key) but must still be
 * present — the untagged `SubscribeReq` discriminator matches on field presence. */
export interface LiveActivityUnsubscribeRequest {
  session_id: string;
  push_token: string;
}

export type PushUnsubscribeRequest =
  | WebPushUnsubscribeRequest
  | ApnsUnsubscribeRequest
  | LiveActivityUnsubscribeRequest;

// ---------------------------------------------------------------------------
// Fetch wrapper
// ---------------------------------------------------------------------------

const DEFAULT_REQUEST_TIMEOUT_MS = 15_000;
const LARGE_UPLOAD_TIMEOUT_MS = 120_000;
// Spawning a session is the one read/write that does real work before it answers: the daemon
// builds the workspace (and a git worktree when asked), starts the session and, since the
// `prompt` field, kicks off its first turn. Measured 4.4s over loopback on a busy daemon, and
// the phone adds the encrypted relay on top — the 15s default aborted it and left the composer
// showing "request timed out" for a session that was in fact being created.
const CREATE_SESSION_TIMEOUT_MS = 90_000;

export async function request<T>(
  baseUrl: string,
  path: string,
  init?: RequestInit,
  timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
): Promise<T> {
  const controller = new AbortController();
  const callerSignal = init?.signal;
  let timedOut = false;

  const abortFromCaller = () => controller.abort(callerSignal?.reason);
  if (callerSignal?.aborted) abortFromCaller();
  else callerSignal?.addEventListener("abort", abortFromCaller, { once: true });

  const timeout = setTimeout(() => {
    timedOut = true;
    controller.abort(new Error(`request timed out after ${timeoutMs}ms`));
  }, timeoutMs);

  let res: Response;
  try {
    res = await tFetch(`${baseUrl}${path}`, {
      ...init,
      signal: controller.signal,
      headers: {
        Accept: "application/json",
        ...(init?.body && !(init.body instanceof FormData)
          ? { "Content-Type": "application/json" }
          : {}),
        ...init?.headers,
      },
    });
  } catch (err) {
    if (timedOut) {
      clearTimeout(timeout);
      callerSignal?.removeEventListener("abort", abortFromCaller);
      throw new ApiError(0, `request timed out after ${Math.round(timeoutMs / 1000)}s`, err);
    }
    clearTimeout(timeout);
    callerSignal?.removeEventListener("abort", abortFromCaller);
    throw new ApiError(0, `server unreachable (${(err as Error)?.message ?? "network error"})`, err);
  }

  try {
    if (res.status === 404) {
      // A wrong token falls through to the daemon's plain-text fallback, so it never carries the
      // JSON `{error}` body a real route answers with; keeping the token case generic is §1.1.
      let body: ErrorBody | undefined;
      try {
        body = (await res.json()) as ErrorBody;
      } catch {
        // no body
      }
      const routeMessage = typeof body?.error === "string" && body.error !== "" ? body.error : null;
      throw new ApiError(404, routeMessage ?? "pairing invalid, re-scan", body);
    }

    if (!res.ok) {
      let body: ErrorBody | undefined;
      try {
        body = (await res.json()) as ErrorBody;
      } catch {
        // no body
      }
      noteHostResponse(baseUrl, res.status, body);
      throw new ApiError(res.status, body?.error ?? `request failed (${res.status})`, body);
    }

    if (res.status === 204) {
      return undefined as T;
    }

    return (await res.json()) as T;
  } catch (err) {
    if (timedOut) {
      throw new ApiError(0, `request timed out after ${Math.round(timeoutMs / 1000)}s`, err);
    }
    throw err;
  } finally {
    clearTimeout(timeout);
    callerSignal?.removeEventListener("abort", abortFromCaller);
  }
}

function qs(params: Record<string, string | number | undefined>): string {
  const entries = Object.entries(params).filter(([, v]) => v !== undefined);
  if (entries.length === 0) return "";
  const search = new URLSearchParams();
  for (const [k, v] of entries) search.set(k, String(v));
  return `?${search.toString()}`;
}

/** Rejects a 200 whose body is not the expected top-level shape (version skew, a proxy error
 * page), so it never reaches components or the persisted query cache. */
async function expectArray<T>(p: Promise<T[]>, what: string): Promise<T[]> {
  const body: unknown = await p;
  if (!Array.isArray(body)) throw new ApiError(502, `unexpected ${what} response from server`, body);
  return body as T[];
}

async function expectObject<T>(p: Promise<T>, what: string): Promise<T> {
  const body: unknown = await p;
  if (body === null || typeof body !== "object" || Array.isArray(body)) {
    throw new ApiError(502, `unexpected ${what} response from server`, body);
  }
  return body as T;
}

// ---------------------------------------------------------------------------
// Endpoints (§1.2)
// ---------------------------------------------------------------------------

export function forkSession(baseUrl: string, id: string, body: ForkSessionRequest): Promise<CreateSessionResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/fork`, { method: "POST", body: JSON.stringify(body) });
}

export function getSessions(baseUrl: string): Promise<SessionRow[]> {
  return expectArray(request(baseUrl, "/api/sessions"), "sessions");
}

export function getProjects(baseUrl: string): Promise<ProjectCatalog> {
  return expectObject(request(baseUrl, "/api/projects"), "projects");
}

export function browseProjects(baseUrl: string, path?: string): Promise<BrowseProjectsResponse> {
  return request(baseUrl, `/api/projects/browse${qs({ path })}`);
}

/** Free what `forge worktree reclaim --artifacts --yes` would on the host (direct connections only). */
export function reclaimHostSpace(baseUrl: string, cwd?: string): Promise<ReclaimOutcome> {
  return request(baseUrl, "/api/host/reclaim", {
    method: "POST",
    body: JSON.stringify({ cwd }),
  });
}

/** What Reclaim would free across every repo the host knows (`reclaimable_bytes` is null when it could not be surveyed). */
export function getReclaimPreview(baseUrl: string): Promise<{ reclaimable_bytes?: number | null }> {
  return request(baseUrl, "/api/host/pressure");
}

export function createSession(
  baseUrl: string,
  body: CreateSessionRequest,
): Promise<CreateSessionResponse> {
  return request(
    baseUrl,
    "/api/sessions",
    { method: "POST", body: JSON.stringify(body) },
    CREATE_SESSION_TIMEOUT_MS,
  );
}

export function setSessionPermissionMode(
  baseUrl: string,
  id: string,
  mode: PermissionMode,
): Promise<{ id: string; permission_mode: PermissionMode }> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/mode`, {
    method: "POST",
    body: JSON.stringify({ mode }),
  });
}

export function getSessionTree(baseUrl: string): Promise<SessionTreeRow[]> {
  return expectArray(request(baseUrl, "/api/sessions/tree"), "session tree");
}

export function getPastSessions(
  baseUrl: string,
  params: { limit?: number; before?: number } = {},
): Promise<PastSessionRow[]> {
  return request(baseUrl, `/api/sessions/past${qs(params)}`);
}

export function searchSessions(
  baseUrl: string,
  query: string,
  limit = 30,
): Promise<SessionSearchResult[]> {
  return request(baseUrl, `/api/sessions/search${qs({ q: query, limit })}`);
}

export function renameSession(
  baseUrl: string,
  id: string,
  title: string,
): Promise<OkResponse & { title: string }> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify({ title }),
  });
}

export function deleteSession(baseUrl: string, id: string): Promise<OkResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function archiveSession(baseUrl: string, id: string): Promise<OkResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/archive`, {
    method: "POST",
  });
}

export function starSession(baseUrl: string, id: string, starred: boolean): Promise<OkResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/star`, {
    method: "POST",
    body: JSON.stringify({ starred }),
  });
}

export function markSessionDone(baseUrl: string, id: string, done: boolean): Promise<OkResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/done`, {
    method: "POST",
    body: JSON.stringify({ done }),
  });
}

export function restoreSession(baseUrl: string, id: string): Promise<OkResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/restore`, {
    method: "POST",
  });
}

export function mergeSession(
  baseUrl: string,
  id: string,
): Promise<MergeSuccessResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/merge`, {
    method: "POST",
  });
}

export function discardSession(
  baseUrl: string,
  id: string,
): Promise<DiscardResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/discard`, {
    method: "POST",
  });
}

export function getSkills(baseUrl: string, session?: string | null): Promise<SkillRow[]> {
  return expectArray(request(baseUrl, `/api/skills${session ? `?session=${encodeURIComponent(session)}` : ""}`), "skills");
}

export function getWorkflows(baseUrl: string, session?: string): Promise<WorkflowRow[]> {
  return request(baseUrl, `/api/workflows${qs({ session })}`);
}

/** `refresh` makes the daemon discover live before answering (slower, up to ~20s) instead of
 * projecting its cached catalog — what a pull-to-refresh should mean. */
export function getModels(baseUrl: string, refresh = false): Promise<ModelsResponse> {
  return request(baseUrl, refresh ? "/api/models?refresh=true" : "/api/models");
}

export interface ModelReportEntry {
  model: string;
  calls: number;
  completed: number;
  failed: number;
  failed_over: number;
  median_latency_ms: number | null;
  median_cost_usd: number | null;
  cost_samples: number;
  tool_calls: number;
  tool_errors: number;
  completion_rate: number | null;
  tool_error_rate: number | null;
  benchmark_intelligence: number | null;
  benchmark_coding: number | null;
}
export interface ModelReportResponse { days: number; repo: string | null; generated_at: number; models: ModelReportEntry[]; /** How the window's turns ended, most common first; absent from an older host. */ turn_endings?: { reason: string; count: number }[] }

/** How each model did for this user over the last `days` days, from the host's local counts. */
export function getModelReport(baseUrl: string, days = 30, repo?: string): Promise<ModelReportResponse> {
  return request(baseUrl, `/api/models/report${qs({ days, repo })}`);
}

export interface UpdateModelRequest { model: string; favorite?: boolean; hidden?: boolean }
export function updateModel(baseUrl: string, body: UpdateModelRequest): Promise<{ ok: boolean }> {
  return request(baseUrl, "/api/models", { method: "PATCH", body: JSON.stringify(body) });
}

export function getProviders(baseUrl: string): Promise<ProvidersResponse> {
  return request(baseUrl, "/api/providers");
}

export function storeProviderKey(baseUrl: string, body: StoreProviderKeyRequest): Promise<ProvidersResponse> {
  return request(baseUrl, `/api/providers/${encodeURIComponent(body.provider)}/keys`, {
    method: "POST",
    body: JSON.stringify({ key: body.key, mode: body.mode }),
  });
}

export function removeProviderKeys(baseUrl: string, provider: string): Promise<ProvidersResponse> {
  return request(baseUrl, `/api/providers/${encodeURIComponent(provider)}/keys`, { method: "DELETE" });
}

export function removeProviderKey(baseUrl: string, provider: string, suffix: string): Promise<ProvidersResponse> {
  return request(baseUrl, providerKeyPath(provider, suffix), { method: "DELETE" });
}

export function setProviderEnabled(baseUrl: string, body: SetProviderEnabledRequest): Promise<ProvidersResponse> {
  return request(baseUrl, `/api/providers/${encodeURIComponent(body.provider)}`, {
    method: "PATCH",
    body: JSON.stringify({ enabled: body.enabled }),
  });
}

export function switchOAuthAccount(baseUrl: string, body: OAuthAccountRequest): Promise<ProvidersResponse> {
  return request(baseUrl, `/api/providers/oauth/${encodeURIComponent(body.provider)}/switch`, {
    method: "POST",
    body: JSON.stringify({ account_id: body.account_id }),
  });
}

export function removeOAuthAccount(baseUrl: string, body: OAuthAccountRequest): Promise<ProvidersResponse> {
  return request(
    baseUrl,
    `/api/providers/oauth/${encodeURIComponent(body.provider)}/accounts/${encodeURIComponent(body.account_id)}`,
    { method: "DELETE" },
  );
}

export function saveCustomProvider(baseUrl: string, body: CustomProviderRequest): Promise<ProvidersResponse> {
  return request(baseUrl, "/api/providers/custom", { method: "POST", body: JSON.stringify(body) });
}

export function removeCustomProvider(baseUrl: string, namespace: string): Promise<ProvidersResponse> {
  return request(baseUrl, `/api/providers/custom/${encodeURIComponent(namespace)}`, { method: "DELETE" });
}

export function saveAzureProvider(baseUrl: string, body: AzureProviderRequest): Promise<ProvidersResponse> {
  return request(baseUrl, "/api/providers/azure", { method: "PUT", body: JSON.stringify(body) });
}

export function removeAzureProvider(baseUrl: string): Promise<ProvidersResponse> {
  return request(baseUrl, "/api/providers/azure", { method: "DELETE" });
}

export function getConfig(baseUrl: string): Promise<ConfigResponse> {
  return request(baseUrl, "/api/config");
}

export function updateConfig(baseUrl: string, body: UpdateConfigRequest): Promise<ConfigResponse> {
  return request(baseUrl, "/api/config", {
    method: "PUT",
    body: JSON.stringify(body),
  });
}

export function getHooks(baseUrl: string): Promise<HookRow[]> { return expectArray(request(baseUrl, "/api/hooks"), "hooks"); }
export async function getCrews(baseUrl: string, cwd?: string): Promise<Crew[]> {
  const body = await expectObject(request<{ crews?: Crew[] }>(baseUrl, `/api/crews${qs({ cwd })}`), "crews");
  return Array.isArray(body.crews) ? body.crews : [];
}
export function putCrew(baseUrl: string, body: CrewBody): Promise<{ ok: boolean; path?: string }> {
  return request(baseUrl, "/api/crews", { method: "PUT", body: JSON.stringify(body) });
}
export function deleteCrew(baseUrl: string, name: string): Promise<{ ok: boolean }> {
  return request(baseUrl, `/api/crews${qs({ name })}`, { method: "DELETE" });
}
export function getPlans(baseUrl: string): Promise<PlanRow[]> { return expectArray(request(baseUrl, "/api/plans"), "plans"); }

export function createMcpServer(baseUrl: string, body: CreateMcpServerRequest): Promise<McpResponse> { return request(baseUrl, "/api/mcp", { method: "POST", body: JSON.stringify(body) }); }

export function getMcp(baseUrl: string): Promise<McpResponse> { return expectObject(request(baseUrl, "/api/mcp"), "mcp"); }

export function updateMcpServer(baseUrl: string, body: UpdateMcpServerRequest): Promise<McpResponse> {
  return request(baseUrl, "/api/mcp", { method: "PATCH", body: JSON.stringify(body) });
}

// ---------------------------------------------------------------------------
// Account sync (Forge Anywhere): per-machine setup carried across machines
// ---------------------------------------------------------------------------

export type AccountSyncCategoryId = "keys" | "skills" | "settings" | "mcp" | "instructions";

export interface AccountSyncConflict {
  item: string;
  detail: string;
}

export interface AccountSyncSkipped {
  item: string;
  reason: string;
}

export interface AccountSyncCategory {
  id: AccountSyncCategoryId | (string & {});
  label: string;
  enabled: boolean;
  items: number;
  pending: number;
  last_sync_at: number | null;
  /** Items other devices synced that this machine has not applied; null when unknown (disabled). */
  remote_only: number | null;
  conflicts: AccountSyncConflict[];
  skipped: AccountSyncSkipped[];
  /** True only for keys: cannot be switched over Anywhere. */
  toggle_requires_direct: boolean;
}

export interface AccountSyncSignIn {
  provider: string;
  label: string;
  command: string;
}

export interface AccountSyncMissingTool {
  tool: string;
  label: string;
  hint: string;
}

export interface AccountSyncOutbox {
  /** Journal rows waiting to upload, across every record kind. */
  pending: number;
  /** Epoch seconds the oldest waiting row was journaled. */
  oldest_at: number | null;
  /** Rows are waiting and the upload worker is failing: nothing behind the oldest row uploads. */
  blocked: boolean;
  /** The service's error code, e.g. `replay_detected`. */
  code: string | null;
  error: string | null;
  blocked_since_ms: number | null;
  attempts: number;
}

export interface AccountSyncStatus {
  /** Absent from daemons that predate the outbox report. */
  outbox?: AccountSyncOutbox;
  signed_in: boolean;
  anywhere_enabled: boolean;
  last_sync_at: number | null;
  last_error: string | null;
  categories: AccountSyncCategory[];
  sign_ins: AccountSyncSignIn[];
  missing_tools: AccountSyncMissingTool[];
}

export function getAccountSync(baseUrl: string): Promise<AccountSyncStatus> {
  return expectObject(request(baseUrl, "/api/anywhere/sync"), "account sync");
}

export function updateAccountSync(
  baseUrl: string,
  body: { category: string; enabled: boolean },
): Promise<AccountSyncStatus> {
  return request(baseUrl, "/api/anywhere/sync", { method: "PUT", body: JSON.stringify(body) });
}

export function runAccountSyncNow(baseUrl: string): Promise<{ ok: boolean }> {
  return request(baseUrl, "/api/anywhere/sync/now", { method: "POST" });
}

// ---------------------------------------------------------------------------
// Git review dock
// ---------------------------------------------------------------------------

export function getGitBranches(
  baseUrl: string,
  session: string,
  query = "",
  limit = 500,
): Promise<GitBranchesResponse> {
  return request(baseUrl, `/api/git/branches${qs({ session, q: query, limit })}`);
}

export function switchGitBranch(
  baseUrl: string,
  body: GitSwitchRequest,
): Promise<GitBranchActionResponse> {
  return request(baseUrl, "/api/git/switch", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function createGitBranch(
  baseUrl: string,
  body: GitCreateBranchRequest,
): Promise<GitBranchActionResponse> {
  return request(baseUrl, "/api/git/branches", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function getGitStatus(baseUrl: string, session: string): Promise<GitStatusResponse> {
  return expectObject(request(baseUrl, `/api/git/status${qs({ session })}`), "git status");
}

/** `staged` picks which side of the index is diffed: `true` = index vs HEAD, `false` = working
 * tree vs index (with an all-additions render for untracked files). */
export function getGitDiff(
  baseUrl: string,
  params: {
    session: string;
    path: string;
    staged?: boolean;
    /** Context lines around each change; the daemon's default of 3 when omitted. */
    context?: number;
    ignoreWhitespace?: boolean;
  },
): Promise<GitDiffResponse> {
  return request(
    baseUrl,
    `/api/git/diff${qs({
      session: params.session,
      path: params.path,
      staged: params.staged ? "true" : "false",
      context: params.context,
      ignore_whitespace: params.ignoreWhitespace ? "true" : undefined,
    })}`,
  );
}

export function stagePaths(baseUrl: string, body: GitPathsRequest): Promise<OkResponse> {
  return request(baseUrl, "/api/git/stage", { method: "POST", body: JSON.stringify(body) });
}

export function unstagePaths(baseUrl: string, body: GitPathsRequest): Promise<OkResponse> {
  return request(baseUrl, "/api/git/unstage", { method: "POST", body: JSON.stringify(body) });
}

/** Commits ONLY what is already staged — the dock's staging decisions are the whole contract. */
export function commitStaged(baseUrl: string, body: GitCommitRequest): Promise<GitCommitResponse> {
  return request(baseUrl, "/api/git/commit", { method: "POST", body: JSON.stringify(body) });
}

/** One child agent of a session, from any turn (`GET /api/sessions/{id}/agents`). Newest first. */
export interface AgentIndexRow {
  session_id: string;
  agent: string;
  task: string;
  model: string | null;
  status: "running" | "done" | "failed" | "cancelled";
  cost_usd: number;
  created_at: number;
  /** 1-based person-typed turn of the parent that spawned it. */
  turn: number;
}

export function getSessionAgents(baseUrl: string, id: string): Promise<AgentIndexRow[]> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/agents`);
}

/** One turn as the host reports how it ended: the plain label and the way out are the host's
 * words, so no client prints a raw end-reason name. */
export interface TurnEndRow {
  id: number;
  session_id: string;
  started_at: number;
  ended_at: number | null;
  reason: string;
  label: string;
  advice: string;
  shape: string | null;
  shape_label: string | null;
  finished: boolean;
  resumable: boolean;
}
export interface TurnEndCount { reason: string; label: string; count: number }
export interface SessionTurnsResponse { session_id: string; counts: TurnEndCount[]; turns: TurnEndRow[] }
export interface TurnsSummaryResponse { since: number; days: number; counts: TurnEndCount[]; unfinished: TurnEndRow[] }

/** How a session's recent turns ended. An older host answers an error ("no endings to show"). */
export function getSessionTurns(baseUrl: string, id: string, limit = 20): Promise<SessionTurnsResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/turns${qs({ limit })}`);
}

/** Counts by end reason and the recent turns that did not finish, across the host's sessions. */
export function getTurnsSummary(baseUrl: string, days = 7): Promise<TurnsSummaryResponse> {
  return request(baseUrl, `/api/turns/summary${qs({ days })}`);
}

export interface SpendTotals {
  input_tokens: number;
  /** Null when no call of the session reported a cache split. */
  cached_input_tokens: number | null;
  output_tokens: number;
  calls: number;
  /** Billed spend; zero for subscription and free routes. */
  cost_usd: number;
  /** The same work at list price; null when a model used has no tracked price. */
  estimate_usd: number | null;
}

export interface SpendModelRow extends SpendTotals {
  model: string;
}

export interface SpendSubagentRow extends SpendTotals {
  session_id: string;
  label: string;
  model: string | null;
}

export interface SessionSpend {
  session_id: string;
  total: SpendTotals;
  models: SpendModelRow[];
  subagents: SpendSubagentRow[];
}

/** What one session spent, per model and per subagent. A host without the route answers an error,
 * which the Spend dock treats as "no data" and stays hidden. */
export function getSessionSpend(baseUrl: string, id: string): Promise<SessionSpend> {
  return expectObject(request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/spend`), "spend");
}

export function getSessionDiff(baseUrl: string, id: string): Promise<SessionDiffResponse> {
  return expectObject(request(baseUrl, `/api/sessions/${encodeURIComponent(id)}/diff`), "diff");
}

// ---------------------------------------------------------------------------
// Workspace inspector/editor
// ---------------------------------------------------------------------------

export function getWorkspaceEntries(
  baseUrl: string,
  session: string,
  path = "",
): Promise<WorkspaceEntriesResponse> {
  return request(baseUrl, `/api/workspace/entries${qs({ session, path })}`);
}

export function getWorkspaceFile(
  baseUrl: string,
  session: string,
  path: string,
): Promise<WorkspaceFileResponse> {
  return request(baseUrl, `/api/workspace/file${qs({ session, path })}`);
}

export function searchWorkspace(
  baseUrl: string,
  params: { session: string; q: string; mode?: WorkspaceSearchMode; limit?: number },
): Promise<WorkspaceSearchResponse> {
  return request(
    baseUrl,
    `/api/workspace/search${qs({
      session: params.session,
      q: params.q,
      mode: params.mode ?? "files",
      limit: params.limit ?? 50,
    })}`,
  );
}

export function writeWorkspaceFile(
  baseUrl: string,
  body: WorkspaceWriteRequest,
): Promise<WorkspaceFileResponse> {
  return request(baseUrl, "/api/workspace/file", {
    method: "PUT",
    body: JSON.stringify(body),
  });
}

// ---------------------------------------------------------------------------
// Keybindings (crates/forge-cli/src/serve_keybindings.rs)
// ---------------------------------------------------------------------------

export interface KeybindingsFile {
  app: Record<string, unknown>;
  tui: Record<string, unknown>;
}

export function getKeybindings(baseUrl: string): Promise<KeybindingsFile> {
  return request(baseUrl, "/api/keybindings");
}

export function putKeybindings(baseUrl: string, app: Record<string, unknown>): Promise<KeybindingsFile> {
  return request(baseUrl, "/api/keybindings", { method: "PUT", body: JSON.stringify({ app }) });
}

// ---------------------------------------------------------------------------
// Schedules
// ---------------------------------------------------------------------------

export function getSchedules(baseUrl: string): Promise<ScheduleRow[]> {
  return request(baseUrl, "/api/schedules");
}

export function createSchedule(baseUrl: string, body: CreateScheduleRequest): Promise<ScheduleRow> {
  return request(baseUrl, "/api/schedules", { method: "POST", body: JSON.stringify(body) });
}

export function updateSchedule(baseUrl: string, id: string, body: CreateScheduleRequest): Promise<ScheduleRow> {
  return request(baseUrl, `/api/schedules/${encodeURIComponent(id)}/update`, { method: "POST", body: JSON.stringify(body) });
}

export function runScheduleNow(baseUrl: string, id: string): Promise<{ ok: true; started: true }> {
  return request(baseUrl, `/api/schedules/${encodeURIComponent(id)}/run`, { method: "POST" });
}

export function getScheduleRuns(baseUrl: string, scheduleId?: string, limit?: number): Promise<ScheduleRun[]> {
  return request(baseUrl, `/api/schedule-runs${qs({ schedule_id: scheduleId, limit })}`);
}

export function markScheduleRunRead(baseUrl: string, id: string | null): Promise<{ ok: true; changed: number }> {
  const path = id === null ? "/api/schedule-runs/read-all" : `/api/schedule-runs/${encodeURIComponent(id)}/read`;
  return request(baseUrl, path, { method: "POST" });
}

export function pauseSchedule(baseUrl: string, id: string): Promise<ScheduleRow> {
  return request(baseUrl, `/api/schedules/${encodeURIComponent(id)}/pause`, { method: "POST" });
}

export function resumeSchedule(baseUrl: string, id: string): Promise<ScheduleRow> {
  return request(baseUrl, `/api/schedules/${encodeURIComponent(id)}/resume`, { method: "POST" });
}

export function deleteSchedule(baseUrl: string, id: string): Promise<DeleteScheduleResponse> {
  return request(baseUrl, `/api/schedules/${encodeURIComponent(id)}/delete`, { method: "POST" });
}

// ---------------------------------------------------------------------------
// What's New
// ---------------------------------------------------------------------------

export function getChangelog(baseUrl: string, limit?: number): Promise<ChangelogRelease[]> {
  return request(baseUrl, `/api/changelog${qs({ limit })}`);
}

export function getUsageActivity(baseUrl: string, days = 365, tzOffsetSecs = -new Date().getTimezoneOffset() * 60): Promise<UsageActivityResponse> {
  return request(baseUrl, `/api/usage/activity${qs({ days, tzOffset: tzOffsetSecs, tzChanges: offsetChanges(Date.now(), days) })}`);
}

export function getUsage(baseUrl: string, session?: string): Promise<UsageResponse> {
  return request(baseUrl, `/api/usage${qs({ session })}`);
}

/** `include_tools` widens the page to tool CALL and RESULT rows (`tool_phase` says which).
 * Opt-in: the parameter is left off the URL entirely unless asked for, so every existing caller
 * sends the same request and gets the same payload it always did. */
export function getHistory(
  baseUrl: string,
  params: {
    session: string;
    before?: number;
    limit?: number;
    include_tools?: boolean;
    /** Only rows whose text contains this. A host that predates it ignores it, so callers
     * re-check the rows they get back. */
    q?: string;
    /** Only rows of this role. Same older-host caveat as `q`. */
    role?: "user" | "assistant";
    /** The page that ends just past this `seq`; an older host ignores it. */
    around?: number;
  },
): Promise<HistoryRow[]> {
  const { include_tools, ...page } = params;
  return expectArray(
    request<HistoryRow[]>(baseUrl, `/api/history${qs({ ...page, include_tools: include_tools ? 1 : undefined })}`),
    "history",
  );
}

export interface HistoryGap {
  count: number;
  reason: string;
}

/** Whether the host's stored record of this session has holes in it. An older host answers the
 * page it always did, which reads as "no gap". */
export async function getHistoryIntegrity(baseUrl: string, session: string): Promise<HistoryGap | null> {
  const body = await request<unknown>(baseUrl, `/api/history${qs({ session, integrity: 1 })}`);
  const gap = (body as { history_gap?: HistoryGap | null } | null)?.history_gap;
  return gap && typeof gap.count === "number" && gap.count > 0 ? gap : null;
}

export function uploadFile(
  baseUrl: string,
  sessionId: string,
  form: FormData,
): Promise<UploadResponse> {
  return request(
    baseUrl,
    `/api/upload${qs({ session: sessionId })}`,
    { method: "POST", body: form },
    LARGE_UPLOAD_TIMEOUT_MS,
  );
}

export function transcribeAudio(
  baseUrl: string,
  form: FormData,
  language?: string,
): Promise<TranscribeResponse> {
  return request(
    baseUrl,
    `/api/voice/transcribe${qs({ language })}`,
    { method: "POST", body: form },
    LARGE_UPLOAD_TIMEOUT_MS,
  );
}

export function answer(baseUrl: string, body: AnswerRequest): Promise<OkResponse> {
  return request(baseUrl, "/api/answer", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

/** Connectivity/auth probe — 200 array = good token, 404 = wrong token. */
export function probeConnection(baseUrl: string): Promise<SessionRow[]> {
  return getSessions(baseUrl);
}

export function getIdentity(baseUrl: string): Promise<HostIdentity> {
  return request(baseUrl, "/api/identity");
}

/** The daemon's own update status (`GET /api/update`). Older daemons answer 404. */
export function getDaemonUpdate(baseUrl: string, refresh = false): Promise<DaemonUpdateInfo> {
  return request(baseUrl, refresh ? "/api/update?refresh=1" : "/api/update");
}

export interface DaemonUpdateResult {
  status: "updated" | "already_current" | "manual";
  version: string;
  restart: "scheduled" | "waiting_for_idle" | "manual" | "not_needed";
  command: string | null;
}

/** Runs the daemon's self-update. Loopback only: the daemon refuses it from any other address. */
export function applyDaemonUpdate(baseUrl: string): Promise<DaemonUpdateResult> {
  return request(baseUrl, "/api/update", { method: "POST" }, 10 * 60_000);
}

/** Notices the model sent with `push_notification` newer than `after` (a daemon sequence number).
 * The same path serves both transports: direct HTTP, and the encrypted Anywhere bridge route
 * `list_notices`. */
export async function getNotices(baseUrl: string, after = 0): Promise<NoticesResponse> {
  return parseNoticesResponse(await request<unknown>(baseUrl, `/api/notices?after=${Math.max(0, Math.floor(after))}`));
}

export interface RecoveryBackup {
  name: string;
  /** The schema version this copy was taken before migrating to. */
  before_version: number;
  bytes: number;
  modified: number;
}

/** What a daemon whose session store will not open reports about it. */
export interface RecoveryStatus {
  error: string;
  schema_version: number;
  data_dir: string;
  backups: RecoveryBackup[];
  can_open_folder: boolean;
}

export interface RecoveryOutcome {
  ok: boolean;
  message: string;
}

export function getRecovery(baseUrl: string): Promise<RecoveryStatus> {
  return expectObject(request(baseUrl, "/api/recovery"), "recovery");
}

export function retryRecovery(baseUrl: string): Promise<RecoveryOutcome> {
  return request(baseUrl, "/api/recovery/retry", { method: "POST" }, 60_000);
}

export function restoreRecoveryBackup(baseUrl: string, backup: string): Promise<RecoveryOutcome> {
  return request(
    baseUrl,
    "/api/recovery/restore",
    { method: "POST", body: JSON.stringify({ backup }) },
    60_000,
  );
}

export function openRecoveryFolder(baseUrl: string): Promise<RecoveryOutcome> {
  return request(baseUrl, "/api/recovery/open-folder", { method: "POST" });
}

/** Bounded aggregate diagnostics; deliberately excludes secrets, paths, prompts, and logs. */
export function getDiagnostics(baseUrl: string): Promise<DiagnosticsResponse> {
  return expectObject(request(baseUrl, "/api/diagnostics"), "diagnostics");
}

/** 503 (`ApiError.status === 503`) when the daemon has no VAPID key configured. */
export function getPushKey(baseUrl: string): Promise<PushKeyResponse> {
  return request(baseUrl, "/api/push/key");
}

export function subscribePush(
  baseUrl: string,
  body: PushSubscribeRequest,
): Promise<OkResponse> {
  return request(baseUrl, "/api/push/subscribe", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function unsubscribePush(
  baseUrl: string,
  body: PushUnsubscribeRequest,
): Promise<OkResponse> {
  return request(baseUrl, "/api/push/unsubscribe", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

// ---------------------------------------------------------------------------
// Terminal dock (WS /ws/terminal)
// ---------------------------------------------------------------------------

/** Client → server frames on `/ws/terminal`. */
export type TerminalClientFrame =
  | { kind: "input"; data: string }
  | { kind: "resize"; cols: number; rows: number }
  | { kind: "clear" }
  | { kind: "close" };

export type TerminalStatus = "running" | "exited";

export interface TerminalSessionSummary {
  terminal_id: string;
  status: TerminalStatus;
  clients: number;
  updated_at_ms: number;
  /** Output counter: it moves whenever the terminal prints or is cleared. Older daemons omit it. */
  sequence?: number;
  /** The shell's own exit code; absent while it runs and when it was killed. */
  exit_code?: number | null;
}

type TerminalServerFrame =
  | { kind: "status"; status: TerminalStatus; exitCode: number | null }
  | { kind: "cleared" };

export interface TerminalSocketHandlers {
  /** Decoded pty output. UTF-8 is decoded in STREAMING mode, so a multi-byte glyph split across
   * two frames is reassembled instead of turning into replacement characters. */
  onOutput: (chunk: string) => void;
  onStatus?: (status: TerminalStatus, exitCode: number | null) => void;
  onClear?: () => void;
  onOpen?: () => void;
  onClose?: (event: { code: number; reason: string }) => void;
  onError?: (error: unknown) => void;
}

export interface TerminalSocketOptions {
  terminalId?: string;
  size?: { cols: number; rows: number };
  restart?: boolean;
}

export interface TerminalSocket {
  send: (data: string) => boolean;
  resize: (cols: number, rows: number) => boolean;
  clear: () => boolean;
  kill: () => boolean;
  /** Detach this client without stopping the daemon-owned terminal process. */
  close: () => void;
}

export function listTerminalSessions(
  baseUrl: string,
  sessionId: string,
): Promise<TerminalSessionSummary[]> {
  return request(baseUrl, `/api/terminals${qs({ session: sessionId })}`);
}

/** Discard a daemon-owned terminal and its history: attach just long enough to say so. */
export function closeTerminal(baseUrl: string, sessionId: string, terminalId: string): void {
  let socket: TerminalSocket | null = null;
  try {
    socket = openTerminalSocket(
      baseUrl,
      sessionId,
      {
        onOutput: () => undefined,
        onOpen: () => {
          socket?.kill();
          setTimeout(() => socket?.close(), 400);
        },
      },
      { terminalId },
    );
  } catch {
    // An unroutable host has nothing to close.
  }
}

/** Attach to a daemon-owned PTY in a session's directory. The process survives socket detach. */
export function openTerminalSocket(
  baseUrl: string,
  sessionId: string,
  handlers: TerminalSocketHandlers,
  options: TerminalSocketOptions = {},
): TerminalSocket {
  const url = new URL(`${baseUrl}/ws/terminal`);
  url.protocol =
    url.protocol === "fany:" ? "fany-ws:" : url.protocol === "https:" ? "wss:" : "ws:";
  url.searchParams.set("session", sessionId);
  url.searchParams.set("terminal", options.terminalId ?? "term-1");
  if (options.size) {
    url.searchParams.set("cols", String(options.size.cols));
    url.searchParams.set("rows", String(options.size.rows));
  }
  if (options.restart) url.searchParams.set("restart", "true");

  const socket = new TWebSocket(url.toString());
  socket.binaryType = "arraybuffer";
  const decoder = new TextDecoder();

  socket.onopen = () => handlers.onOpen?.();
  socket.onerror = (error: unknown) => handlers.onError?.(error);
  socket.onclose = (event: { code?: number; reason?: string }) =>
    handlers.onClose?.({ code: event.code ?? 0, reason: event.reason ?? "" });
  socket.onmessage = (event: MessageEvent) => {
    const { data } = event;
    if (typeof data === "string") {
      const control = parseTerminalServerFrame(data);
      if (control?.kind === "status") {
        handlers.onStatus?.(control.status, control.exitCode);
        return;
      }
      if (control?.kind === "cleared") {
        handlers.onClear?.();
        return;
      }
      handlers.onOutput(data);
      return;
    }
    handlers.onOutput(decoder.decode(new Uint8Array(data as ArrayBuffer), { stream: true }));
  };

  const post = (frame: TerminalClientFrame): boolean => {
    if (socket.readyState !== TWebSocket.OPEN) return false;
    socket.send(JSON.stringify(frame));
    return true;
  };

  return {
    send: (data: string) => post({ kind: "input", data }),
    resize: (cols: number, rows: number) => post({ kind: "resize", cols, rows }),
    clear: () => post({ kind: "clear" }),
    kill: () => post({ kind: "close" }),
    close: () => socket.close(),
  };
}

function parseTerminalServerFrame(value: string): TerminalServerFrame | null {
  try {
    const frame = JSON.parse(value) as {
      kind?: string;
      status?: string;
      exit_code?: unknown;
    };
    if (frame.kind === "cleared") return { kind: "cleared" };
    if (
      frame.kind === "status"
      && (frame.status === "running" || frame.status === "exited")
    ) {
      const exitCode = typeof frame.exit_code === "number" ? frame.exit_code : null;
      return { kind: "status", status: frame.status, exitCode };
    }
  } catch {
    // A non-control text frame is a human-readable daemon error.
  }
  return null;
}

// ---------------------------------------------------------------------------
// IDE mode routes (crates/forge-cli/src/serve_ide.rs, serve_git/{hunk,changes}.rs)
// ---------------------------------------------------------------------------

export type GitHunkAction = "stage" | "unstage" | "revert";
/** `patch` is a single-file, single-hunk unified diff; `hunk_header` is its `@@` line. `revert`
 * undoes the hunk in the working tree only; a staged hunk is `unstage`d first. */
export interface GitHunkRequest {
  session: string;
  path: string;
  hunk_header: string;
  patch: string;
  action: GitHunkAction;
}
export interface GitHunkResponse { ok: boolean; action: GitHunkAction; }
/** 409 `stale_patch` means the file moved on: refetch the diff. 409 `session_busy` means a revert
 * was refused mid-turn. */
export function applyGitHunk(baseUrl: string, body: GitHunkRequest): Promise<GitHunkResponse> {
  return request(baseUrl, "/api/git/hunk", { method: "POST", body: JSON.stringify(body) });
}

/** One line a recorded `write_file`/`edit_file` wrote. Lines nobody recorded are absent. */
export interface BlameLine {
  line: number;
  session_id: string;
  /** `seq` of the assistant message whose tool call wrote the line. */
  turn: number;
  model: string | null;
  tool_call_id: string | null;
  prompt_summary: string | null;
  created_at: number | null;
}
export interface BlameResponse { path: string; line_count: number; lines: BlameLine[]; }
export function getBlame(baseUrl: string, session: string, path: string): Promise<BlameResponse> {
  return request(baseUrl, `/api/blame${qs({ session, path })}`);
}

export interface SessionJob {
  id: number;
  command: string;
  running: boolean;
  /** `running`, `exited N` or `gone`. */
  status: string;
  started_at: number;
}
export interface SessionJobsResponse { jobs: SessionJob[]; }
export interface JobTailResponse { id: number; running: boolean; status: string; text: string; }
export function getSessionJobs(baseUrl: string, session: string): Promise<SessionJobsResponse> {
  return request(baseUrl, `/api/sessions/${encodeURIComponent(session)}/jobs`);
}
export interface HistorySearchHit {
  seq: number;
  role: string;
  /** The match in context; matched words are wrapped in `[` `]`. */
  snippet: string;
  /** Folded out of the model's context by a compaction (still stored, still readable). */
  folded: boolean;
}
export interface HistorySearchResponse { hits: HistorySearchHit[]; }
/** Ranked word search over a session's whole history, folded rows included. */
export function searchSessionHistory(
  baseUrl: string,
  session: string,
  query: string,
  limit = 30,
): Promise<HistorySearchResponse> {
  return request(
    baseUrl,
    `/api/sessions/${encodeURIComponent(session)}/history/search${qs({ q: query, limit })}`,
  );
}
export function getJobTail(
  baseUrl: string,
  session: string,
  job: number,
  lines?: number,
): Promise<JobTailResponse> {
  return request(
    baseUrl,
    `/api/sessions/${encodeURIComponent(session)}/jobs/${job}/tail${qs({ lines })}`,
  );
}

export interface ChangedFile {
  path: string;
  kind: "created" | "modified" | "deleted" | "renamed";
  adds: number;
  dels: number;
  /** Changes whenever the file's current content does; drop "reviewed" marks on a new value. */
  content_hash: string;
  /** "routine" when every hunk is safe to accept in bulk. Absent from an older daemon. */
  risk?: HunkRisk;
  risk_reason?: string;
  look_hunks?: number;
  routine_hunks?: number;
}
export interface SessionChanges {
  /** A session id, or the synthetic group `"unattributed"`. */
  session_id: string;
  title: string;
  branch: string;
  worktree: string | null;
  waiting: boolean;
  busy: boolean;
  files: ChangedFile[];
  truncated: number;
}
export interface ProjectChangesResponse { cwd: string; sessions: SessionChanges[]; }
export const UNATTRIBUTED_SESSION_ID = "unattributed";
export function getProjectChanges(baseUrl: string, cwd: string): Promise<ProjectChangesResponse> {
  return request(baseUrl, `/api/projects/changes${qs({ cwd })}`);
}
