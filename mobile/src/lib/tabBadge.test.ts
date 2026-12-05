import { beforeEach, describe, expect, it, vi } from "vitest";

import { applyStoredTabBadge, publishTabBadge, resetTabBadgeForTests, tabBadgeEnabledNow } from "./tabBadge";

vi.mock("@react-native-async-storage/async-storage", () => ({ default: { getItem: vi.fn(), setItem: vi.fn() } }));
vi.mock("./useAllHostRows", () => ({ useAllHostRows: () => [] }));
vi.mock("./platform", () => ({ isWeb: false }));

beforeEach(resetTabBadgeForTests);

describe("tab badge preference", () => {
  it("takes the stored value when nobody toggled first", () => {
    applyStoredTabBadge("true");
    expect(tabBadgeEnabledNow()).toBe(true);
  });
  it("keeps a toggle made before storage answered", () => {
    publishTabBadge(true);
    applyStoredTabBadge("false");
    expect(tabBadgeEnabledNow()).toBe(true);
  });
});
