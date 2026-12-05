import type { ProviderRow } from "./api";

export interface SingleKeyAction {
  /** The masked tail the host matches on, exactly as it printed it (`…abcd`). */
  suffix: string;
  label: string;
}

/**
 * Per-key removal is offered only when it is both useful and unambiguous: with one stored key the
 * "Remove stored keys" action already covers it, and two keys that share a tail cannot be told
 * apart by the host, which refuses to guess.
 */
export function singleKeyActions(provider: Pick<ProviderRow, "stored_key_fingerprints">): SingleKeyAction[] {
  const keys = provider.stored_key_fingerprints;
  if (keys.length < 2) return [];
  return keys
    .filter((suffix) => keys.filter((other) => other === suffix).length === 1)
    .map((suffix) => ({ suffix, label: `Remove ${suffix}` }));
}

export function providerKeyPath(provider: string, suffix: string): string {
  return `/api/providers/${encodeURIComponent(provider)}/keys/${encodeURIComponent(suffix)}`;
}
