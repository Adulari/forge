// react-query v5 hooks over api.ts. Screens call ONLY these hooks (UI_RULES.md #3) —
// never raw fetch. Query keys are namespaced by baseUrl so switching a paired server
// never serves stale cross-server data from the persisted cache.
import {
  type InfiniteData,
  keepPreviousData,
  useInfiniteQuery,
  useMutation,
  useQueries,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import { markFirstDataResolve } from "./performance";
import { fillHistoryGap, mergeNewestHistoryPage } from "./historyMerge";
import type { Crew, CrewBody } from "./crews";
import { catalogHasModel } from "./modelCatalog";
import { useCallback, useEffect, useRef, useState } from "react";
import { useIsFocused } from "expo-router";

import {
  type SessionTreeRow,
  getSessionTree,
  type HookRow,
  getHooks,
  getCrews,
  putCrew,
  deleteCrew,
  type SkillRow,
  getSkills,
  type WorkflowRow,
  getWorkflows,
  type ModelsResponse,
  type ModelReportResponse,
  getModels,
  getModelReport,
  type SessionTurnsResponse,
  type TurnsSummaryResponse,
  getSessionTurns,
  getTurnsSummary,
  type ProvidersResponse,
  type StoreProviderKeyRequest,
  type SetProviderEnabledRequest,
  type OAuthAccountRequest,
  type CustomProviderRequest,
  type AzureProviderRequest,
  getProviders,
  updateModel,
  type UpdateModelRequest,
  storeProviderKey,
  removeProviderKey,
  removeProviderKeys,
  setProviderEnabled,
  switchOAuthAccount,
  removeOAuthAccount,
  saveCustomProvider,
  removeCustomProvider,
  saveAzureProvider,
  removeAzureProvider,
  type ConfigResponse,
  type UpdateConfigRequest,
  getConfig,
  updateConfig,
  type PlanRow,
  getPlans,


  type CreateMcpServerRequest,
  createMcpServer,
  type McpResponse,
  getMcp,
  type UpdateMcpServerRequest,
  updateMcpServer,

  type GitStatusResponse,
  getGitStatus,
  type GitBranchesResponse,
  getGitBranches,
  type GitSwitchRequest,
  type GitCreateBranchRequest,
  type GitBranchActionResponse,
  switchGitBranch,
  createGitBranch,
  type GitDiffResponse,
  type BlameResponse,
  type GitHunkRequest,
  type GitHunkResponse,
  type JobTailResponse,
  type ProjectChangesResponse,
  type SessionJobsResponse,
  applyGitHunk,
  getBlame,
  getJobTail,
  getProjectChanges,
  getSessionJobs,
  searchSessionHistory,
  type HistorySearchResponse,
  getGitDiff,
  type GitPathsRequest,
  type GitCommitRequest,
  type GitCommitResponse,
  stagePaths,
  unstagePaths,
  commitStaged,
  type SessionDiffResponse,
  getSessionDiff,
  getSessionAgents,
  getSessionSpend,
  type SessionSpend,
  type AgentIndexRow,

  type WorkspaceEntriesResponse,
  getWorkspaceEntries,
  type WorkspaceFileResponse,
  getWorkspaceFile,
  type WorkspaceSearchMode,
  type WorkspaceSearchResponse,
  searchWorkspace,
  type WorkspaceWriteRequest,
  writeWorkspaceFile,

  type ScheduleRow,
  type CreateScheduleRequest,
  type ScheduleRun,
  getSchedules,
  getScheduleRuns,
  createSchedule,
  updateSchedule,
  runScheduleNow,
  markScheduleRunRead,
  pauseSchedule,
  resumeSchedule,
  deleteSchedule,

  type ChangelogRelease,
  getChangelog,
  type DiagnosticsResponse,
  getDiagnostics,
  getIdentity,
  getReclaimPreview,
  reclaimHostSpace,
  type AccountSyncStatus,
  getAccountSync,
  updateAccountSync,
  runAccountSyncNow,
  getDaemonUpdate,
  applyDaemonUpdate,

  type ForkSessionRequest,
  forkSession,
  answer as apiAnswer,
  archiveSession,
  markSessionDone,
  restoreSession,
  starSession,
  deleteSession,
  type CreateSessionRequest,
  createSession,
  discardSession,
  getHistory,
  getUsage,
  type UsageResponse,
  getPastSessions,
  getSessions,
  renameSession,
  searchSessions,
  getProjects,
  browseProjects,
  type ProjectCatalog,
  type BrowseProjectsResponse,
  type HistoryRow,
  mergeSession,
  type PastSessionRow,
  type SessionRow,
  subscribePush,
  unsubscribePush,
  transcribeAudio,
  uploadFile,
} from "./api";
import { useAuth } from "./auth";
import { useIsPeeking } from "./peek";
import { pastSessionsRefetchPolicy, sessionsRefetchPolicy, sessionsRetryPolicy } from "./peekQueries";
import { peekFleetRows, rememberFleetRows } from "./anywhere/fleetRowCache";
import { markColdStart } from "./anywhere/relayMetrics";
import { supportsDirectDaemonEndpoints } from "./transport";
import { supportsFleetInvalidationSocket } from "./fleetTransport";
import type { Snapshot } from "./ws";
import { syncWidgetSessions } from "./widgetData";
import {
  addLiveActivityPushTokenListener,
  endLiveActivity,
  startLiveActivity,
  updateLiveActivity,
  type LiveActivityState,
} from "../../modules/live-activity";
import { historyPageSize } from "./historyPaging";
import { formatCwd } from "../theme/typography";
import { usageRefetchInterval, useDesktopShellPrefs } from "./desktopShellPrefs";
import type { HostPressure } from "./hostPressure";

// FleetWatcher receives immediate daemon invalidations over /ws/fleet. This slow poll is only a
// recovery net for proxies/platforms that cannot keep a WebSocket alive.
const SERVER_FLEET_POLL_MS = 5000;
const SERVER_FLEET_BACKOFF_MS = 15000;
const PAST_PAGE_SIZE = 50;
const baselines = new Map<string, number>();

function keys(baseUrl: string | null) {
  return {
    sessions: ["sessions", baseUrl] as const,
    projects: ["projects", baseUrl] as const,
    projectBrowse: (path?: string) => ["projects", "browse", baseUrl, path ?? "default"] as const,
    sessionTree: ["sessions", "tree", baseUrl] as const,
    sessionAgents: (sessionId: string) => ["sessions", "agents", baseUrl, sessionId] as const,
    sessionSpend: (sessionId: string) => ["sessions", "spend", baseUrl, sessionId] as const,
    pastSessions: ["sessions", "past", baseUrl] as const,
    sessionSearch: (query?: string, limit?: number) =>
      query === undefined
        ? (["sessions", "search", baseUrl] as const)
        : (["sessions", "search", baseUrl, query, limit ?? 30] as const),
    // A tools page and a plain page are DIFFERENT row sets (and different `elapsed_ms` zero
    // points), so they get separate cache entries. The tools key extends the plain one, so the
    // prefix invalidation below still refreshes both after a turn completes.
    history: (sessionId: string, includeTools = false) =>
      includeTools
        ? (["history", baseUrl, sessionId, "tools"] as const)
        : (["history", baseUrl, sessionId] as const),
    config: ["config", baseUrl] as const,
    skills: ["skills", baseUrl] as const,
    workflows: (sessionId?: string) => ["workflows", baseUrl, sessionId ?? null] as const,
    models: ["models", baseUrl] as const,
    modelReport: (days: number) => ["models", "report", baseUrl, days] as const,
    sessionTurns: (sessionId: string) => ["sessions", "turns", baseUrl, sessionId] as const,
    turnsSummary: (days: number) => ["turns", "summary", baseUrl, days] as const,
    providers: ["providers", baseUrl] as const,
    hooks: ["hooks", baseUrl] as const,
    crews: ["crews", baseUrl] as const,
    plans: ["plans", baseUrl] as const,

    mcp: ["mcp", baseUrl] as const,
    accountSync: ["account-sync", baseUrl] as const,
    gitStatus: (sessionId: string) => ["git", "status", baseUrl, sessionId] as const,
    gitBranches: (sessionId: string) => ["git", "branches", baseUrl, sessionId] as const,
    gitDiff: (sessionId: string, path: string, staged: boolean, context = 0, ignoreWhitespace = false) =>
      ["git", "diff", baseUrl, sessionId, path, staged, context, ignoreWhitespace] as const,
    sessionDiff: (sessionId: string) => ["sessions", "diff", baseUrl, sessionId] as const,
    workspaceEntries: (sessionId: string, path: string) =>
      ["workspace", "entries", baseUrl, sessionId, path] as const,
    workspaceFile: (sessionId: string, path: string) =>
      ["workspace", "file", baseUrl, sessionId, path] as const,
    workspaceSearch: (
      sessionId: string,
      query: string,
      mode: WorkspaceSearchMode,
      limit: number,
    ) => ["workspace", "search", baseUrl, sessionId, mode, query, limit] as const,
    schedules: ["schedules", baseUrl] as const,
    scheduleRuns: ["schedule-runs", baseUrl] as const,
    changelog: (limit?: number) => ["changelog", baseUrl, limit ?? null] as const,
    diagnostics: ["diagnostics", baseUrl] as const,
    daemonUpdate: ["daemon-update", baseUrl] as const,
    identity: ["identity", baseUrl] as const,
    hostPressure: ["host-pressure", baseUrl] as const,
  };
}

export function useProjects() {
  const { baseUrl } = useAuth();
  return useQuery<ProjectCatalog>({
    queryKey: keys(baseUrl).projects,
    queryFn: () => getProjects(baseUrl as string),
    enabled: baseUrl != null,
    staleTime: 30_000,
  });
}

export function useDiagnostics() {
  const { baseUrl } = useAuth();
  return useQuery<DiagnosticsResponse>({
    queryKey: keys(baseUrl).diagnostics,
    queryFn: () => getDiagnostics(baseUrl as string),
    enabled: baseUrl != null,
    staleTime: 60_000,
    retry: (failureCount, error) =>
      !(error instanceof Error && "status" in error && error.status === 404) && failureCount < 1,
  });
}

const SIX_HOURS_MS = 6 * 3600 * 1000;

/** The daemon's update status. A daemon without the endpoint (404) simply has none to report. */
const FIVE_MINUTES_MS = 5 * 60_000;

export function useDaemonUpdate(enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery({
    queryKey: keys(baseUrl).daemonUpdate,
    queryFn: () => getDaemonUpdate(baseUrl as string),
    enabled: enabled && baseUrl != null,
    staleTime: SIX_HOURS_MS,
    // A pending update is re-read often so a busy daemon gets its update soon after it goes idle.
    refetchInterval: (query) => (query.state.data?.update_available ? FIVE_MINUTES_MS : SIX_HOURS_MS),
    retry: false,
  });
}

/** Cheap update hint from `/api/identity`; the only one a relayed phone can read. */
export function useIdentityUpdateHint(enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery({
    queryKey: keys(baseUrl).identity,
    queryFn: async () => (await getIdentity(baseUrl as string)).update_available ?? null,
    enabled: enabled && baseUrl != null,
    staleTime: SIX_HOURS_MS,
    refetchInterval: SIX_HOURS_MS,
    retry: false,
  });
}

const PRESSURE_REFRESH_MS = 60_000;

/** The host's disk and memory pressure, from `/api/identity` (bridged, so a relayed phone sees it). */
export function useHostPressure(enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery<HostPressure | null>({
    queryKey: keys(baseUrl).hostPressure,
    queryFn: async () => (await getIdentity(baseUrl as string)).pressure ?? null,
    enabled: enabled && baseUrl != null,
    staleTime: PRESSURE_REFRESH_MS / 2,
    refetchInterval: PRESSURE_REFRESH_MS,
    retry: false,
  });
}

/** What Reclaim would free, fetched while the confirmation is open. */
export function useReclaimPreview(enabled: boolean) {
  const { baseUrl } = useAuth();
  return useQuery({
    queryKey: [...keys(baseUrl).hostPressure, "reclaim-preview"],
    queryFn: async () => (await getReclaimPreview(baseUrl as string)).reclaimable_bytes ?? null,
    enabled: enabled && baseUrl != null,
    staleTime: 0,
    gcTime: 0,
    retry: false,
  });
}

/** Reclaim worktree space on the host; direct connections only (see `canReclaimFrom`). */
export function useReclaimHostSpace() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (cwd?: string) => reclaimHostSpace(baseUrl as string, cwd),
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).hostPressure });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).diagnostics });
    },
  });
}

