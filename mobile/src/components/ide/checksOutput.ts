// Output per check action lives outside React: a socket feeds it, the open pane subscribes.
import { useSyncExternalStore } from "react";

const outputs = new Map<string, string>();
const listeners = new Set<() => void>();
let version = 0;

export const outputKey = (sessionId: string, actionId: string) => `${sessionId}/${actionId}`;

export function setOutput(key: string, text: string): void {
  outputs.set(key, text);
  version += 1;
  listeners.forEach((listener) => listener());
}

export function getOutput(key: string): string {
  return outputs.get(key) ?? "";
}

/** A new run starts with a clean slate: the previous run's output must not read as this one's. */
export function clearOutput(key: string): void {
  if (!outputs.has(key)) return;
  outputs.delete(key);
  version += 1;
  listeners.forEach((listener) => listener());
}

export function useOutput(key: string | null): string {
  useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => version,
    () => version,
  );
  return key ? getOutput(key) : "";
}

export function resetOutputsForTests(): void {
  outputs.clear();
  version = 0;
}
