import { describe, expect, it } from "vitest";

import { parseReasoning } from "./reasoning";

describe("parseReasoning", () => {
  it("splits one closed block", () => {
    expect(parseReasoning("<think>plan</think>done")).toEqual({ reasoning: "plan", answer: "done", thinking: false });
  });
  it("holds back a half-arrived opening tag", () => {
    expect(parseReasoning("answer <thi").answer).toBe("answer ");
  });
  it("keeps the thinking of a streaming, unclosed block", () => {
    expect(parseReasoning("hi<think>so far")).toEqual({ reasoning: "so far", answer: "hi", thinking: true });
  });
  it("collects every block when a model thinks again after a tool call, instead of showing the later tags as answer text", () => {
    const parsed = parseReasoning("<think>one</think>first<think>two</think>second");
    expect(parsed.answer).toBe("firstsecond");
    expect(parsed.reasoning).toBe("one\n\ntwo");
    expect(parsed.thinking).toBe(false);
  });
  it("marks a second unclosed block as still thinking", () => {
    const parsed = parseReasoning("<think>one</think>first<think>tw");
    expect(parsed).toEqual({ reasoning: "one\n\ntw", answer: "first", thinking: true });
  });
});