export function useApplyDaemonUpdate() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: () => applyDaemonUpdate(baseUrl as string),
    onSettled: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).daemonUpdate }),
  });
}

/** Account-sync status. An older daemon answers 404 and a signed-out one still answers 200, so
 * neither retries; while any category is on, status is re-read every 30s (the title-bar pill shares this query; background tabs pause). */
export function useAccountSync(enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery<AccountSyncStatus>({
    queryKey: keys(baseUrl).accountSync,
    queryFn: () => getAccountSync(baseUrl as string),
    enabled: enabled && baseUrl != null,
    staleTime: 10_000,
    refetchInterval: (query) =>
      query.state.data?.categories.some((category) => category.enabled) ? 30_000 : 60_000,
    retry: false,
  });
}

export function useUpdateAccountSync() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: { category: string; enabled: boolean }) => updateAccountSync(baseUrl as string, body),
    onSuccess: (status) => queryClient.setQueryData(keys(baseUrl).accountSync, status),
  });
}

export function useRunAccountSyncNow() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: () => runAccountSyncNow(baseUrl as string),
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: keys(baseUrl).accountSync });
      setTimeout(() => void queryClient.invalidateQueries({ queryKey: keys(baseUrl).accountSync }), 3_000);
    },
  });
}

export function useBrowseProjects(path?: string, enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery<BrowseProjectsResponse>({
    queryKey: keys(baseUrl).projectBrowse(path),
    queryFn: () => browseProjects(baseUrl as string, path),
    enabled: enabled && baseUrl != null,
  });
}

