import { describe, expect, it } from "vitest";

import { hunkKeyBlock } from "./hunkGuard";

const modified = { binary: false, kind: "modified" as const, skipped_lines: 0, orig_path: null };
const base = { file: modified, readOnly: false, worktree: false };

describe("hunkKeyBlock (the a / x keys)", () => {
  it("lets the plain cases through", () => {
    expect(hunkKeyBlock("stage", { ...base, bucket: "unstaged" })).toBeNull();
    expect(hunkKeyBlock("revert", { ...base, bucket: "unstaged" })).toBeNull();
  });
  it("refuses to revert a hunk of an untracked file: the button is hidden, so the key must not work either", () => {
    expect(hunkKeyBlock("revert", { ...base, bucket: "untracked", file: { ...modified, kind: "created" } })).not.toBeNull();
  });
  it("refuses on a relayed (read-only) connection", () => {
    expect(hunkKeyBlock("stage", { ...base, bucket: "unstaged", readOnly: true })).not.toBeNull();
    expect(hunkKeyBlock("revert", { ...base, bucket: "unstaged", readOnly: true })).not.toBeNull();
  });
  it("refuses a cut-short, binary or renamed diff", () => {
    expect(hunkKeyBlock("revert", { ...base, bucket: "unstaged", file: { ...modified, skipped_lines: 4 } })).not.toBeNull();
    expect(hunkKeyBlock("stage", { ...base, bucket: "unstaged", file: { ...modified, binary: true } })).not.toBeNull();
    expect(hunkKeyBlock("revert", { ...base, bucket: "unstaged", file: { ...modified, orig_path: "old.ts" } })).not.toBeNull();
  });
  it("keeps the worktree and staged explanations", () => {
    expect(hunkKeyBlock("stage", { ...base, bucket: "unstaged", worktree: true })).toMatch(/worktree/);
    expect(hunkKeyBlock("stage", { ...base, bucket: "staged" })).toMatch(/staged/i);
    expect(hunkKeyBlock("revert", { ...base, bucket: "staged" })).toMatch(/Unstage/);
  });
});
