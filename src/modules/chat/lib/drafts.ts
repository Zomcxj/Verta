import type { AgentTool } from "@/modules/launcher/lib/types";

/**
 * Where one session's unsent draft lives.
 *
 * Per session, not per pane: two panes on the same session are the same conversation, and two
 * sessions of the same tool must never share a draft. The tool is part of the key because a
 * session id is only unique inside its own store.
 */
export function draftKey(tool: AgentTool, sessionId: string): string {
  return `chat-draft:${tool}:${sessionId}`;
}

/**
 * The webview's storage, or `null` where there is none.
 *
 * `localStorage` throws rather than being absent when storage is disabled, and a test runner
 * has no window at all; a draft that cannot be stored must not take the pane down with it.
 */
function storage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** The draft kept under `key`, or an empty string when there is none. */
export function loadDraft(key: string): string {
  try {
    return storage()?.getItem(key) ?? "";
  } catch {
    return "";
  }
}

/** Keep `text` under `key`; an emptied draft removes the entry rather than storing nothing. */
export function saveDraft(key: string, text: string): void {
  try {
    const store = storage();
    if (!store) return;
    if (text === "") store.removeItem(key);
    else store.setItem(key, text);
  } catch {
    // A full or disabled store loses the draft, not the pane.
  }
}

/** Whether a key event is the "keep this draft" shortcut (Ctrl+S, or Cmd+S on a Mac). */
export function isDraftSaveShortcut(event: {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
}): boolean {
  return event.key.toLowerCase() === "s" && (event.ctrlKey || event.metaKey);
}
