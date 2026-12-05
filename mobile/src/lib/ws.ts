// WebSocket client for the Forge daemon session protocol v10. See protocol/remote-v10.json.
//
// One `Snapshot` frame per server message (full state, not a delta). Client tracks the
// last-seen `revision` and reconnects with `?rev=<revision>` for replay; `resync:true`
// frames are accepted even though `revision` jumps. `closed:true` stops all reconnects.

import { useCallback, useEffect, useRef, useState } from "react";
import { AppState, type AppStateStatus, Platform } from "react-native";

import { createFrameCoalescer } from "./frameCoalescer";
import { requestHostRediscovery } from "./hostDiscovery";
import { createSessionFrameSink } from "./sessionFrameSink";
import { createStreamStore, type StreamStore } from "./streamStore";
import { accumulateStreaming, EMPTY_STREAMING, streamingDisplayText, type StreamingAccumulator } from "./streamingText";
import {
  clearHostRestarting,
  HOST_GOING_AWAY_CODE,
  isHostRestarting,
  markHostRestarting,
  HOST_RESTART_RETRY_MS,
} from "./hostStatus";
import { reportInputError } from "./scopeDenied";
import { TWebSocket } from "./transport";
import { backoffDelay, shouldRediscover, stateOnBackground } from "./wsBackoff";
import { decideSnapshotRevision } from "./sessionReconciler";
import { isValidSnapshotFrame as isValidSnapshotIdentity } from "./remoteProtocol";
export { PROTOCOL_VERSION } from "./remoteProtocol";

// ---------------------------------------------------------------------------
// Wire types (verbatim field names, §1.3)
// ---------------------------------------------------------------------------

export interface SnapshotTask {
  title: string;
  status: "pending" | "in_progress" | "done";
  /** v9 additive, reserved: the task machinery (`update_tasks`) tracks no owner, so the host
   * always sends null. Render tasks as unassigned — never infer an owner from this. */
  assignee?: string | null;
}

/** v9 additive: where one transcript line came from, so a tool result can render as a block
 * instead of being guessed at from its text.
 *
 * `"nudge"` mirrors `lib/api.ts`'s `TranscriptKind` for a shared vocabulary across both wires,
 * but the live socket does not actually emit it today — a harness-injected continuation nudge
 * isn't echoed into the live scrollback, only persisted (see `/api/history`'s `kind`). Kept here
 * so `toHistoryRow` (transcriptFiller.ts) never has to narrow between the two. */
export type TranscriptKind = "user" | "assistant" | "tool" | "system" | "nudge" | "job_notice" | "harness_notice";

/** v9 additive: `Snapshot.transcript` with provenance — same lines, same order, one row per
 * entry. Empty from a pre-v9 host, which is why `transcript` remains the fallback. */
export interface TranscriptRow {
  kind: TranscriptKind;
  text: string;
  /** Tool name on `kind: "tool"` rows. */
  tool?: string | null;
  /** "ok" | "failed" on a tool RESULT row; null on the call row that precedes it. */
  meta?: string | null;
}

export interface SnapshotSubagent {
  // v8.1 additive: `id` (stable row key), `phase` (workflow phase name, null for plain
  // subagents), `ok` (last-turn success). Server serializes Option<T> as T|null.
  id: string;
  agent: string;
  task: string;
  model: string | null;
  phase: string | null;
  last: string;
  done: boolean;
  ok: boolean;
  cost: number;
  /** v9 additive, reserved: subagents run headless (a permission `Ask` resolves as Deny inside
   * a child), so no child is ever blocked on its own prompt and the host always sends null.
   * Session-level prompts live on `Snapshot.permission_prompt`. */
  permission_prompt?: string | null;
  /** The child's own persisted session id, when the host can serve it as a nested read-only
   * session (`/ws?session=<id>`, `/api/history`). Absent from older hosts and for subagents that
   * have no session of their own — those rows stay non-interactive. */
  session_id?: string | null;
}

