import type { HistoryRow } from "./api";

/** Whether a fetched window actually holds `seq` (a host that ignores `around` answers the
 * newest page, which only holds it when it was already loaded). */
export function windowHolds(rows: readonly HistoryRow[], seq: number): boolean {
  if (rows.length === 0) return false;
  return rows[rows.length - 1].seq <= seq && rows[0].seq >= seq;
}

/** A detached window belongs to the session it was fetched for; any other session shows none. */
export function detachedFor<T extends { sessionId: string }>(detached: T | null, sessionId: string): T | null {
  return detached != null && detached.sessionId === sessionId ? detached : null;
}
