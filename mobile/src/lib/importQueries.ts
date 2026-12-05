import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { request } from "./api";
import { useAuth } from "./auth";
import { IMPORT_BATCH, type ImportAgent, type ImportReply, type ImportScan, chunk, mergeReplies } from "./importSessions";

function getImportScan(baseUrl: string): Promise<ImportScan> {
  return request(baseUrl, "/api/import/scan");
}

function postImport(
  baseUrl: string,
  items: { agent: ImportAgent; id: string }[],
  fallbackCwd?: string,
  config: string[] = [],
): Promise<ImportReply> {
  return request(
    baseUrl,
    "/api/import",
    { method: "POST", body: JSON.stringify({ items, config, fallback_cwd: fallbackCwd || undefined }) },
    120_000,
  );
}

/** The settings ride with the first batch; a settings-only import is one request of its own. */
async function importInBatches(
  baseUrl: string,
  items: { agent: ImportAgent; id: string }[],
  fallbackCwd?: string,
  config: string[] = [],
): Promise<ImportReply> {
  const batches = chunk(items, IMPORT_BATCH);
  if (batches.length === 0) batches.push([]);
  const replies: ImportReply[] = [];
  for (const [i, batch] of batches.entries()) {
    replies.push(await postImport(baseUrl, batch, fallbackCwd, i === 0 ? config : []));
  }
  return mergeReplies(replies);
}

export const scanKey = (baseUrl: string | null) => ["import-scan", baseUrl] as const;

/** What can be imported from the host the app is connected to. Always read fresh. */
export function useImportScan() {
  const { baseUrl } = useAuth();
  return useQuery<ImportScan>({
    queryKey: scanKey(baseUrl),
    queryFn: () => getImportScan(baseUrl as string),
    enabled: baseUrl != null,
    staleTime: 0,
    gcTime: 0,
    retry: false,
  });
}

export function useImportSessions() {
  const { baseUrl } = useAuth();
  const queryClient = useQueryClient();
  return useMutation<
    ImportReply,
    Error,
    { items: { agent: ImportAgent; id: string }[]; fallbackCwd?: string; config?: string[] }
  >({
    mutationFn: ({ items, fallbackCwd, config }) => importInBatches(baseUrl as string, items, fallbackCwd, config),
    // After a timeout the host may still have finished: a rescan shows what really came over,
    // and importing is idempotent per conversation, so trying again is safe.
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: ["sessions"] });
      void queryClient.invalidateQueries({ queryKey: scanKey(baseUrl) });
    },
  });
}
