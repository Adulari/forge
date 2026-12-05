import { type AppShortcutAction, APP_SHORTCUTS, useShortcutBinding } from "./bindings";
import { type HotkeyHandler, useHotkey } from "./useHotkeys";

/** Movement keys that are fine to hold down; every other chord fires once per press. */
export const REPEATABLE_SHORTCUTS: ReadonlySet<AppShortcutAction> = new Set<AppShortcutAction>([
  "ide.nextFile",
  "ide.prevFile",
  "ide.nextHunk",
  "ide.prevHunk",
  "session.next",
  "session.prev",
  "workbench.paneNext",
  "workbench.panePrev",
  "session.recent",
]);

/**
 * Registers one persisted desktop/web app action. Native mobile keeps the same
 * call graph but its platform-specific `useHotkey` twin is intentionally inert.
 */
export function useAppShortcut(action: AppShortcutAction, handler: HotkeyHandler): void {
  const binding = useShortcutBinding(action);
  useHotkey(binding.key, handler, {
    meta: binding.mod,
    alt: binding.alt,
    shift: binding.shift,
    when: APP_SHORTCUTS.find((d) => d.action === action)?.when,
    repeat: REPEATABLE_SHORTCUTS.has(action),
  });
}

/** Opens the command palette using its current user binding. */
export function usePaletteHotkey(onOpen: HotkeyHandler): void {
  useAppShortcut("command.palette", onOpen);
}
