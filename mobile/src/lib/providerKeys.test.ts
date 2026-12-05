import { describe, expect, it } from "vitest";

import { providerKeyPath, singleKeyActions } from "./providerKeys";

describe("singleKeyActions", () => {
  it("offers nothing for zero or one stored key", () => {
    expect(singleKeyActions({ stored_key_fingerprints: [] })).toEqual([]);
    expect(singleKeyActions({ stored_key_fingerprints: ["…AAA1"] })).toEqual([]);
  });

  it("offers one removal per key when there are several", () => {
    expect(singleKeyActions({ stored_key_fingerprints: ["…AAA1", "…BBB2"] })).toEqual([
      { suffix: "…AAA1", label: "Remove …AAA1" },
      { suffix: "…BBB2", label: "Remove …BBB2" },
    ]);
  });

  it("skips keys whose tail is shared, because the host refuses an ambiguous suffix", () => {
    expect(singleKeyActions({ stored_key_fingerprints: ["…SAME", "…SAME", "…BBB2"] })).toEqual([
      { suffix: "…BBB2", label: "Remove …BBB2" },
    ]);
  });
});

describe("providerKeyPath", () => {
  it("percent-encodes the ellipsis and the provider id", () => {
    expect(providerKeyPath("open router", "…ab12")).toBe("/api/providers/open%20router/keys/%E2%80%A6ab12");
  });
});
