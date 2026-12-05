// Debounced draft persistence that never drops the last keystrokes: a pending write is flushed, not
// cancelled, when the person leaves the session, the composer unmounts or the page hides.
export interface DraftSaver {
  schedule: (sessionId: string, text: string) => void;
  flush: () => void;
}

export function createDraftSaver(delayMs: number, write: (sessionId: string, text: string) => void): DraftSaver {
  let pending: { sessionId: string; text: string } | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const flush = () => {
    if (timer != null) clearTimeout(timer);
    timer = null;
    const job = pending;
    pending = null;
    if (job) write(job.sessionId, job.text);
  };
  return {
    schedule(sessionId, text) {
      if (pending && pending.sessionId !== sessionId) flush();
      pending = { sessionId, text };
      if (timer != null) clearTimeout(timer);
      timer = setTimeout(flush, delayMs);
    },
    flush,
  };
}