/** Live fleet list. Event-driven while connected, with a slow focused recovery poll. */
export function useSessions() {
  const { baseUrl } = useAuth();
  const isFocused = useIsFocused();
  const peeking = useIsPeeking();
  const query = useQuery<SessionRow[]>({
    queryKey: keys(baseUrl).sessions,
    queryFn: () => getSessions(baseUrl as string).then((rows) => {
      markFirstDataResolve();
      markColdStart("firstFleetRows");
      rememberFleetRows(baseUrl, rows);
      return rows;
    }),
    // Last-known rows (relay hosts only) paint at once; `initialDataUpdatedAt: 0` keeps them stale
    // so the refetch still runs, and `dataUpdatedAt === 0` tells the screen they are not live yet.
    initialData: () => peekFleetRows(baseUrl),
    initialDataUpdatedAt: 0,
    ...sessionsRetryPolicy,
    enabled: baseUrl != null,
    refetchIntervalInBackground: false,
    ...sessionsRefetchPolicy({ peeking, isFocused, hasFleetSocket: baseUrl == null || supportsFleetInvalidationSocket(baseUrl) }),
  });
  useEffect(() => {
    // The widget mirrors what the user is looking at, not what slid past under a thumb.
    if (query.data && !peeking) syncWidgetSessions(query.data);
  }, [peeking, query.data]);
  useRoutedModelCatalogSync(query.data);
  return query;
}

/** Sessions already in the cache, without a fetch, timer or widget sync of their own: the
 * composer's `@session:` menu reads names from whatever the sidebar already loaded. */
export function useCachedSessions(): SessionRow[] {
  const { baseUrl } = useAuth();
  const query = useQuery<SessionRow[]>({
    queryKey: keys(baseUrl).sessions,
    queryFn: () => getSessions(baseUrl as string),
    enabled: false,
  });
  return query.data ?? [];
}

/** When the mesh routes a turn to a model the cached catalog cannot name, the host discovered it
 * after that snapshot was taken — ask it to rediscover rather than leaving the model list unable
 * to explain the answer on screen. Each unknown id triggers at most one refresh, so a pinned id
 * the host genuinely doesn't serve can't turn this into a polling loop. */
function useRoutedModelCatalogSync(sessions: SessionRow[] | undefined) {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  const handled = useRef(new Set<string>());
  useEffect(() => {
    if (baseUrl == null || !sessions?.length) return;
    const cached = queryClient.getQueryData<ModelsResponse>(keys(baseUrl).models);
    if (!cached || cached.catalog !== "available") return;
    const unknown = sessions
      .map((row) => row.model)
      .find((model) => model && !handled.current.has(model) && !catalogHasModel(cached, model));
    if (!unknown) return;
    handled.current.add(unknown);
    void getModels(baseUrl, true).then(
      (data) => queryClient.setQueryData(keys(baseUrl).models, data),
      () => undefined,
    );
  }, [baseUrl, queryClient, sessions]);
}

/** Per-server fleet probes for the Settings server switcher. */
export function useServerFleets(servers: { id: string; baseUrl: string; disabled?: boolean }[], pollMs = SERVER_FLEET_POLL_MS) {
  const isFocused = useIsFocused();
  return useQueries({
    queries: servers.map((server) => ({
      // The same key `useSessions` uses for the active server, so the Fleet list and its host
      // chip share one poll instead of each asking the host for `/api/sessions` every 5s — over
      // the relay that was two encrypted round trips per tick for one answer.
      queryKey: ["sessions", server.baseUrl] as const,
      queryFn: () => getSessions(server.baseUrl),
      enabled: !server.disabled,
      refetchInterval: isFocused
        ? (query: { state: { error: unknown } }) =>
            query.state.error ? Math.max(SERVER_FLEET_BACKOFF_MS, pollMs) : pollMs
        : false,
      refetchIntervalInBackground: false,
      retry: false,
    })),
  });
}
/** Past (archived/finished) sessions, infinite by `before` = last row's last_activity. */
export function usePastSessions() {
  const { baseUrl } = useAuth();
  const peeking = useIsPeeking();
  return useInfiniteQuery<PastSessionRow[]>({
    ...pastSessionsRefetchPolicy({ peeking }),
    queryKey: keys(baseUrl).pastSessions,
    queryFn: ({ pageParam }) =>
      getPastSessions(baseUrl as string, {
        limit: PAST_PAGE_SIZE,
        before: pageParam as number | undefined,
      }),
    enabled: baseUrl != null,
    initialPageParam: undefined as number | undefined,
    getNextPageParam: (lastPage) =>
      lastPage.length < PAST_PAGE_SIZE
        ? undefined
        : lastPage[lastPage.length - 1]?.last_activity,
  });
}

/** Server-side search across every session's title/path/id and user-facing transcript. */
export function useSessionSearch(query: string, limit = 30) {
  const { baseUrl } = useAuth();
  const normalized = query.trim();
  const [debounced, setDebounced] = useState(normalized);
  useEffect(() => {
    const timer = setTimeout(() => setDebounced(normalized), 180);
    return () => clearTimeout(timer);
  }, [normalized]);
  const settledQuery = normalized === debounced ? debounced : "";
  const result = useQuery({
    queryKey: keys(baseUrl).sessionSearch(settledQuery, limit),
    queryFn: () => searchSessions(baseUrl as string, settledQuery, limit),
    enabled: baseUrl != null && settledQuery.length >= 2,
    staleTime: 15_000,
  });
  return {
    ...result,
    settledQuery,
    isDebouncing: normalized.length >= 2 && settledQuery.length === 0,
  };
}

/** Transcript history for a session, infinite upward by `before` = oldest seq.
 *
 * `includeTools` opts into the tool call/result rows (see `getHistory`) — off by default, so the
 * chat, fork picker and turn watcher keep the exact stream they always read. A tools page can
 * return MORE rows than it asked for (one assistant carrier expands into a row per call it made),
 * which only ever keeps the length check below paging. */
function historyQueryOptions(baseUrl: string | null, sessionId: string | null, includeTools: boolean) {
  // A tools page is a different size class from a plain one, because it must survive the Anywhere
  // relay's inline-body budget (see historyPaging.ts). Both the request and the last-page test
  // below read the SAME value: comparing a 15-row page against 60 would read as "short page, stop
  // paging" and kill scrollback after the first page.
  const pageSize = historyPageSize(includeTools);
  return {
    queryKey: keys(baseUrl).history(sessionId ?? "", includeTools),
    queryFn: ({ pageParam }: { pageParam: unknown }) =>
      getHistory(baseUrl as string, {
        session: sessionId as string,
        limit: pageSize,
        before: pageParam as number | undefined,
        include_tools: includeTools || undefined,
      }),
    initialPageParam: undefined as number | undefined,
    getNextPageParam: (lastPage: HistoryRow[]) =>
      lastPage.length < pageSize ? undefined : lastPage[lastPage.length - 1]?.seq,
  };
}

export function useHistory(sessionId: string | null, options: { includeTools?: boolean } = {}) {
  const { baseUrl } = useAuth();
  return useInfiniteQuery<HistoryRow[]>({
    ...historyQueryOptions(baseUrl, sessionId, options.includeTools ?? false),
    enabled: baseUrl != null && sessionId != null,
  });
}

