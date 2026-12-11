import type { ConversationBlock } from "@/lib/native";

/**
 * Recalling a sent message is a pane-level decision: the agent's own store keeps its transcript,
 * but the reader can take a line back from this panel. Tombstones live in the browser so the line
 * stays gone across re-reads and reloads, keyed by tool and session because ids are local to one.
 *
 * A queued follow-up is first drawn as an optimistic block and only later settled by the agent's
 * own message. Ids differ between the two, so the memory keeps the words as well: that is what
 * makes a recall survive the settle instead of letting the same line come straight back.
 */
const KEY = "verta:chat:recalled-messages";
const SAME_MESSAGE_MS = 5 * 60 * 1000;

export type Recall = {
  id: string;
  text: string;
  atMs: number;
};

function storage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

function keyFor(tool: string, sessionId: string): string {
  return `${tool}:${sessionId}`;
}

function entries(value: unknown): Recall[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((item): Recall[] => {
    if (typeof item !== "object" || item === null) return [];
    const row = item as Record<string, unknown>;
    if (typeof row.id !== "string" || typeof row.text !== "string" || typeof row.atMs !== "number") {
      return [];
    }
    return [{ id: row.id, text: row.text, atMs: row.atMs }];
  });
}

export function loadRecalled(tool: string, sessionId: string): Recall[] {
  const store = storage();
  if (store === null) return [];
  try {
    const raw = store.getItem(KEY);
    if (raw === null) return [];
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    return entries(parsed[keyFor(tool, sessionId)]);
  } catch {
    return [];
  }
}

/**
 * Everything from a message onward.
 *
 * A recall is the agent's own rewind: rolling back to a point in the conversation means that point
 * and every turn after it, not just the reply that followed. Anything left behind would be a reply
 * to a question the reader has just taken back, which is exactly the state rewind exists to avoid.
 */
export function turnOf(
  blocks: readonly ConversationBlock[],
  block: ConversationBlock,
): ConversationBlock[] {
  const at = blocks.findIndex((item) => item.id === block.id);
  return at < 0 ? [block] : [...blocks.slice(at)];
}

export function isRecalled(recalled: readonly Recall[], block: ConversationBlock): boolean {
  if (recalled.some((entry) => entry.id === block.id)) return true;
  if (block.role !== "user") return false;
  const text = block.text ?? "";
  return recalled.some(
    (entry) =>
      entry.text === text &&
      Math.abs((block.atMs ?? entry.atMs) - entry.atMs) <= SAME_MESSAGE_MS,
  );
}

export function rememberRecalled(
  tool: string,
  sessionId: string,
  block: ConversationBlock | readonly ConversationBlock[],
): Recall[] {
  const store = storage();
  const recalled = loadRecalled(tool, sessionId);
  const key = keyFor(tool, sessionId);
  const incoming = Array.isArray(block) ? block : [block];
  const next = [...recalled];
  for (const item of incoming) {
    const entry: Recall = {
      id: item.id,
      text: item.text ?? "",
      atMs: item.atMs ?? Date.now(),
    };
    const at = next.findIndex((current) => current.id === entry.id);
    if (at < 0) next.push(entry);
    else next[at] = entry;
  }
  if (store === null) return next;
  try {
    const raw = store.getItem(KEY);
    const parsed = raw === null ? {} : JSON.parse(raw) as Record<string, unknown>;
    parsed[key] = next;
    store.setItem(KEY, JSON.stringify(parsed));
  } catch {
    // A full or disabled store must not stop the recall in this pane.
  }
  return next;
}
