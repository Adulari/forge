import { describe, expect, it } from "vitest";

import { onIdeSendReview, requestIdeSendReview, setCommentComposerOpen } from "./ideEvents";

describe("send review chord", () => {
  it("stands down while a comment composer is open, where the same chord means Add to review", () => {
    let sent = 0;
    const off = onIdeSendReview(() => {
      sent += 1;
    });
    expect(requestIdeSendReview()).toBe(true);
    const close = setCommentComposerOpen();
    expect(requestIdeSendReview()).toBe(false);
    close();
    expect(requestIdeSendReview()).toBe(true);
    expect(sent).toBe(2);
    off();
  });
});
