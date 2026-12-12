import type { AgentTool } from "@/modules/launcher/lib/types";

/**
 * Where one session's unsent draft lives.
 *
 * Per session, not per pane: two panes on the same session are the same conversation, and two
 * sessions of the same tool must never share a draft. The tool is part of the key because a
 * session id is only unique inside its own store.
 */
export function draftKey(tool: AgentTool, sessionId: string): string {
  return `${DRAFT_PREFIX}${tool}:${sessionId}`;
}

/** Every draft shares this prefix, which is what lets the app drop all of them on the way out. */
const DRAFT_PREFIX = "chat-draft:";

/** Marks this window as the same run across a reload; a new process has no such mark. */
const RUN_KEY = "chat-draft-run";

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

/**
 * Drop the drafts the *previous* run left behind, once per run.
 *
 * A draft is what is still in the box when a window ends, and the words in it are usually half a
 * thought about a session that is over. Clearing on quit only covered the quit the guard saw:
 * reported as "草稿怎么还没删" after the app was restarted the ordinary way (a dev rebuild replaces
 * the process) and "介绍DBCSAN" was back in the box. Dropping them at the start of a run covers
 * every way a run ends, and a reload of the same window is the same run - `sessionStorage` survives
 * it - so a hot reload does not eat what the reader is typing.
 */
export function clearDraftsFromLastRun(): void {
  let freshRun = true;
  try {
    freshRun = sessionStorage.getItem(RUN_KEY) === null;
    sessionStorage.setItem(RUN_KEY, "1");
  } catch {
    // No session storage: every load has to be treated as a new run.
  }
  if (freshRun) clearAllDrafts();
}

/**
 * Drop every draft this reader left behind.
 *
 * A draft is what is still in the box when the app closes, and the words in it are usually half a
 * thought about a session that is now over. Reported as "退出后不保留草稿": what is restored on the
 * next launch has to be what the reader writes then, not what they abandoned yesterday.
 */
export function clearAllDrafts(): void {
  try {
    const store = storage();
    if (!store) return;
    const keys: string[] = [];
    for (let index = 0; index < store.length; index += 1) {
      const key = store.key(index);
      if (key?.startsWith(DRAFT_PREFIX)) keys.push(key);
    }
    for (const key of keys) store.removeItem(key);
  } catch {
    // A store that cannot be read has nothing to drop.
  }
}

/**
 * One message the reader set aside without sending it.
 *
 * A draft is what is in the box now; a stash is what was in the box a moment ago and will be
 * again. The id is what lets the list delete or restore one entry without touching its neighbours.
 */
export type StashedDraft = {
  id: string;
  text: string;
};

/** Where a session's stashed messages live: beside its draft, keyed the same way. */
export function stashKey(tool: AgentTool, sessionId: string): string {
  return `chat-stash:${tool}:${sessionId}`;
}

let stashCounter = 0;

/** An id that is unique inside one reader's stash; no crypto is needed for that. */
export function newStashId(): string {
  stashCounter += 1;
  return `${Date.now().toString(36)}-${stashCounter}`;
}

function parseStash(raw: string | null): StashedDraft[] {
  if (raw === null || raw === "") return [];
  try {
    const value: unknown = JSON.parse(raw);
    if (!Array.isArray(value)) return [];
    const items: StashedDraft[] = [];
    for (const entry of value) {
      if (typeof entry !== "object" || entry === null) continue;
      const { id, text } = entry as { id?: unknown; text?: unknown };
      if (typeof id !== "string" || typeof text !== "string" || text === "") continue;
      items.push({ id, text });
    }
    return items;
  } catch {
    // A store holding something that is not a stash is an empty stash, not a broken pane.
    return [];
  }
}

/** The stashed messages kept under `key`, oldest first. */
export function loadStash(key: string): StashedDraft[] {
  try {
    return parseStash(storage()?.getItem(key) ?? null);
  } catch {
    return [];
  }
}

/** Keep `items` under `key`; an emptied stash removes the entry rather than storing nothing. */
export function saveStash(key: string, items: readonly StashedDraft[]): void {
  try {
    const store = storage();
    if (!store) return;
    if (items.length === 0) store.removeItem(key);
    else store.setItem(key, JSON.stringify(items));
  } catch {
    // A full or disabled store loses the stash, not the pane.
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
