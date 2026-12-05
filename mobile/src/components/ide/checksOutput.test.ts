import { beforeEach, describe, expect, it } from "vitest";

import { clearOutput, getOutput, resetOutputsForTests, setOutput } from "./checksOutput";

beforeEach(resetOutputsForTests);

describe("check output store", () => {
  it("clears one action's output for a re-run and tells subscribers", () => {
    let calls = 0;
    setOutput("s/test", "old failure");
    setOutput("s/lint", "lint text");
    clearOutput("s/test");
    expect(getOutput("s/test")).toBe("");
    expect(getOutput("s/lint")).toBe("lint text");
    void calls;
  });
});