/** Starts the session screen's first history page at press-in, before navigation has finished. */
export function usePrefetchSessionHistory(): (sessionId: string) => Promise<void> {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useCallback((sessionId: string) => {
    if (baseUrl == null) return Promise.resolve();
    return queryClient.prefetchInfiniteQuery({
      ...historyQueryOptions(baseUrl, sessionId, true),
      staleTime: 10_000,
    }).catch(() => undefined);
  }, [baseUrl, queryClient]);
}

/** Least time between two live history refreshes of one session. */
const LIVE_HISTORY_MIN_INTERVAL_MS = 4_000;

/** Keep the newest history page current while a turn runs.
 *
 * History was only refetched when `busy` went false, so a turn that ran for hours showed the
 * timeline as it was when the screen opened, plus the few rows the snapshot carries. Whenever
 * `signal` changes during a turn (the caller derives it from the snapshot's newest rows), this
 * fetches just the newest page — at most once per `LIVE_HISTORY_MIN_INTERVAL_MS`, trailing — and
 * folds it into the loaded pages instead of refetching every page the user scrolled through. */
export function useLiveHistoryRefresh(
  sessionId: string | null,
  busy: boolean,
  signal: string,
  includeTools: boolean,
): void {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  const lastRun = useRef(0);
  useEffect(() => {
    if (!busy || baseUrl == null || sessionId == null) return;
    let cancelled = false;
    const wait = Math.max(0, LIVE_HISTORY_MIN_INTERVAL_MS - (Date.now() - lastRun.current));
    const timer = setTimeout(() => {
      lastRun.current = Date.now();
      const key = keys(baseUrl).history(sessionId, includeTools);
      const page = (before?: number) =>
        getHistory(baseUrl, {
          session: sessionId,
          limit: historyPageSize(includeTools),
          before,
          include_tools: includeTools || undefined,
        });
      page()
        .then((first) => {
          const loaded = queryClient.getQueryData<InfiniteData<HistoryRow[], unknown>>(key);
          return fillHistoryGap(first, loaded?.pages[0]?.[0]?.seq, page);
        })
        .then((fresh) => {
          if (cancelled) return;
          queryClient.setQueryData<InfiniteData<HistoryRow[], unknown>>(key, (data) => mergeNewestHistoryPage(data, fresh));
        })
        // A missed refresh is recovered by the next change or by the turn-end refetch.
        .catch(() => {});
    }, wait);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [busy, baseUrl, sessionId, signal, includeTools, queryClient]);
}

export function useSessionTree() { const { baseUrl } = useAuth(); return useQuery<SessionTreeRow[]>({ queryKey: keys(baseUrl).sessionTree, queryFn: () => getSessionTree(baseUrl as string), enabled: baseUrl != null }); }
export function useSkills(session?: string | null) { const { baseUrl } = useAuth(); return useQuery<SkillRow[]>({ queryKey: [...keys(baseUrl).skills, session ?? null], queryFn: () => getSkills(baseUrl as string, session), enabled: baseUrl != null }); }
export function useWorkflows(sessionId?: string) { const { baseUrl } = useAuth(); return useQuery<WorkflowRow[]>({ queryKey: keys(baseUrl).workflows(sessionId), queryFn: () => getWorkflows(baseUrl as string, sessionId), enabled: baseUrl != null }); }
export function useHooks() { const { baseUrl } = useAuth(); return useQuery<HookRow[]>({ queryKey: keys(baseUrl).hooks, queryFn: () => getHooks(baseUrl as string), enabled: baseUrl != null }); }
export function useCrews() { const { baseUrl } = useAuth(); return useQuery<Crew[]>({ queryKey: keys(baseUrl).crews, queryFn: () => getCrews(baseUrl as string), enabled: baseUrl != null }); }
export function useSaveCrew() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CrewBody) => putCrew(baseUrl as string, body),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).crews }),
  });
}
export function useDeleteCrew() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (name: string) => deleteCrew(baseUrl as string, name),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).crews }),
  });
}
export function useModels() {
  const { baseUrl } = useAuth();
  const isFocused = useIsFocused();
  return useQuery<ModelsResponse>({
    queryKey: keys(baseUrl).models,
    queryFn: () => getModels(baseUrl as string),
    enabled: baseUrl != null,
    // The catalog changes whenever the host discovers a new model (a bridge alias appearing, a
    // key added) — refetch on mount/focus/reconnect so a persisted snapshot is never the last
    // word. `staleTime` only keeps a burst of screens from all fetching at once.
    staleTime: 30_000,
    refetchOnMount: true,
    refetchOnReconnect: true,
    refetchOnWindowFocus: isFocused,
  });
}

/** Per-model report card. Older hosts answer an error, which the Models page treats as "no data". */
export function useModelReport(days: number) {
  const { baseUrl } = useAuth();
  const isFocused = useIsFocused();
  return useQuery<ModelReportResponse>({
    queryKey: keys(baseUrl).modelReport(days),
    queryFn: () => getModelReport(baseUrl as string, days),
    enabled: baseUrl != null,
    staleTime: 60_000,
    retry: false,
    refetchOnWindowFocus: isFocused,
  });
}

/** How one session's recent turns ended (the "Turn endings" sheet). Only fetched while it is open. */
export function useSessionTurns(sessionId: string, enabled: boolean) {
  const { baseUrl } = useAuth();
  return useQuery<SessionTurnsResponse>({
    queryKey: keys(baseUrl).sessionTurns(sessionId),
    queryFn: () => getSessionTurns(baseUrl as string, sessionId),
    enabled: baseUrl != null && enabled,
    staleTime: 0,
    retry: false,
  });
}

/** Turn endings across the host's sessions over the last `days` days. */
export function useTurnsSummary(days: number, enabled: boolean) {
  const { baseUrl } = useAuth();
  return useQuery<TurnsSummaryResponse>({
    queryKey: keys(baseUrl).turnsSummary(days),
    queryFn: () => getTurnsSummary(baseUrl as string, days),
    enabled: baseUrl != null && enabled,
    staleTime: 0,
    retry: false,
  });
}

/** Persist a favourite/hide toggle to the host config, then refetch the catalog so every surface
 * reading `/api/models` sees the same state. */
export function useUpdateModel() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: UpdateModelRequest) => updateModel(baseUrl as string, body),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).models }),
  });
}

/** Force the daemon to rediscover, then seed the cache with what it found. Pull-to-refresh on a
 * model list should ask the host what it can reach NOW, not re-read its 15-minute cache. */
export function useRefreshModels() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation<ModelsResponse, Error, void>({
    mutationFn: () => getModels(baseUrl as string, true),
    onSuccess: (data) => queryClient.setQueryData(keys(baseUrl).models, data),
  });
}
export function useProviders() {
  const { baseUrl } = useAuth();
  const isFocused = useIsFocused();
  return useQuery<ProvidersResponse>({
    queryKey: keys(baseUrl).providers,
    queryFn: () => getProviders(baseUrl as string),
    enabled: baseUrl != null && supportsDirectDaemonEndpoints(baseUrl),
    refetchOnWindowFocus: isFocused,
  });
}
export function usePlans() { const { baseUrl } = useAuth(); const isFocused = useIsFocused(); return useQuery<PlanRow[]>({ queryKey: keys(baseUrl).plans, queryFn: () => getPlans(baseUrl as string), enabled: baseUrl != null, refetchInterval: isFocused ? 30000 : false }); }

