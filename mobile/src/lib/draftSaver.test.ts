import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createDraftSaver } from "./draftSaver";

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe("createDraftSaver", () => {
  it("writes the last text once typing pauses", () => {
    const write = vi.fn();
    const saver = createDraftSaver(300, write);
    saver.schedule("s1", "h");
    saver.schedule("s1", "hello");
    vi.advanceTimersByTime(299);
    expect(write).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(write).toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith("s1", "hello");
  });
  it("flush writes the pending text now, so leaving the session inside the debounce keeps it", () => {
    const write = vi.fn();
    const saver = createDraftSaver(300, write);
    saver.schedule("s1", "unsent thought");
    saver.flush();
    expect(write).toHaveBeenCalledWith("s1", "unsent thought");
    vi.advanceTimersByTime(1000);
    expect(write).toHaveBeenCalledTimes(1);
  });
  it("writes the old session's text under the old session when a new one is scheduled", () => {
    const write = vi.fn();
    const saver = createDraftSaver(300, write);
    saver.schedule("s1", "for one");
    saver.schedule("s2", "for two");
    expect(write).toHaveBeenCalledWith("s1", "for one");
    vi.advanceTimersByTime(300);
    expect(write).toHaveBeenLastCalledWith("s2", "for two");
  });
  it("flush with nothing pending does nothing", () => {
    const write = vi.fn();
    createDraftSaver(300, write).flush();
    expect(write).not.toHaveBeenCalled();
  });
});