/** v8.1 additive: workflow-run state. Absent/null when no workflow is active. Server
 * serializes Option<T> as T|null. Workflow agent rows are the `Snapshot.subagents` entries
 * whose `phase` is set. */
export interface SnapshotWorkflow {
  active: boolean;
  name: string | null;
  phases: string[];
  logs: string[];
  finished_ok: boolean | null;
  summary: string | null;
}

export interface OverlayRow {
  id: string;
  label: string;
  detail: string;
  selected: boolean;
  group: string | null;
}

export interface Overlay {
  kind: string; // "palette" | "picker:<k>" | "config" | "overlay:usage" | "overlay:mesh" | "overlay:workflow"
  title: string;
  rows: OverlayRow[];
  selected: number;
  filter: string | null;
  free_text: boolean;
  body: string | null;
}

export interface DiffHunk {
  header: string;
  lines: string[]; // first char is the gutter: "+" | "-" | " "
}

export interface DiffFile {
  path: string;
  kind: "created" | "modified" | "deleted";
  binary: boolean;
  adds: number;
  dels: number;
  hunks: DiffHunk[];
  skipped_lines: number;
}

export interface Diff {
  pending: boolean;
  skipped_files: number;
  files: DiffFile[];
}

export interface PlanStep {
  title: string;
  detail: string;
  /** v9 additive: the status of the task an approved plan seeded from this step (approval is
   * what gives a step execution state at all). "queued" whenever no task carries the step's
   * title — an unapproved proposal, or a task list the model has rewritten. Absent from a
   * pre-v9 host, which reads the same as "queued". */
  status?: "queued" | "in_progress" | "done";
}

export interface Plan {
  title: string;
  steps: PlanStep[];
  notes: string | null;
}

export interface QuestionOption {
  label: string;
  description: string;
}

/** One question of an `ask_user` form (v11 additive; see `Snapshot.question_form`). */
export interface FormQuestion {
  header: string;
  text: string;
  options: QuestionOption[];
  multi: boolean;
  allow_other: boolean;
  allow_note: boolean;
  /** MCP elicitation of a password/token: render masked, never echo. Absent = false. */
  secret?: boolean;
}

/** The answer to one `FormQuestion`, sent back as `answer{text: JSON.stringify({answers})}`. */
export interface FormAnswer {
  selected: string[];
  other?: string | null;
  note?: string | null;
}

export type GoalPhase = "active" | "paused" | "budget_limit" | "complete" | "failed" | "cancelled" | "handed_off";

/** One session of a goal's fresh-worker relay chain. `reason` (`wedged`, `stalled`, `worn`) is why
 * that session handed the goal on; absent for the session that holds it now. */
export interface SnapshotRelayLink {
  session_id: string;
  state: GoalPhase;
  reason?: string;
}

/** Additive: the `/goal` run as the host tracks it. Absent from an older host and before any goal
 * starts; a client then falls back to the transient notes (see `lib/goalState.ts`). */
export interface SnapshotGoal {
  objective: string;
  state: GoalPhase;
  iteration: number;
  tokens_used: number;
  max_tokens: number | null;
  max_minutes: number | null;
  /** Run time as of `synced_at`; only an `active` goal keeps running past it. */
  elapsed_secs: number;
  /** Unix ms of the last update to the counters above. */
  synced_at: number;
  gates: string[];
  /** Why a goal that did not complete stopped. */
  reason: string | null;
  /** A pause or clear that applies when the turn in flight ends. */
  pending: "pause" | "clear" | null;
  /** The spend envelope (`/goal --budget`). Absent when the goal has none or the host predates it. */
  envelope?: SnapshotEnvelope | null;
  /** The validation contract of a `/goal --contract` run and the validator's latest results.
   * Absent when the goal has none or the host predates it. */
  contract?: SnapshotContract | null;
  /** The sessions the goal has run in, oldest first. Absent for a goal that never changed worker. */
  relay?: SnapshotRelayLink[];
}

/** One row of a goal contract: `state` is `pass`, `fail`, or `pending` before the validator has
 * run. `proof` is the tail of the check's output. */