function seedProviders(
  queryClient: ReturnType<typeof useQueryClient>,
  baseUrl: string | null,
  data: ProvidersResponse,
) {
  queryClient.setQueryData(keys(baseUrl).providers, data);
  void queryClient.invalidateQueries({ queryKey: keys(baseUrl).models });
}

export function useStoreProviderKey() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: StoreProviderKeyRequest) => storeProviderKey(baseUrl as string, body),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useRemoveProviderKeys() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (provider: string) => removeProviderKeys(baseUrl as string, provider),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useRemoveProviderKey() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: { provider: string; suffix: string }) =>
      removeProviderKey(baseUrl as string, body.provider, body.suffix),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useSetProviderEnabled() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: SetProviderEnabledRequest) => setProviderEnabled(baseUrl as string, body),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useSwitchOAuthAccount() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: OAuthAccountRequest) => switchOAuthAccount(baseUrl as string, body),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useRemoveOAuthAccount() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: OAuthAccountRequest) => removeOAuthAccount(baseUrl as string, body),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useSaveCustomProvider() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CustomProviderRequest) => saveCustomProvider(baseUrl as string, body),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useRemoveCustomProvider() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (namespace: string) => removeCustomProvider(baseUrl as string, namespace),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useSaveAzureProvider() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: AzureProviderRequest) => saveAzureProvider(baseUrl as string, body),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useRemoveAzureProvider() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: () => removeAzureProvider(baseUrl as string),
    onSuccess: (data) => seedProviders(queryClient, baseUrl, data),
  });
}

export function useCreateMcpServer() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CreateMcpServerRequest) => createMcpServer(baseUrl as string, body),
    onSuccess: (data) => queryClient.setQueryData(keys(baseUrl).mcp, data),
  });
}

export function useMcp() {
  const { baseUrl } = useAuth();
  return useQuery<McpResponse>({
    queryKey: keys(baseUrl).mcp,
    queryFn: () => getMcp(baseUrl as string),
    enabled: baseUrl != null,
  });
}

/** Enable/disable a configured MCP server. The daemon returns the full refreshed list, so the
 * cache is seeded from the response rather than re-fetched. */
export function useUpdateMcpServer() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: UpdateMcpServerRequest) => updateMcpServer(baseUrl as string, body),
    onSuccess: (data) => queryClient.setQueryData(keys(baseUrl).mcp, data),
  });
}

// ---------------------------------------------------------------------------
// Git review dock
// ---------------------------------------------------------------------------

export function useGitBranches(sessionId: string | null) {
  const { baseUrl } = useAuth();
  return useQuery<GitBranchesResponse>({
    queryKey: keys(baseUrl).gitBranches(sessionId ?? ""),
    queryFn: () => getGitBranches(baseUrl as string, sessionId as string),
    enabled: baseUrl != null && sessionId != null,
    refetchOnWindowFocus: true,
  });
}

function useBranchMutation<TBody extends { session: string }>(
  run: (baseUrl: string, body: TBody) => Promise<GitBranchActionResponse>,
) {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation<GitBranchActionResponse, Error, TBody>({
    mutationFn: (body) => run(baseUrl as string, body),
    onSuccess: (_data, body) => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).gitBranches(body.session) });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).gitStatus(body.session) });
      queryClient.invalidateQueries({ queryKey: ["git", "diff", baseUrl, body.session] });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionDiff(body.session) });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
    },
  });
}

export function useSwitchGitBranch() {
  return useBranchMutation<GitSwitchRequest>(switchGitBranch);
}

export function useCreateGitBranch() {
  return useBranchMutation<GitCreateBranchRequest>(createGitBranch);
}

/** The session's working-tree status. Refetched on focus because the agent edits files between
 * renders — there is no push channel for the index. */
export function useGitStatus(sessionId: string | null) {
  const { baseUrl } = useAuth();
  return useQuery<GitStatusResponse>({
    queryKey: keys(baseUrl).gitStatus(sessionId ?? ""),
    queryFn: () => getGitStatus(baseUrl as string, sessionId as string),
    enabled: baseUrl != null && sessionId != null,
    refetchOnWindowFocus: true,
  });
}

/** Warm the Review and Files tabs' first fetch shortly after a session opens, so their first
 * visit paints from cache instead of waiting on the daemon (their segments are prewarmed hidden,
 * and hidden screens run no effects). Skipped on native, which mounts one route at a time. */
export function usePrefetchSessionPanels(sessionId: string | null, enabled: boolean): void {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  useEffect(() => {
    if (!enabled || baseUrl == null || sessionId == null) return;
    const timer = setTimeout(() => {
      void queryClient.prefetchQuery({
        queryKey: keys(baseUrl).gitStatus(sessionId),
        queryFn: () => getGitStatus(baseUrl, sessionId),
      }).catch(() => undefined);
      void queryClient.prefetchQuery({
        queryKey: keys(baseUrl).workspaceEntries(sessionId, ""),
        queryFn: () => getWorkspaceEntries(baseUrl, sessionId, ""),
      }).catch(() => undefined);
    }, 400);
    return () => clearTimeout(timer);
  }, [enabled, baseUrl, sessionId, queryClient]);
}

export interface GitDiffView {
  /** Context lines around each change; 0 = the daemon's default. */
  context?: number;
  ignoreWhitespace?: boolean;
  /** False defers the request (a collapsed card fetches nothing). */
  enabled?: boolean;
}

export function useGitDiff(
  sessionId: string | null,
  path: string | null,
  staged = false,
  view: GitDiffView = {},
) {
  const { baseUrl } = useAuth();
  const { context = 0, ignoreWhitespace = false, enabled = true } = view;
  return useQuery<GitDiffResponse>({
    queryKey: keys(baseUrl).gitDiff(sessionId ?? "", path ?? "", staged, context, ignoreWhitespace),
    queryFn: () =>
      getGitDiff(baseUrl as string, {
        session: sessionId as string,
        path: path as string,
        staged,
        context: context > 0 ? context : undefined,
        ignoreWhitespace,
      }),
    enabled: enabled && baseUrl != null && sessionId != null && path != null && path !== "",
    placeholderData: keepPreviousData,
  });
}

/** Staging changes the index AND every open diff view of the affected files, so both are
 * invalidated for the session. */
function useIndexMutation<T>(run: (baseUrl: string, body: GitPathsRequest) => Promise<T>) {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: GitPathsRequest) => run(baseUrl as string, body),
    onSuccess: (_data, body) => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).gitStatus(body.session) });
      queryClient.invalidateQueries({ queryKey: ["git", "diff", baseUrl, body.session] });
    },
  });
}

export function useStagePaths() {
  return useIndexMutation(stagePaths);
}

export function useUnstagePaths() {
  return useIndexMutation(unstagePaths);
}

export function useCommitStaged() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation<GitCommitResponse, Error, GitCommitRequest>({
    mutationFn: (body: GitCommitRequest) => commitStaged(baseUrl as string, body),
    onSuccess: (_data, body) => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).gitStatus(body.session) });
      queryClient.invalidateQueries({ queryKey: ["git", "diff", baseUrl, body.session] });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionDiff(body.session) });
    },
  });
}

/** Every child agent of a session, any turn. A host without the route answers an error, which the
 * callers treat as "no index" and fall back to the live batch. `signal` changes whenever the live
 * batch does, so a finished child shows up without waiting for a poll. */
