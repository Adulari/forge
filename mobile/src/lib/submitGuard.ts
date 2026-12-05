// A send fired twice for one keystroke or tap (a double tap, or two Enter events handled before
// the cleared draft re-rendered) must reach the daemon once. A deliberate resend of the same text
// is never this fast.
export const DUPLICATE_SUBMIT_WINDOW_MS = 600;

export interface LastSubmit {
  prompt: string;
  at: number;
}

export function isDuplicateSubmit(last: LastSubmit | null, prompt: string, now: number): boolean {
  return last != null && last.prompt === prompt && now - last.at >= 0 && now - last.at < DUPLICATE_SUBMIT_WINDOW_MS;
}