export interface SnapshotAssertion {
  id: number;
  text: string;
  command: string;
  expect: string;
  state: "pass" | "fail" | "pending" | "unverified";
  reason: string;
  proof: string;
  /** Path of a screenshot a behaviour (QA) probe took; served by the evidence image route. */
  artifact?: string | null;
  /** True for a behaviour assertion the QA runner starts and probes. */
  behaviour?: boolean;
}

export interface SnapshotContract {
  /** The host's ready-to-show line, e.g. `2/3 pass`. */
  headline: string;
  approved: boolean;
  /** How many times the validator has run. */
  rounds: number;
  passed: number;
  total: number;
  /** Unix seconds of the last validator run. */
  checked_at: number | null;
  assertions: SnapshotAssertion[];
  /** Present for a `/goal --mission` run: the milestones the assertions are grouped by. */
  mission?: SnapshotMission | null;
}

export interface SnapshotMilestone {
  /** 1-based. */
  index: number;
  title: string;
  state: "done" | "active" | "upcoming";
  passed: number;
  total: number;
  /** The contract assertions that prove this milestone, in order. */
  assertion_ids: number[];
}

/** A mission: milestones done in order, each by a fresh worker. `progress` is the host's
 * ready-to-show line, e.g. `milestone 2/4: 3/5 pass`. */
export interface SnapshotMission {
  current: number;
  total: number;
  progress: string;
  milestones: SnapshotMilestone[];
}

/** How much of a goal's spend envelope is used. `unit` is `percent` of a subscription window or
 * `usd`; `meter` is the host's ready-to-show line. */
export interface SnapshotEnvelope {
  unit: "percent" | "usd";
  used: number;
  slice: number;
  label: string;
  meter: string;
  spent: boolean;
  unverified: boolean;
  /** When the measured window resets, Unix seconds. */
  resets_at: number | null;
  /** When a goal paused on this envelope continues by itself, Unix seconds. Absent when it will not. */
  resumes_at?: number | null;
}

/** A rule a permission prompt offers: `rule` exactly as it would be written (`cargo test *`),
 * `allows` how many times the shape was allowed in this project. */
export interface PermissionSuggestion {
  rule: string;
  allows: number;
}

/** The repository an idle Home-scope session keeps `cd`-ing into; `path` is echoed back in
 * `project_move` / `project_dismiss` so a stale tap is dropped by the host. */
export interface ProjectSuggestion {
  path: string;
  name: string;
  calls: number;
}

