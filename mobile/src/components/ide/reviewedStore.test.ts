import { beforeEach, describe, expect, it, vi } from "vitest";

import { isReviewed } from "./changeQueueModel";
import { hydrateReviewedMarks, markFileReviewed, pruneReviewedMarks, readReviewedMarks, resetReviewedForTests, unmarkFileReviewed } from "./reviewedStore";

const storage = vi.hoisted(() => ({
  getItem: vi.fn(async () => null as string | null),
  setItem: vi.fn(async (_key: string, _value: string) => undefined),
}));
vi.mock("@react-native-async-storage/async-storage", () => ({ default: storage }));

const stored = JSON.stringify({ "a\0old.ts": "h-old", "a\0keep.ts": "h-keep" });

beforeEach(() => {
  resetReviewedForTests();
  storage.getItem.mockReset();
  storage.setItem.mockReset();
  storage.getItem.mockResolvedValue(stored);
  storage.setItem.mockResolvedValue(undefined);
});

describe("reviewedStore before hydration", () => {
  it("does not resurrect a mark that was cleared before the stored blob arrived", async () => {
    unmarkFileReviewed("a", "old.ts");
    await hydrateReviewedMarks();
    expect(isReviewed(readReviewedMarks(), "a", "old.ts", "h-old")).toBe(false);
    expect(isReviewed(readReviewedMarks(), "a", "keep.ts", "h-keep")).toBe(true);
  });
  it("applies a prune that ran before hydration to the stored marks", async () => {
    pruneReviewedMarks(new Map([["a", new Map([["keep.ts", "h-new"]])]]));
    await hydrateReviewedMarks();
    expect(isReviewed(readReviewedMarks(), "a", "keep.ts", "h-keep")).toBe(false);
  });
  it("never overwrites the stored blob with a partial one", async () => {
    markFileReviewed("b", "new.ts", "h-new");
    expect(storage.setItem).not.toHaveBeenCalled();
    await hydrateReviewedMarks();
    const [, written] = storage.setItem.mock.calls.at(-1) as [string, string];
    expect(JSON.parse(written)).toMatchObject({ "a\0keep.ts": "h-keep", "b\0new.ts": "h-new" });
  });
});
