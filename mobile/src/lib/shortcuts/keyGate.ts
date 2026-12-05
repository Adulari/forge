// Which keydown events a registered hotkey may act on. Held keys repeat and IME composition sends
// keydowns too; a destructive chord (accept, revert, send review) must fire once per press.
export interface KeyGateEvent {
  repeat?: boolean;
  isComposing?: boolean;
  keyCode?: number;
}

export function shouldHandleKey(event: KeyGateEvent, allowRepeat: boolean): boolean {
  if (event.isComposing || event.keyCode === 229) return false;
  return allowRepeat || !event.repeat;
}