export interface Snapshot {
  protocol: number;
  session_id: string;
  title: string;
  cwd: string;
  worktree: string | null;
  project_initialized: boolean;
  project_init_hint: string | null;
  exposure: string; // "loopback" | "LAN" | "public (…)"
  busy: boolean;
  done: boolean;
  temper: string;
  permission_mode?: string;
  effort?: string | null;
  tier: string | null;
  model: string;
  /** Additive: whether `model` is the user's pin rather than the mesh's latest pick. Absent from
   * older hosts — treat as unknown, not as unpinned. */
  model_pinned?: boolean;
  cost_usd: number;
  context_tokens: number;
  context_limit: number | null;
  /** The in-flight reply as the wire sends it (its last 2 KiB). The snapshot `useSessionSocket`
   * hands out always carries "" here: the whole reply, rebuilt from `streaming_offset`, lives in
   * `UseSessionSocketResult.streamStore` so a token does not re-render everything that reads the
   * snapshot. */
  streaming: string;
  /** Additive: UTF-16 units of the reply before the wire's `streaming` tail (0/absent: none). */
  streaming_offset?: number;
  /** Additive: what the running turn is doing ("model reasoning", "running tool"); "" idle. */
  activity?: string;
  /** Additive: when the running turn started, Unix ms; 0/absent when idle or unknown. */
  turn_started_at?: number;
  /** Additive: the expert-on-call line ("expert: <model> · 1 consult · 2.1% of weekly window"),
   * absent until the session has consulted its expert. */
  expert?: string;
  transcript: string[];
  /** v9 additive: `transcript` with per-line provenance. Absent/empty from a pre-v9 host —
   * fall back to `transcript` rather than rendering nothing. */
  transcript_rows?: TranscriptRow[];
  tasks: SnapshotTask[];
  subagents: SnapshotSubagent[];
  // v8.1 additive: active workflow-run state, null when no workflow is running.
  workflow?: SnapshotWorkflow | null;
  goal?: SnapshotGoal | null;
  queued: string[];
  permission_prompt: string | null;
  /** Additive: a standing rule the pending permission prompt offers because this command shape
   * was allowed several times in the project and never refused. Absent from an older host. */
  permission_suggestion?: PermissionSuggestion | null;
  /** Additive: "this session is working in <repo> — move it there?" while idle. Absent from an
   * older host. */
  project_suggestion?: ProjectSuggestion | null;
  question: string | null;
  question_options: QuestionOption[];
  question_allow_other: boolean;
  /** v11 additive: the whole `ask_user` form. Absent from an older host — fall back to the
   * single `question` fields. */
  question_form?: FormQuestion[] | null;
  question_index?: number;
  overlay: Overlay | null;
  diff: Diff | null;
  plan: Plan | null;
  copy_text: string | null;
  /** AI-suggested likely next user prompt, refreshed after each completed turn. Absent/null
   * while none is available — never implies one is pending. */
  suggested_prompt?: string | null;
  prompt_seq: number;
  /** Rows that ever entered the host's live transcript tail; absent from an older host. */
  transcript_total?: number;
  notes: string[];
  revision: number;
  resync: boolean;
  closed: boolean;
  /** Set only on the snapshot of a subagent child session, naming the session it hangs off. */
  parent?: { id: string; title: string } | null;
  /** Why the last turn failed, from the turn's end until the next turn starts. */
  thread_error?: ThreadError | null;
  /** How the last turn ended when it did not finish cleanly: the stored reason, a plain label and
   * when (unix seconds). Absent after a clean answer and from an older host. */
  last_turn_end?: { reason: string; label: string; at: number; advice?: string; resumable?: boolean } | null;
  /** On the resync frame of a reconnect the host could not replay: how many updates were missed. */
  history_gap?: { count: number; reason: string } | null;
  /** Progress of the worktree's background copy + `setup`; absent when nothing was provisioned. */
  worktree_setup?: { state: "running" | "done" | "failed" | "interrupted"; message: string } | null;
  /** One line saying what a worktree session was branched from, e.g. "based on origin/main @1a2b3c4
   * (local main was 3 behind)". Absent from an older host and for sessions without a new worktree. */
  worktree_base?: string | null;
  /** Additive: the rolling output of the foreground tool call in flight (last few lines, ANSI
   * stripped) and how long it has run. Absent from an older host and when nothing is reporting. */
  live_tail?: SnapshotLiveTail | null;
  /** Additive: set while the turn waits out a provider outage (`mesh.outage_wait_secs`). Times are
   * unix seconds. Absent from an older host and whenever the provider is answering. */
  outage?: SnapshotOutage | null;
  /** Additive: the local CI plan for the session's repository (plan size, the run in flight, the
   * last run per step, the step holding a goal or push back). Absent from an older host and until
   * the repository has had a run. The plan itself is `GET /api/sessions/{id}/ci`. */
  ci?: SnapshotCi | null;
}

export interface SnapshotCi {
  runnable: number;
  skipped: number;
  running?: { name: string; index: number; total: number } | null;
  steps: { key: string; name: string; status: "pass" | "fail" | "skip" | "not_run"; secs: number }[];
  finished_unix?: number | null;
  ok?: boolean | null;
  blocked?: { key: string; name: string; via: "goal" | "push" } | null;
}

export interface SnapshotOutage {
  model: string;
  provider: string;
  since_unix: number;
  next_try_unix: number;
  until_unix: number;
  attempts: number;
  reason: string;
}

