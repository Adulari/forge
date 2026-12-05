// The a / x keys act without going through a hunk's buttons, so the rules that hide a button must
// be applied to the key too. Pure: DiffView shows whatever string comes back.
import type { GitDiffFile } from "../../lib/api";
import { hunkActionsFor } from "../git/hunkActions";
import type { DiffBucket } from "../git/gitDiffEntries";

export interface HunkKeyContext {
  bucket: DiffBucket;
  file: Pick<GitDiffFile, "binary" | "kind" | "skipped_lines" | "orig_path">;
  readOnly: boolean;
  worktree: boolean;
}

/** Why `action` cannot run on the hunk in view, or null when it can. */
export function hunkKeyBlock(action: "stage" | "revert", { bucket, file, readOnly, worktree }: HunkKeyContext): string | null {
  if (action === "stage") {
    if (worktree) return "This agent works in a worktree, so there is nothing to stage. Press r to mark the file reviewed.";
    if (bucket === "staged") return "Already staged. Use Unstage in the Git tab to take it back.";
  } else if (bucket === "staged") {
    return "Unstage this hunk first. Revert only changes the working tree.";
  }
  if (!hunkActionsFor(bucket, file, readOnly).some((spec) => spec.action === action)) {
    return action === "stage" ? "This hunk cannot be staged from here." : "This hunk cannot be reverted from here.";
  }
  return null;
}
