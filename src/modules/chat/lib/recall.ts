import type { ConversationBlock } from "@/lib/native";

/**
 * Recalling a sent message is a pane-level decision: the agent's own store keeps its transcript,
 * but the reader can take a line back from this panel. Tombstones live in the browser so the line
 * stays gone across re-reads and reloads, keyed by tool and session because ids are local to one.
 *
 * A tombstone names the ids the store itself removed, and hides exactly those. It never guesses
 * from the words: the same sentence can be sent twice, and a local hide must not cover a block the
 * store still holds.
 */
const KEY = "verta:chat:recalled-messages";

export type Recall = {
  id: string;
  /**
   * The lines below are kept for tombstones written by earlier builds, which bridged an optimistic
   * send onto the same words under another id. They are read back and ignored: only `id` decides.
   */
  text: string;
  atMs: number;
  /** When the reader took the turn back, which is the latest a copy of it can have been written. */
  recalledAt: number;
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
    // A tombstone written before the recall carried its own time falls back to the message's, so
    // both shapes of record parse.
    const recalledAt = typeof row.recalledAt === "number" ? row.recalledAt : row.atMs;
    return [{ id: row.id, text: row.text, atMs: row.atMs, recalledAt }];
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

/**
 * Whether a block is a copy of something the reader took back.
 *
 * The id is the whole rule. The store removed the ids a tombstone names, so those are exactly what
 * it hides: an identical message - a repeated send, the agent's echo of the same send under another
 * id, or a durable copy the store kept - is drawn, not swallowed. Records written by earlier builds
 * carry the words too, and are read and ignored here, so an old tombstone hides no more than its id.
 */
export function isRecalled(recalled: readonly Recall[], block: ConversationBlock): boolean {
  return recalled.some((entry) => entry.id === block.id);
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
  const now = Date.now();
  for (const item of incoming) {
    const current = next.find((entry) => entry.id === item.id);
    const entry: Recall = {
      id: item.id,
      text: item.text ?? "",
      atMs: item.atMs ?? now,
      recalledAt: current?.recalledAt ?? now,
    };
    if (current === undefined) next.push(entry);
    else next[next.indexOf(current)] = entry;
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

/** Whether an id is one this pane drew for a message the store has not written down yet. */
function isOptimisticId(id: string): boolean {
  return id.startsWith("live:");
}

/** Whether an agent's own store can hold this block id. Optimistic and receipt ids are ours. */
function isPersistedId(id: string): boolean {
  return !isOptimisticId(id) && !id.startsWith("question-answer:");
}

/** The ids in a turn the agent's store can take back, in transcript order and without repeats. */
function persistedIds(blocks: readonly ConversationBlock[]): string[] {
  const seen = new Set<string>();
  const ids: string[] = [];
  for (const block of blocks) {
    if (!isPersistedId(block.id) || seen.has(block.id)) continue;
    seen.add(block.id);
    ids.push(block.id);
  }
  return ids;
}

/**
 * What a recall needs from the agent's store: the durable removal.
 *
 * `removed` is `unknown` because it crosses a JS boundary: the count is the only evidence a removal
 * happened, so it is checked rather than trusted.
 */
export type RecallStore = {
  /**
   * Kept because the pane still supplies it: a target is never identified from a page any more, so
   * a recall reads none.
   */
  readLatest: () => Promise<readonly ConversationBlock[]>;
  remove: (ids: readonly string[]) => Promise<{ removed: unknown }>;
};

/** Why a recall was refused, as a stable code the pane can translate. */
export type RecallRefusal =
  /** The block is not a message the reader sent. */
  | "anchor-not-user"
  /** The block is not in the transcript that was passed in. */
  | "anchor-absent"
  /** The message has no id in the agent's store yet, so there is nothing exact to remove. */
  | "not-yet-stored"
  /** The turn holds no id the store can take back. */
  | "no-stored-ids"
  /** The store answered without a positive whole count of removed blocks. */
  | "removal-unconfirmed"
  /** The store call itself failed; `reason` is its original text. */
  | "store-failed";

export type RecallAttempt =
  | { ok: true; removed: number; turn: ConversationBlock[] }
  | { ok: false; code: RecallRefusal; reason: string };

/** The store's own count, when it is a real number of removed blocks. */
function removalCount(reported: unknown): number | null {
  return typeof reported === "number" && Number.isSafeInteger(reported) && reported > 0
    ? reported
    : null;
}

/**
 * Take a turn back out of the agent's own store.
 *
 * Only an id the store itself gave can be a target. Words and their timing cannot prove which
 * stored message an optimistic send became: a repeated send is indistinguishable from the original,
 * and the guess can land on a later turn and delete it with the whole conversation that followed.
 * So an optimistic anchor is refused outright with a `not-yet-stored` code, and drawing one does
 * not reach the store at all.
 *
 * Nothing local is committed here: the pane writes its tombstone, restores the draft and stops the
 * turn only after the store reports a real removal. A refusal, a failed call, and a count that is
 * not a positive whole number all leave the transcript, the running turn and the draft alone.
 */
export async function recallTurn(
  anchor: ConversationBlock,
  transcript: readonly ConversationBlock[],
  store: RecallStore,
): Promise<RecallAttempt> {
  if (anchor.role !== "user") {
    return {
      ok: false,
      code: "anchor-not-user",
      reason: "only a message the reader sent can be taken back",
    };
  }
  if (!transcript.some((block) => block.id === anchor.id)) {
    return {
      ok: false,
      code: "anchor-absent",
      reason: "this message is not in the transcript on screen",
    };
  }
  if (!isPersistedId(anchor.id)) {
    return {
      ok: false,
      code: "not-yet-stored",
      reason:
        "this message has no id in the session history yet; retry after the history refresh",
    };
  }
  const turn = turnOf(transcript, anchor);
  const ids = persistedIds(turn);
  if (ids.length === 0) {
    return {
      ok: false,
      code: "no-stored-ids",
      reason: "this message has no stored id to take back",
    };
  }
  let reported: unknown;
  try {
    reported = (await store.remove(ids))?.removed;
  } catch (failure) {
    return { ok: false, code: "store-failed", reason: String(failure) };
  }
  const removed = removalCount(reported);
  if (removed === null) {
    return {
      ok: false,
      code: "removal-unconfirmed",
      reason: "the agent's store did not report a real removal for this message",
    };
  }
  return { ok: true, removed, turn };
}
