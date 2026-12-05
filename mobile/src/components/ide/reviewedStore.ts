// Reviewed marks, persisted per viewer. A mark is `session+path → content hash`; changeQueueModel
// only honours it while the file still has that hash, so an agent editing the file again clears it
// without any bookkeeping here. Pruning on top keeps the blob from growing.
import AsyncStorage from "@react-native-async-storage/async-storage";
import { useSyncExternalStore } from "react";

import { markReviewed, migrateReviewed, pruneReviewed, unmarkReviewed, type ReviewedMarks } from "./changeQueueModel";

const STORAGE_KEY = "forge.ideReviewed.v1";
const MAX_MARKS = 2000;

let marks: ReviewedMarks = {};
let hydrated = false;
let hydration: Promise<void> | null = null;
const listeners = new Set<() => void>();

export function parseReviewed(raw: string | null): ReviewedMarks {
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, string> = {};
    for (const [key, value] of Object.entries(parsed)) {
      if (typeof value === "string" && key.includes("\0")) out[key] = value;
    }
    return out;
  } catch {
    return {};
  }
}

type MarkOp = (marks: ReviewedMarks) => ReviewedMarks;

// What was done before the stored blob arrived. Replayed on top of it once it does, so an unmark
// or prune made early is not undone by the merge and the blob is never overwritten by a partial one.
let earlyOps: MarkOp[] = [];

function persist(next: ReviewedMarks): void {
  const entries = Object.entries(next);
  // Newest marks sit last in insertion order; drop the oldest past the cap.
  const capped = entries.length > MAX_MARKS ? Object.fromEntries(entries.slice(entries.length - MAX_MARKS)) : next;
  void AsyncStorage.setItem(STORAGE_KEY, JSON.stringify(capped)).catch(() => undefined);
}

function apply(op: MarkOp): void {
  if (!hydrated) earlyOps.push(op);
  const next = op(marks);
  if (next === marks) return;
  marks = next;
  for (const listener of listeners) listener();
  if (hydrated) persist(next);
}

function ensureLoaded(): Promise<void> {
  if (hydrated) return Promise.resolve();
  hydration ??= AsyncStorage.getItem(STORAGE_KEY)
    .then((raw) => {
      const ops = earlyOps;
      earlyOps = [];
      hydrated = true;
      marks = ops.reduce((current, op) => op(current), parseReviewed(raw));
      for (const listener of listeners) listener();
      if (ops.length > 0) persist(marks);
    })
    .catch(() => {
      hydrated = true;
      earlyOps = [];
    });
  return hydration;
}

/** Resolves once the stored marks are merged in. */
export const hydrateReviewedMarks = ensureLoaded;

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  void ensureLoaded();
  return () => {
    listeners.delete(listener);
  };
}

const snapshot = () => marks;

export function useReviewedMarks(): ReviewedMarks {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

export function readReviewedMarks(): ReviewedMarks {
  return marks;
}

export function markFileReviewed(sessionId: string, path: string, hash: string): void {
  apply((current) => markReviewed(current, sessionId, path, hash));
}

export function unmarkFileReviewed(sessionId: string, path: string): void {
  apply((current) => unmarkReviewed(current, sessionId, path));
}

export function pruneReviewedMarks(live: ReadonlyMap<string, ReadonlyMap<string, string>>): void {
  apply((current) => pruneReviewed(current, live));
}

export function migrateReviewedMarks(previous: ReadonlyMap<string, ReadonlyMap<string, string>>, next: ReadonlyMap<string, ReadonlyMap<string, string>>): void {
  apply((current) => migrateReviewed(current, previous, next));
}

export function resetReviewedForTests(): void {
  marks = {};
  hydrated = false;
  hydration = null;
  earlyOps = [];
}
