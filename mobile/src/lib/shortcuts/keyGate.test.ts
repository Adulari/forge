import { describe, expect, it } from "vitest";

import { shouldHandleKey } from "./keyGate";

describe("shouldHandleKey", () => {
  it("ignores auto-repeat unless the action is a navigation key", () => {
    expect(shouldHandleKey({ repeat: true }, false)).toBe(false);
    expect(shouldHandleKey({ repeat: true }, true)).toBe(true);
    expect(shouldHandleKey({ repeat: false }, false)).toBe(true);
  });
  it("ignores keys that belong to an IME composition", () => {
    expect(shouldHandleKey({ isComposing: true }, true)).toBe(false);
    expect(shouldHandleKey({ keyCode: 229 }, true)).toBe(false);
  });
});