export function useSessionAgents(sessionId: string | null, signal: string) {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  const query = useQuery<AgentIndexRow[]>({
    queryKey: keys(baseUrl).sessionAgents(sessionId ?? ""),
    queryFn: () => getSessionAgents(baseUrl as string, sessionId as string),
    enabled: baseUrl != null && sessionId != null,
    retry: false,
    staleTime: 15_000,
  });
  useEffect(() => {
    if (baseUrl == null || sessionId == null) return;
    void queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionAgents(sessionId) });
  }, [signal, baseUrl, sessionId, queryClient]);
  return query;
}

/** One session's spend per model and subagent. `signal` changes whenever the session's cost does,
 * so the dock follows a turn without polling. */
export function useSessionSpend(sessionId: string | null, signal: string) {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  const query = useQuery<SessionSpend>({
    queryKey: keys(baseUrl).sessionSpend(sessionId ?? ""),
    queryFn: () => getSessionSpend(baseUrl as string, sessionId as string),
    enabled: baseUrl != null && sessionId != null,
    retry: false,
    staleTime: 10_000,
  });
  useEffect(() => {
    if (baseUrl == null || sessionId == null) return;
    void queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionSpend(sessionId) });
  }, [signal, baseUrl, sessionId, queryClient]);
  return query;
}

/** A fork's whole diff against its base — powers the "Diff" action on session-tree rows. Only
 * enabled explicitly, since it 400s for a session that has no worktree. */
export function useSessionDiff(sessionId: string | null, enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery<SessionDiffResponse>({
    queryKey: keys(baseUrl).sessionDiff(sessionId ?? ""),
    queryFn: () => getSessionDiff(baseUrl as string, sessionId as string),
    enabled: enabled && baseUrl != null && sessionId != null,
  });
}

// ---------------------------------------------------------------------------
// Workspace inspector/editor
// ---------------------------------------------------------------------------

export function useWorkspaceEntries(sessionId: string | null, path = "") {
  const { baseUrl } = useAuth();
  return useQuery<WorkspaceEntriesResponse>({
    queryKey: keys(baseUrl).workspaceEntries(sessionId ?? "", path),
    queryFn: () => getWorkspaceEntries(baseUrl as string, sessionId as string, path),
    enabled: baseUrl != null && sessionId != null,
    refetchOnWindowFocus: true,
  });
}

export function useWorkspaceFile(sessionId: string | null, path: string | null) {
  const { baseUrl } = useAuth();
  return useQuery<WorkspaceFileResponse>({
    queryKey: keys(baseUrl).workspaceFile(sessionId ?? "", path ?? ""),
    queryFn: () => getWorkspaceFile(baseUrl as string, sessionId as string, path as string),
    enabled: baseUrl != null && sessionId != null && path != null && path !== "",
    refetchOnWindowFocus: false,
  });
}

export function useWorkspaceSearch(
  sessionId: string | null,
  query: string,
  mode: WorkspaceSearchMode = "files",
  limit = 50,
) {
  const { baseUrl } = useAuth();
  const normalized = query.trim();
  return useQuery<WorkspaceSearchResponse>({
    queryKey: keys(baseUrl).workspaceSearch(sessionId ?? "", normalized, mode, limit),
    queryFn: () =>
      searchWorkspace(baseUrl as string, {
        session: sessionId as string,
        q: normalized,
        mode,
        limit,
      }),
    enabled: baseUrl != null && sessionId != null && normalized.length > 0,
    staleTime: 15_000,
  });
}

export function useWriteWorkspaceFile() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation<WorkspaceFileResponse, Error, WorkspaceWriteRequest>({
    mutationFn: (body) => writeWorkspaceFile(baseUrl as string, body),
    onSuccess: (data, body) => {
      queryClient.setQueryData(keys(baseUrl).workspaceFile(body.session, body.path), data);
      queryClient.invalidateQueries({
        queryKey: keys(baseUrl).workspaceEntries(body.session, ""),
      });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).gitStatus(body.session) });
      queryClient.invalidateQueries({ queryKey: ["git", "diff", baseUrl, body.session] });
      queryClient.invalidateQueries({ queryKey: ["ide", "changes", baseUrl] });
    },
  });
}

// ---------------------------------------------------------------------------
// Schedules
// ---------------------------------------------------------------------------

/** Polls while a tick is running so its row flips to ok / failed without a manual refresh. */
export function useSchedules() {
  const { baseUrl } = useAuth();
  return useQuery<ScheduleRow[]>({
    queryKey: keys(baseUrl).schedules,
    queryFn: () => getSchedules(baseUrl as string),
    enabled: baseUrl != null,
    refetchInterval: (query) =>
      query.state.data?.some((row) => row.latest_run?.status === "running") ? 3_000 : 30_000,
  });
}

export function useScheduleRuns(scheduleId?: string, enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery<ScheduleRun[]>({
    queryKey: [...keys(baseUrl).scheduleRuns, scheduleId ?? "all"],
    queryFn: () => getScheduleRuns(baseUrl as string, scheduleId, 100),
    enabled: baseUrl != null && enabled,
    refetchInterval: 10_000,
  });
}

export function useMarkScheduleRunRead() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string | null) => markScheduleRunRead(baseUrl as string, id),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).scheduleRuns }),
  });
}

export function useUpdateSchedule() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: CreateScheduleRequest }) =>
      updateSchedule(baseUrl as string, id, body),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).schedules }),
  });
}

export function useRunScheduleNow() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => runScheduleNow(baseUrl as string, id),
    onSuccess: () => {
      // The tick writes its `running` row a moment after it starts.
      for (const delay of [800, 2_500]) {
        setTimeout(() => {
          void queryClient.invalidateQueries({ queryKey: keys(baseUrl).schedules });
          void queryClient.invalidateQueries({ queryKey: keys(baseUrl).scheduleRuns });
        }, delay);
      }
    },
  });
}

export function useCreateSchedule() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CreateScheduleRequest) => createSchedule(baseUrl as string, body),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).schedules }),
  });
}

/** Pause/resume/delete all install or uninstall a real OS timer server-side, so the list is
 * refetched rather than patched optimistically. */
function useScheduleMutation<T>(run: (baseUrl: string, id: string) => Promise<T>) {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => run(baseUrl as string, id),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys(baseUrl).schedules }),
  });
}

export function usePauseSchedule() {
  return useScheduleMutation(pauseSchedule);
}

export function useResumeSchedule() {
  return useScheduleMutation(resumeSchedule);
}

export function useDeleteSchedule() {
  return useScheduleMutation(deleteSchedule);
}

// ---------------------------------------------------------------------------
// What's New
// ---------------------------------------------------------------------------

/** The changelog is compiled into the daemon binary — it only changes when the daemon is
 * upgraded, so it never goes stale within a session. */
export function useChangelog(limit?: number) {
  const { baseUrl } = useAuth();
  return useQuery<ChangelogRelease[]>({
    queryKey: keys(baseUrl).changelog(limit),
    queryFn: () => getChangelog(baseUrl as string, limit),
    enabled: baseUrl != null,
    staleTime: Infinity,
  });
}