export interface SnapshotLiveTail {
  tool: string;
  lines: string[];
  elapsed_ms: number;
}

export interface ThreadError {
  category: "rate_limit" | "auth" | "context" | "network" | "provider" | "other";
  summary: string;
  details: string;
}

/** Protocol identity guard narrowed to the full snapshot contract used by this adapter. */
export function isValidSnapshotFrame(value: unknown): value is Snapshot {
  return isValidSnapshotIdentity(value);
}

export type RemoteInput =
  | {
      kind: "prompt";
      text: string;
      /** Server-relative upload paths this specific prompt carries (Composer's `SentAttachment`s
       * with a `path`) — correlates an attachment to THIS send so it can't leak into an
       * unrelated adjacent prompt. Omitted (not just empty) by any caller that predates this
       * field; the server treats a missing/empty list as "fall back to the old ambient
       * upload-then-prompt sequence". */
      attachments?: { path: string; image: boolean }[];
      /** Idempotency key chosen once at compose time and reused on every retry/flush; a daemon
       * that already queued this id drops the repeat. Older daemons ignore the unknown field. */
      client_msg_id?: string;
    }
  // "Queue, don't steer": waits behind the running turn and is never offered to it. Needs a
  // daemon with `chat.follow_up` (see lib/followUp.ts); an older one would drop the frame.
  | { kind: "queue"; text: string; attachments?: { path: string; image: boolean }[]; client_msg_id?: string }
  // Reorders / promotes one server-queued prompt; index+text echo Snapshot.queued like dequeue.
  | { kind: "queue_move"; index: number; text: string; to: number }
  | { kind: "queue_send_now"; index: number; text: string }
  // scope "session" = allow for this session; "rule" = allow and accept the offered
  // `permission_suggestion` (writes a project always-allow rule).
  | { kind: "allow"; yes: boolean; seq: number; note?: string; scope?: "session" | "rule" }
  | { kind: "answer"; text: string; seq: number }
  | { kind: "project_move"; path: string }
  | { kind: "project_dismiss"; path: string }
  | { kind: "interrupt" }
  // Cancels one server-queued prompt; index+text echo Snapshot.queued so a shifted queue is
  // detected server-side and dropped as stale.
  | { kind: "dequeue"; index: number; text: string }
  | { kind: "key"; key: string }
  | { kind: "overlay_select"; id: string }
  | { kind: "overlay_nav"; delta: number }
  | { kind: "overlay_filter"; text: string }
  | { kind: "overlay_cancel" };

export type ConnectionState =
  | "idle"
  | "connecting"
  | "open"
  | "reconnecting"
  | "unreachable"
  | "paused"
  | "closed";

// After this many consecutive failed attempts (~15s of backoff), stop presenting the
// outage as a routine "reconnecting…" blip and escalate to a harder "unreachable"
// state — retries keep running in the background, but the UI should say so plainly
// instead of leaving the user staring at a soft, indefinite "reconnecting…" forever.
const UNREACHABLE_AFTER_ATTEMPTS = 5;
const LIVENESS_TIMEOUT_MS = 35_000;

function wsUrl(baseUrl: string, sessionId: string, rev: number): string {
  const u = new URL(`${baseUrl}/ws`);
  u.protocol = u.protocol === "fany:" ? "fany-ws:" : u.protocol === "https:" ? "wss:" : "ws:";
  u.searchParams.set("session", sessionId);
  u.searchParams.set("rev", String(rev));
  return u.toString();
}

export interface UseSessionSocketResult {
  snapshot: Snapshot | null;
  /** The reply being written, rebuilt from every frame. Subscribe with `useStreamText`. */
  streamStore: StreamStore;
  connectionState: ConnectionState;
  send: (input: RemoteInput) => boolean;
  /** Reconnect a socket the daemon marked `closed`, from a fresh revision. */
  reopen: () => void;
}

