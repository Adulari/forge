import { describe, expect, it } from "vitest";

import { isDuplicateSubmit } from "./submitGuard";

describe("isDuplicateSubmit", () => {
  it("blocks the same prompt sent again within the window", () => {
    expect(isDuplicateSubmit({ prompt: "go", at: 1000 }, "go", 1100)).toBe(true);
  });

  it("allows it after the window or for different text", () => {
    expect(isDuplicateSubmit({ prompt: "go", at: 1000 }, "go", 2000)).toBe(false);
    expect(isDuplicateSubmit({ prompt: "go", at: 1000 }, "stop", 1100)).toBe(false);
    expect(isDuplicateSubmit(null, "go", 1100)).toBe(false);
  });
});