export function useConfig() {
  const { baseUrl } = useAuth();
  return useQuery<ConfigResponse>({
    queryKey: keys(baseUrl).config,
    queryFn: () => getConfig(baseUrl as string),
    enabled: baseUrl != null,
  });
}

export function useUpdateConfig() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: UpdateConfigRequest) => updateConfig(baseUrl as string, body),
    onSuccess: (data) => {
      queryClient.setQueryData(keys(baseUrl).config, data);
    },
  });
}

export function useUsage(sessionId?: string | null) {
  const { baseUrl } = useAuth();
  const isFocused = useIsFocused();
  const { usageRefreshMinutes } = useDesktopShellPrefs();
  return useQuery<UsageResponse>({
    queryKey: ["usage", baseUrl, sessionId ?? null],
    queryFn: () => getUsage(baseUrl as string, sessionId ?? undefined),
    enabled: baseUrl != null,
    refetchInterval: isFocused ? usageRefetchInterval(sessionId, usageRefreshMinutes) : false,
    refetchOnWindowFocus: true,
  });
}

export function useSessionWeeklyDelta(sessionId: string | null) {
  const usage = useUsage(sessionId).data;
  const providers = usage?.session?.providers ?? [];
  const provider = providers
    .filter((item) => item.kind === "bridge" || item.kind === "oauth")
    .sort((a, b) => b.outputTokens - a.outputTokens)[0];
  const current = provider
    ? usage?.quota.find((item) => item.provider === provider.provider && item.windowKind === "weekly" && item.fraction != null)?.fraction
    : undefined;
  const key = provider && sessionId ? `${sessionId}:${provider.provider}` : null;
  useEffect(() => {
    if (key && current != null && !baselines.has(key)) baselines.set(key, current);
  }, [key, current]);
  if (!provider || current == null || !key) return { mode: "usd" as const };
  const baseline = baselines.get(key) ?? current;
  return { mode: "subscription" as const, provider: provider.provider, deltaPct: Math.max(0, current - baseline) * 100, weeklyFraction: current };
}
export function useForkSession() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: ForkSessionRequest }) => forkSession(baseUrl as string, id, body),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionTree });
    },
  });
}

export function useCreateSession() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CreateSessionRequest) =>
      createSession(baseUrl as string, body),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
    },
  });
}

export function useArchiveSession() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => archiveSession(baseUrl as string, id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).pastSessions });
    },
  });
}

function useSessionListMutation<V>(fn: (baseUrl: string, vars: V) => Promise<unknown>) {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (vars: V) => fn(baseUrl as string, vars),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).pastSessions });
    },
  });
}

export function useStarSession() {
  return useSessionListMutation((baseUrl, { id, starred }: { id: string; starred: boolean }) => starSession(baseUrl, id, starred));
}

export function useMarkSessionDone() {
  return useSessionListMutation((baseUrl, { id, done }: { id: string; done: boolean }) => markSessionDone(baseUrl, id, done));
}

export function useRestoreSession() {
  return useSessionListMutation((baseUrl, id: string) => restoreSession(baseUrl, id));
}

export function useRenameSession() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ id, title }: { id: string; title: string }) =>
      renameSession(baseUrl as string, id, title),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).pastSessions });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionSearch() });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionTree });
    },
  });
}

export function useDeleteSession() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => deleteSession(baseUrl as string, id),
    onSuccess: (_response, id) => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).pastSessions });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionSearch() });
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessionTree });
      queryClient.removeQueries({ queryKey: keys(baseUrl).history(id) });
    },
  });
}

export function useMergeSession() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => mergeSession(baseUrl as string, id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
    },
  });
}

export function useDiscardSession() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => discardSession(baseUrl as string, id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).sessions });
    },
  });
}

export function useAnswer() {
  const { baseUrl } = useAuth();
  return useMutation({
    mutationFn: (body: { session: string; seq: number; allow: boolean }) =>
      apiAnswer(baseUrl as string, body),
  });
}

export function useUpload() {
  const { baseUrl } = useAuth();
  return useMutation({
    mutationFn: ({ sessionId, form }: { sessionId: string; form: FormData }) =>
      uploadFile(baseUrl as string, sessionId, form),
  });
}

export function useTranscribe() {
  const { baseUrl } = useAuth();
  return useMutation({
    mutationFn: ({ form, language }: { form: FormData; language?: string }) =>
      transcribeAudio(baseUrl as string, form, language),
  });
}

/**
 * Fires the history-invalidation rule from ARCHITECTURE.md §4.1.4: on a turn's `busy`
 * true→false edge, invalidate that session's `useHistory` query so the finalized turn
 * appears from the store instead of the (now-stale) streaming/transcript fields. Returns
 * `true` on the render where the edge was detected, so the session shell can also react
 * (e.g. haptic/toast) without wiring its own busy-tracking ref.
 *
 * Same effect also drives this session's Live Activity (iOS-only, no-ops elsewhere): starts
 * one on the idle->busy edge, updates it on every subsequent snapshot change while a turn is
 * running, and ends it on the busy->idle edge — reusing this hook's existing busy-edge
 * detection rather than tracking it a second time elsewhere.
 */