/**
 * Connects `/ws?session&rev`, exposes the latest Snapshot, and a `send` for RemoteInput.
 * Auto-reconnects with backoff + rev replay; pauses on app background, resumes on
 * foreground (UI_RULES.md #20).
 */
export function useSessionSocket(
  baseUrl: string | null,
  sessionId: string | null,
): UseSessionSocketResult {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [streamStore] = useState(createStreamStore);
  const [connectionState, setConnectionState] = useState<ConnectionState>("idle");
  // One committed snapshot per paint (lib/frameCoalescer.ts); the streamed reply is rebuilt from
  // every frame first, so coalescing never loses text.
  const [sink] = useState(() => createSessionFrameSink<Snapshot>(streamStore, setSnapshot));
  const [frames] = useState(() => createFrameCoalescer<Snapshot>(sink.commit));
  const streamingRef = useRef<StreamingAccumulator>(EMPTY_STREAMING);

  const wsRef = useRef<WebSocket | null>(null);
  const revRef = useRef(0);
  const attemptRef = useRef(0);
  // Set when a revision gap forced the current socket closed (see onmessage). A gap is a replay
  // artifact, not a connection failure, so onclose reconnects immediately at attempt 0 without
  // escalating backoff or the unreachable counter.
  const resyncPendingRef = useRef(false);
  // Updates a non-contiguous frame skipped, until the reconnect it forced answers: if that
  // answer is a resync (the host could not replay them) the client reports the gap itself,
  // for a host that does not send `history_gap`.
  const skippedRef = useRef(0);
  const reconnectTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const socketGenerationRef = useRef(0);
  const closedRef = useRef(false);
  const appStateRef = useRef<AppStateStatus>(AppState.currentState);
  const shouldRunRef = useRef(true);
  const livenessTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clearReconnectTimer = useCallback(() => {
    if (reconnectTimerRef.current != null) {
      clearTimeout(reconnectTimerRef.current);
      reconnectTimerRef.current = null;
    }
  }, []);

  const clearLivenessTimer = useCallback(() => {
    if (livenessTimerRef.current != null) {
      clearTimeout(livenessTimerRef.current);
      livenessTimerRef.current = null;
    }
  }, []);

  const teardown = useCallback(() => {
    clearReconnectTimer();
    clearLivenessTimer();
    if (wsRef.current) {
      const ws = wsRef.current;
      wsRef.current = null;
      ws.onopen = null;
      ws.onmessage = null;
      ws.onerror = null;
      ws.onclose = null;
      try {
        ws.close();
      } catch {
        // already closed
      }
    }
  }, [clearReconnectTimer, clearLivenessTimer]);

  const connect = useCallback(() => {
    if (!baseUrl || !sessionId || closedRef.current || !shouldRunRef.current) return;
    teardown();
    setConnectionState((s) =>
      s === "idle" ? "connecting" : s === "unreachable" ? "unreachable" : "reconnecting",
    );

    const scheduleRetry = () => {
      const delay = backoffDelay(attemptRef.current);
      attemptRef.current += 1;
      if (shouldRediscover(attemptRef.current)) requestHostRediscovery();
      clearReconnectTimer();
      reconnectTimerRef.current = setTimeout(connect, delay);
    };

    const generation = ++socketGenerationRef.current;
    let ws: WebSocket;
    try {
      ws = new TWebSocket(wsUrl(baseUrl, sessionId, revRef.current));
    } catch {
      // A constructor that throws (a transport rejecting the URL, a native socket module not
      // ready straight after foregrounding) fires no `onclose`, so nothing below would ever
      // schedule another attempt: the screen sat on "reconnecting…" until the app was reopened.
      // Treat it exactly like a failed connection and take the normal backoff path.
      setConnectionState(attemptRef.current >= UNREACHABLE_AFTER_ATTEMPTS ? "unreachable" : "reconnecting");
      scheduleRetry();
      return;
    }
    wsRef.current = ws;

    const armLivenessWatchdog = () => {
      clearLivenessTimer();
      if (appStateRef.current.match(/background|inactive/)) return;
      livenessTimerRef.current = setTimeout(() => {
        livenessTimerRef.current = null;
        if (generation !== socketGenerationRef.current || !shouldRunRef.current) return;
        // A half-open socket never emits close/error, so closing it enters the normal
        // generation-guarded onclose/backoff path below.
        try {
          ws.close();
        } catch {
          // already closed
        }
      }, LIVENESS_TIMEOUT_MS);
    };

    ws.onopen = () => {
      if (generation !== socketGenerationRef.current) return;
      attemptRef.current = 0;
      clearHostRestarting();
      setConnectionState("open");
      armLivenessWatchdog();
    };

    ws.onmessage = (event) => {
      if (generation !== socketGenerationRef.current) return;
      armLivenessWatchdog();
      let data: unknown;
      try {
        data = JSON.parse(String(event.data));
      } catch {
        console.warn("[ws] dropped malformed snapshot frame");
        return;
      }
      // Keepalive heartbeats are expected wire traffic, not malformed snapshots — ack
      // liveness silently instead of warning on every one.
      if (data != null && typeof data === "object" && "keepalive" in (data as object)) {
        reportInputError((data as { input_error?: unknown }).input_error);
        return;
      }
      if (!isValidSnapshotFrame(data)) {
        console.warn("[ws] dropped invalid snapshot frame");
        return;
      }
      if (data.revision != null) {
        const revisionDecision = decideSnapshotRevision(revRef.current, data);
        if (revisionDecision === "replay") {
          // A non-contiguous frame means replay/watch coalescing skipped state. Reconnect
          // from the last known-good revision so the server can replay or explicitly resync.
          // This is a transient gap, not a failed connection — flag it so onclose reconnects
          // at once without counting toward the backoff/unreachable escalation.
          resyncPendingRef.current = true;
          skippedRef.current = Math.max(0, data.revision - revRef.current - 1);
          ws.close();
          return;
        }
        // Dedupe on revision, but always accept resync frames (revision may jump).
        if (revisionDecision === "duplicate") return;
        revRef.current = data.revision;
      }
      if (data.resync && !data.history_gap && skippedRef.current > 0) {
        data.history_gap = { count: skippedRef.current, reason: "replay_window_exceeded" };
      }
      skippedRef.current = 0;
      streamingRef.current = accumulateStreaming(streamingRef.current, data.streaming ?? "", data.streaming_offset);
      const fullStreaming = streamingDisplayText(streamingRef.current);
      frames.push(fullStreaming === data.streaming ? data : { ...data, streaming: fullStreaming });
      if (data.closed) {
        frames.flush();
        closedRef.current = true;
        setConnectionState("closed");
        teardown();
      }
    };

    ws.onerror = () => {
      // onclose follows; reconnect scheduled there.
    };

    ws.onclose = (event?: { code?: number }) => {
      if (generation !== socketGenerationRef.current) return;
      if (event?.code === HOST_GOING_AWAY_CODE) markHostRestarting();
      wsRef.current = null;
      if (closedRef.current || !shouldRunRef.current) return;
      if (resyncPendingRef.current) {
        // A revision gap forced this close, not a real outage. Reconnect immediately from the
        // last good revision without incrementing attemptRef, so a transient replay gap never
        // imposes backoff or falsely escalates to "unreachable".
        resyncPendingRef.current = false;
        setConnectionState("reconnecting");
        clearReconnectTimer();
        reconnectTimerRef.current = setTimeout(connect, 0);
        return;
      }
      // A host that said it is restarting is retried quickly and never escalates to "unreachable".
      if (isHostRestarting()) {
        setConnectionState("reconnecting");
        clearReconnectTimer();
        reconnectTimerRef.current = setTimeout(connect, HOST_RESTART_RETRY_MS);
        return;
      }
      setConnectionState(attemptRef.current >= UNREACHABLE_AFTER_ATTEMPTS ? "unreachable" : "reconnecting");
      scheduleRetry();
    };
  }, [baseUrl, sessionId, teardown, clearReconnectTimer, clearLivenessTimer, frames]);

  // Remembers which (server, session) this hook last connected for. When the effect re-runs for
  // the SAME key it is a resume — a hidden <Activity> (a kept-alive session the user navigated
  // away from) being shown again: its effects were cleaned up, closing the socket, so nothing
  // streamed while it was hidden. Keep the last snapshot on screen and the revision so the daemon
  // replays only the gap, instead of blanking to a skeleton and refetching everything.
  const connectedKeyRef = useRef<string | null>(null);

  useEffect(() => {
    const key = `${baseUrl}|${sessionId}`;
    const resuming = connectedKeyRef.current === key;
    connectedKeyRef.current = key;
    closedRef.current = false;
    attemptRef.current = 0;
    shouldRunRef.current = true;
    frames.cancel();
    if (!resuming) {
      revRef.current = 0;
      streamingRef.current = EMPTY_STREAMING;
      sink.reset();
      setConnectionState("idle");
    }
    connect();
    return () => {
      shouldRunRef.current = false;
      frames.cancel();
      sink.cancel();
      teardown();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [baseUrl, sessionId]);

  useEffect(() => {
    const goBackground = () => {
      shouldRunRef.current = false;
      teardown();
      setConnectionState((current) => stateOnBackground<ConnectionState>(current, "closed", "paused"));
    };
    const goForeground = () => {
      shouldRunRef.current = true;
      // Whatever backoff the last background-time failures accrued is stale: the user is looking
      // at the screen now, so the first attempt is immediate and the "unreachable" escalation
      // starts from zero.
      attemptRef.current = 0;
      resyncPendingRef.current = false;
      connect();
    };

    // Web has no AppState lifecycle — branch on the DOM's visibilitychange directly.
    if (Platform.OS === "web") {
      // `appStateRef` gates the liveness watchdog, and on web the AppState listener below never
      // runs — so the ref would keep forever whatever `AppState.currentState` reported at mount.
      // react-native-web derives that from `document.visibilityState`, which is "hidden" for a tab
      // opened in the background (⌘-click, session restore): the watchdog would then be disabled
      // for the whole life of the page and a half-open socket would freeze the session silently.
      // Mirror the DOM's visibility into the ref instead — seeded now, updated on every change.
      const syncAppState = (hidden: boolean) => {
        appStateRef.current = hidden ? "background" : "active";
      };
      const wasHidden = { current: document.visibilityState === "hidden" };
      syncAppState(wasHidden.current);
      const onVisibilityChange = () => {
        const isHidden = document.visibilityState === "hidden";
        syncAppState(isHidden);
        if (isHidden && !wasHidden.current) {
          goBackground();
        } else if (!isHidden && wasHidden.current) {
          goForeground();
        }
        wasHidden.current = isHidden;
      };
      document.addEventListener("visibilitychange", onVisibilityChange);
      return () => document.removeEventListener("visibilitychange", onVisibilityChange);
    }

    const sub = AppState.addEventListener("change", (next: AppStateStatus) => {
      const prev = appStateRef.current;
      appStateRef.current = next;
      if (next.match(/inactive|background/)) {
        goBackground();
      } else if (prev.match(/inactive|background/) && next === "active") {
        goForeground();
      }
    });
    return () => sub.remove();
  }, [connect, teardown]);

  const send = useCallback((input: RemoteInput): boolean => {
    const ws = wsRef.current;
    if (ws && ws.readyState === TWebSocket.OPEN) {
      try {
        ws.send(JSON.stringify(input));
        return true;
      } catch {
        ws.close();
      }
    }
    return false;
  }, []);

  const reopen = useCallback(() => {
    if (!closedRef.current || !shouldRunRef.current) return;
    closedRef.current = false;
    // A resumed session is a new driver whose revisions start over.
    revRef.current = 0;
    attemptRef.current = 0;
    setConnectionState("reconnecting");
    connect();
  }, [connect]);

  return { snapshot, streamStore, connectionState, send, reopen };
}
