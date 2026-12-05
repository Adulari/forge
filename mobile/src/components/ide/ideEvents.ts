// Commands that arrive from outside the shell (the Mod+J terminal chord, the View menu) while the
// IDE is on screen. The shell registers one listener for as long as it is mounted and visible.
type Listener = () => void;

let terminalListener: Listener | null = null;

export function onIdeTerminalToggle(listener: Listener): () => void {
  terminalListener = listener;
  return () => {
    if (terminalListener === listener) terminalListener = null;
  };
}

/** True when the IDE took the request. */
export function requestIdeTerminalToggle(): boolean {
  if (!terminalListener) return false;
  terminalListener();
  return true;
}

let sendReviewListener: Listener | null = null;
let composersOpen = 0;

/**
 * An open comment box owns the send-review chord: there it means "Add to review", and the global
 * hotkey runs first, so without this it would send the pending review before the new comment joins it.
 * Returns the cleanup.
 */
export function setCommentComposerOpen(): () => void {
  composersOpen += 1;
  let closed = false;
  return () => {
    if (closed) return;
    closed = true;
    composersOpen -= 1;
  };
}

/** The review draft bar registers while it has comments to send. */
export function onIdeSendReview(listener: Listener): () => void {
  sendReviewListener = listener;
  return () => {
    if (sendReviewListener === listener) sendReviewListener = null;
  };
}

/** True when a review was waiting and went out. */
export function requestIdeSendReview(): boolean {
  if (!sendReviewListener || composersOpen > 0) return false;
  sendReviewListener();
  return true;
}

type ClaudeTerminalListener = (sessionId: string) => void;

let claudeTerminalListener: ClaudeTerminalListener | null = null;

/** The IDE shell registers while mounted so "Continue in Claude Code" opens its own terminal tab. */
export function onIdeClaudeTerminal(listener: ClaudeTerminalListener): () => void {
  claudeTerminalListener = listener;
  return () => {
    if (claudeTerminalListener === listener) claudeTerminalListener = null;
  };
}

/** True when the IDE took the request and is showing the Claude Code terminal. */
export function requestIdeClaudeTerminal(sessionId: string): boolean {
  if (!claudeTerminalListener) return false;
  claudeTerminalListener(sessionId);
  return true;
}