export function useTurnCompleted(snapshot: Snapshot | null): boolean {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  const prevBusyRef = useRef<boolean | undefined>(undefined);
  const activityIdRef = useRef<string | null>(null);
  const activitySessionIdRef = useRef<string | null>(null);
  const activeRef = useRef(false);
  const [completed, setCompleted] = useState(false);

  useEffect(
    () => () => {
      const id = activityIdRef.current;
      const activeSessionId = activitySessionIdRef.current;
      activityIdRef.current = null;
      activitySessionIdRef.current = null;
      activeRef.current = false;
      if (id) endLiveActivity(id).catch(() => {});
      if (activeSessionId && baseUrl) {
        unsubscribePush(baseUrl, { session_id: activeSessionId, push_token: "" }).catch(() => {});
      }
    },
    [baseUrl],
  );

  const busy = snapshot?.busy ?? false;
  const waiting = snapshot != null && (snapshot.permission_prompt != null || snapshot.question != null);
  const sessionId = snapshot?.session_id ?? null;
  const title = snapshot?.title ?? "";
  const costUsd = snapshot?.cost_usd ?? 0;
  const contextTokens = snapshot?.context_tokens ?? 0;
  const contextLimit = snapshot?.context_limit ?? 0;
  const question = snapshot?.permission_prompt ?? snapshot?.question ?? null;
  const promptSeq = snapshot?.prompt_seq ?? null;
  const tasksTotal = snapshot?.tasks.length ?? 0;
  const tasksDone = snapshot?.tasks.filter((t) => t.status === "done").length ?? 0;
  const agentLabel = snapshot ? formatCwd(snapshot.cwd) : "";

  // Unix seconds of the last busy/waiting edge — the Live Activity's elapsed timer restarts
  // whenever the session flips between forging and needs-you (or starts a turn). Updated only
  // inside the effect below (never during render).
  const stateSinceRef = useRef<number | null>(null);
  const prevPhaseRef = useRef<string | null>(null);

  useEffect(() => {
    const subscription = addLiveActivityPushTokenListener(({ sessionId: tokenSessionId, pushToken }) => {
      if (!baseUrl || tokenSessionId !== activitySessionIdRef.current) return;
      subscribePush(baseUrl, {
        session_id: tokenSessionId,
        push_token: pushToken,
        environment: __DEV__ ? "sandbox" : "production",
      }).catch(() => {});
    });
    return () => subscription.remove();
  }, [baseUrl]);

  // Detect the busy true->false edge in an effect (never read the ref during render).
  useEffect(() => {
    const wasBusy = prevBusyRef.current;
    const didComplete = wasBusy === true && !busy;
    const didBegin = busy && (!activeRef.current || activitySessionIdRef.current !== sessionId);
    prevBusyRef.current = busy;

    const phase = busy ? (waiting ? "waiting" : "busy") : "idle";
    if (prevPhaseRef.current !== phase) {
      prevPhaseRef.current = phase;
      stateSinceRef.current = Math.floor(Date.now() / 1000);
    }
    const liveActivityState = (): LiveActivityState => ({
      busy,
      waiting,
      costUsd,
      contextTokens,
      contextLimit,
      question,
      promptSeq,
      tasksDone,
      tasksTotal,
      stateSinceEpoch: stateSinceRef.current,
    });
    setCompleted(didComplete);
    if (didComplete && sessionId) {
      queryClient.invalidateQueries({ queryKey: keys(baseUrl).history(sessionId) });
    }

    if (!sessionId) return;
    if (didBegin) {
      activeRef.current = true;
      activitySessionIdRef.current = sessionId;
      startLiveActivity({ sessionId, title, baseUrl: baseUrl ?? "", agentLabel }, liveActivityState())
        .then(({ activityId }) => {
          if (!activeRef.current || activitySessionIdRef.current !== sessionId) {
            if (activityId) endLiveActivity(activityId).catch(() => {});
            return;
          }
          activityIdRef.current = activityId;
          if (activityId) {
            updateLiveActivity(activityId, liveActivityState()).catch(() => {});
          }
        })
        .catch((error) => {
          console.warn("Failed to start Live Activity", error);
          activeRef.current = false;
          activitySessionIdRef.current = null;
        });
    } else if (didComplete) {
      const id = activityIdRef.current;
      const activeSessionId = activitySessionIdRef.current;
      activityIdRef.current = null;
      activitySessionIdRef.current = null;
      activeRef.current = false;
      if (id) endLiveActivity(id).catch(() => {});
      if (activeSessionId && baseUrl) {
        unsubscribePush(baseUrl, { session_id: activeSessionId, push_token: "" }).catch(() => {});
      }
    } else if (activityIdRef.current) {
      updateLiveActivity(activityIdRef.current, liveActivityState()).catch(() => {});
    }
  }, [busy, waiting, sessionId, title, costUsd, contextTokens, contextLimit, question, promptSeq, tasksDone, tasksTotal, agentLabel, baseUrl, queryClient]);

  return completed;
}

// ---------------------------------------------------------------------------
// IDE mode routes (blame, background jobs, project changes, hunk actions)
// ---------------------------------------------------------------------------

export const ideKeys = (baseUrl: string | null) => ({
  blame: (sessionId: string, path: string) => ["ide", "blame", baseUrl, sessionId, path] as const,
  jobs: (sessionId: string) => ["ide", "jobs", baseUrl, sessionId] as const,
  jobTail: (sessionId: string, job: number, lines: number) =>
    ["ide", "jobs", baseUrl, sessionId, "tail", job, lines] as const,
  projectChanges: (cwd: string) => ["ide", "changes", baseUrl, cwd] as const,
});

/** Which turn wrote each line of `path`. Heavy panels call this on first open only. */
export function useBlame(sessionId: string | null, path: string | null, enabled = true) {
  const { baseUrl } = useAuth();
  return useQuery<BlameResponse>({
    queryKey: ideKeys(baseUrl).blame(sessionId ?? "", path ?? ""),
    queryFn: () => getBlame(baseUrl as string, sessionId as string, path as string),
    enabled: enabled && baseUrl != null && sessionId != null && path != null && path !== "",
    staleTime: 15_000,
    retry: false,
  });
}

export function useSessionJobs(sessionId: string | null, enabled = true, pollMs: number | false = 2_000) {
  const { baseUrl } = useAuth();
  return useQuery<SessionJobsResponse>({
    queryKey: ideKeys(baseUrl).jobs(sessionId ?? ""),
    queryFn: () => getSessionJobs(baseUrl as string, sessionId as string),
    enabled: enabled && baseUrl != null && sessionId != null,
    refetchInterval: enabled ? pollMs : false,
    retry: false,
  });
}

/** Ranked word search over one session's whole history; waits for a settled query of 2+ chars. */
export function useHistorySearch(sessionId: string | null, query: string, enabled = true) {
  const { baseUrl } = useAuth();
  const normalized = query.trim();
  const [settled, setSettled] = useState(normalized);
  useEffect(() => {
    const timer = setTimeout(() => setSettled(normalized), 200);
    return () => clearTimeout(timer);
  }, [normalized]);
  return useQuery<HistorySearchResponse>({
    queryKey: ["history-search", baseUrl, sessionId ?? "", settled],
    queryFn: () => searchSessionHistory(baseUrl as string, sessionId as string, settled),
    enabled: enabled && baseUrl != null && sessionId != null && settled.length >= 2,
    staleTime: 15_000,
    retry: false,
  });
}

export function useJobTail(
  sessionId: string | null,
  job: number | null,
  enabled = true,
  lines = 200,
  pollMs: number | false = 2_000,
) {
  const { baseUrl } = useAuth();
  return useQuery<JobTailResponse>({
    queryKey: ideKeys(baseUrl).jobTail(sessionId ?? "", job ?? -1, lines),
    queryFn: () => getJobTail(baseUrl as string, sessionId as string, job as number, lines),
    enabled: enabled && baseUrl != null && sessionId != null && job != null,
    refetchInterval: enabled ? pollMs : false,
    retry: false,
  });
}

/** Every live session on a project with its changed files, in one call. */
export function useProjectChanges(cwd: string | null, enabled = true, pollMs: number | false = 5_000) {
  const { baseUrl } = useAuth();
  return useQuery<ProjectChangesResponse>({
    queryKey: ideKeys(baseUrl).projectChanges(cwd ?? ""),
    queryFn: () => getProjectChanges(baseUrl as string, cwd as string),
    enabled: enabled && baseUrl != null && cwd != null && cwd !== "",
    refetchInterval: enabled ? pollMs : false,
    placeholderData: keepPreviousData,
  });
}

/** Stage, unstage or revert one hunk. Settles by refreshing everything a hunk can move, including
 * after a stale-patch 409 (the refetch is what the client needs next). */
export function useGitHunk() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation<GitHunkResponse, Error, GitHunkRequest>({
    mutationFn: (body) => applyGitHunk(baseUrl as string, body),
    onSettled: (_data, _error, body) => {
      for (const key of [
        ["git", "status", baseUrl, body.session],
        ["git", "diff", baseUrl, body.session],
        ["sessions", "diff", baseUrl, body.session],
        ["workspace", "file", baseUrl, body.session],
        ["ide", "changes", baseUrl],
      ]) {
        void queryClient.invalidateQueries({ queryKey: key });
      }
    },
  });
}
