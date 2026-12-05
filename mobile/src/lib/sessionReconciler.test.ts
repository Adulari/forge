import { describe, expect, it } from "vitest";

import fixture from "../../../protocol/remote-v10.json";
import { PROTOCOL_VERSION, isValidSnapshotFrame } from "./remoteProtocol";
import { decideSnapshotRevision, reconcilePendingMessages, unqueuedPendingMessages } from "./sessionReconciler";

describe("remote protocol conformance", () => {
  it("uses the same protocol version and accepts every golden frame", () => {
    expect(PROTOCOL_VERSION).toBe(fixture.protocol);
    for (const frame of fixture.frames) expect(isValidSnapshotFrame(frame)).toBe(true);
  });

  it("rejects malformed frames before they reach session state", () => {
    expect(isValidSnapshotFrame({ protocol: 8, session_id: "x", revision: Number.NaN })).toBe(false);
    expect(isValidSnapshotFrame({ protocol: 8, session_id: "x", revision: 1, resync: false })).toBe(false);
  });
});

describe("snapshot revision reconciliation", () => {
  it("accepts contiguous and explicit resync frames", () => {
    expect(decideSnapshotRevision(4, { revision: 5, resync: false })).toBe("accept");
    expect(decideSnapshotRevision(4, { revision: 12, resync: true })).toBe("accept");
  });

  it("deduplicates old frames and requests replay for gaps", () => {
    expect(decideSnapshotRevision(4, { revision: 4, resync: false })).toBe("duplicate");
    expect(decideSnapshotRevision(4, { revision: 7, resync: false })).toBe("replay");
  });
});

describe("optimistic message reconciliation", () => {
  const pending = [
    { id: "one", text: "first", baselineSeq: 4, attachments: [] },
    { id: "two", text: "second", baselineSeq: 5, attachments: [] },
  ];

  it("does not clear a message for an unrelated newer row", () => {
    expect(reconcilePendingMessages(pending, [{ seq: 6, role: "assistant", content: "first" }])).toEqual(pending);
  });

  it("clears only the matching user message newer than its baseline", () => {
    expect(reconcilePendingMessages(pending, [{ seq: 6, role: "user", content: "first" }])).toEqual([pending[1]]);
  });

  it("clears a message whose stored row has the upload mentions prepended", () => {
    const file = "@/w/.forge/uploads/s1/1-notes.txt\nfirst";
    const image = "@/w/.forge/uploads/s1/2-shot.png @/w/.forge/uploads/s1/3-a.txt\nsecond";
    expect(reconcilePendingMessages(pending, [{ seq: 6, role: "user", content: file }])).toEqual([pending[1]]);
    expect(reconcilePendingMessages(pending, [{ seq: 6, role: "user", content: image }])).toEqual([pending[0]]);
  });

  it("does not treat a typed @mention as an upload", () => {
    expect(reconcilePendingMessages(pending, [{ seq: 6, role: "user", content: "@src/a.ts\nfirst" }])).toEqual(pending);
  });
});

describe("reconcilePendingMessages with repeated text", () => {
  const msg = (id: string, baselineSeq: number) => ({ id, text: "ok", baselineSeq });

  it("one echoed row settles one of two identical sends", () => {
    const left = reconcilePendingMessages([msg("a", 5), msg("b", 5)], [{ seq: 6, role: "user", content: "ok" }]);
    expect(left.map((m) => m.id)).toEqual(["b"]);
  });

  it("two echoed rows settle both", () => {
    const rows = [
      { seq: 7, role: "user" as const, content: "ok" },
      { seq: 6, role: "user" as const, content: "ok" },
    ];
    expect(reconcilePendingMessages([msg("a", 5), msg("b", 5)], rows)).toEqual([]);
  });
});

describe("unqueuedPendingMessages", () => {
  const msg = (id: string, text: string) => ({ id, text, baselineSeq: 0 });

  it("hides a prompt still waiting in the daemon queue", () => {
    const pending = [msg("a", "first"), msg("b", "follow-up")];
    expect(unqueuedPendingMessages(pending, ["follow-up "]).map((m) => m.id)).toEqual(["a"]);
  });

  it("shows it again once the daemon takes it off the queue", () => {
    expect(unqueuedPendingMessages([msg("b", "follow-up")], []).map((m) => m.id)).toEqual(["b"]);
  });

  it("matches a queued entry that carries upload mentions", () => {
    const pending = [msg("a", "look")];
    expect(unqueuedPendingMessages(pending, ["@/w/.forge/uploads/s1/1-shot.png\nlook"])).toEqual([]);
  });

  it("hides one message per queued entry", () => {
    const pending = [msg("a", "again"), msg("b", "again")];
    expect(unqueuedPendingMessages(pending, ["again"]).map((m) => m.id)).toEqual(["a"]);
  });
});
