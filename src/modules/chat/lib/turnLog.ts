import type { TurnStat } from "@/lib/native";
import { questionText, type TranscriptItem } from "./density";

/**
 * The last turn's own numbers, kept per session so reopening a transcript does not lose them.
 *
 * A turn's clock and its speed are measured while the pane watches the stream; the store keeps the
 * words and the usage but not how long the words took to arrive. Remembering the measurement here
 * is what lets the line under the transcript survive a restart - and it is only ever the newest
 * turn, because that is the one the line describes.
 */
const KEY = "verta:chat:last-turn";

export type TurnRecord = {
  /** How long the turn took, wall clock: what "耗时" means. */
  ms: number;
  /** How much of that was spent writing, which is what the speed divides by. */
  activeMs: number;
  tokens: number | null;
  model: string | null;
  /** The transcript endpoint or native identity that anchors this cached reading. */
  atMs?: number;
  turnId?: string;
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

function record(value: unknown): TurnRecord | null {
  if (typeof value !== "object" || value === null) return null;
  const row = value as Record<string, unknown>;
  if (typeof row.ms !== "number" || typeof row.activeMs !== "number") return null;
  const result: TurnRecord = {
    ms: row.ms,
    activeMs: row.activeMs,
    tokens: typeof row.tokens === "number" ? row.tokens : null,
    model: typeof row.model === "string" ? row.model : null,
  };
  if (typeof row.atMs === "number") result.atMs = row.atMs;
  if (typeof row.turnId === "string" && row.turnId !== "") result.turnId = row.turnId;
  return result;
}

export function loadLastTurn(tool: string, sessionId: string): TurnRecord | null {
  const store = storage();
  if (store === null) return null;
  try {
    const raw = store.getItem(KEY);
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    return record(parsed[keyFor(tool, sessionId)]);
  } catch {
    return null;
  }
}

export function rememberLastTurn(
  tool: string,
  sessionId: string,
  turn: TurnRecord,
): void {
  const store = storage();
  if (store === null) return;
  try {
    const raw = store.getItem(KEY);
    const parsed = raw === null ? {} : (JSON.parse(raw) as Record<string, unknown>);
    parsed[keyFor(tool, sessionId)] = turn;
    store.setItem(KEY, JSON.stringify(parsed));
  } catch {
    // A full or disabled store must not stop the turn line from drawing.
  }
}

export function clearLastTurn(tool: string, sessionId: string): void {
  const store = storage();
  if (store === null) return;
  try {
    const raw = store.getItem(KEY);
    if (raw === null) return;
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    delete parsed[keyFor(tool, sessionId)];
    store.setItem(KEY, JSON.stringify(parsed));
  } catch {
    // A disabled store must not stop a successful recall.
  }
}

/**
 * Where a turn ends on screen, and where it began.
 *
 * `fromMs` is the reader's message that opened the turn, and what an interval is built from. It is
 * null for the oldest answer of an incomplete page, whose question is in a part not loaded; that
 * answer owns no stamps at all, because the one above the page cannot be told apart from its own.
 */
export type TurnEnd = {
  index: number;
  fromMs: number | null;
  atMs: number;
  answer: string;
  turnId?: string;
};

/** A persisted reading may reappear only when its own transcript anchor is still identifiable. */
export function rememberedMatches(
  record: TurnRecord,
  end: TurnEnd,
  ends: readonly TurnEnd[] = [end],
): boolean {
  if (record.turnId !== undefined || end.turnId !== undefined) {
    return record.turnId !== undefined && record.turnId === end.turnId;
  }
  if (record.atMs === undefined || record.atMs !== end.atMs) return false;
  return ends.filter((candidate) => candidate.atMs === record.atMs).length === 1;
}

/**
 * Where each turn of the transcript starts and ends.
 *
 * A turn is one message the reader typed, then everything up to the next one - and a turn still
 * running has no end line yet. A question card's answer and a file are the reader's words too, but
 * they arrive inside the turn the agent is already answering, so only a text message opens one;
 * `questionText` is the rule the question rail and paging share.
 */
export function turnEnds(items: readonly TranscriptItem[], running: boolean): TurnEnd[] {
  const ends: TurnEnd[] = [];
  let last = -1;
  let lastAt = 0;
  let fromMs: number | null = null;
  let answer = "";
  let rowTurnId: string | undefined;
  let openingTurnId: string | undefined;
  for (let index = 0; index < items.length; index++) {
    const item = items[index];
    if (item === undefined) continue;
    if (item.kind === "block" && questionText(item.block) !== "") {
      if (last >= 0) {
        ends.push({
          index: last,
          fromMs,
          atMs: lastAt,
          answer,
          turnId: openingTurnId ?? (fromMs === null ? rowTurnId : undefined),
        });
      }
      last = -1;
      fromMs = item.block.atMs;
      answer = "";
      rowTurnId = item.block.turnId;
      openingTurnId = item.block.turnId;
      continue;
    }
    last = index;
    lastAt =
      item.kind === "block"
        ? item.block.atMs
        : (item.blocks[item.blocks.length - 1]?.atMs ?? 0);
    rowTurnId = item.kind === "block" ? item.block.turnId : item.blocks[item.blocks.length - 1]?.turnId;
    if (item.kind === "block" && item.block.role === "user" && item.block.kind === "text") {
      openingTurnId = rowTurnId;
    } else if (openingTurnId !== undefined && rowTurnId !== undefined && rowTurnId !== openingTurnId) {
      openingTurnId = undefined;
    }
    // The answer is what the turn's copy button hands back: the assistant's prose, not the tool
    // output or the thoughts between it.
    if (
      item.kind === "block" &&
      item.block.role === "assistant" &&
      item.block.kind === "text" &&
      item.block.text
    ) {
      answer = answer === "" ? item.block.text : `${answer}\n\n${item.block.text}`;
    }
  }
  if (!running && last >= 0) ends.push({ index: last, fromMs, atMs: lastAt, answer, turnId: openingTurnId ?? (fromMs === null ? rowTurnId : undefined) });
  return ends;
}

/**
 * Which stat belongs under which turn.
 *
 * Position is not ownership: the two lists are not the same length whenever a turn is still
 * streaming, a turn was recalled, or a row was drawn from a part the store stamps later. Neither is
 * the nearest stamp in a day: a completion saved at whole seconds can land 764 ms before the row
 * that closes its own turn, which made the answer before it claim that stat and the new answer
 * borrow an older one.
 *
 * A turn owns the stamps written after the reader's message that opened it and before the next
 * turn opened, up to its own last row. The stores stamp a turn's stat at the model's completion or
 * the message's creation, both inside the turn, and the row follows it. A turn whose start is not
 * loaded owns nothing, since the stamps above the page and its own look the same; a turn no stamp
 * is left for gets no line either: a blank line is better than another turn's numbers.
 */
export function pairTurns(
  ends: readonly TurnEnd[],
  stats: readonly TurnStat[],
): Map<number, TurnStat> {
  const pairs = new Map<number, TurnStat>();
  const ordered = [...ends].sort((left, right) => (left.fromMs ?? Infinity) - (right.fromMs ?? Infinity));
  const endIds = new Map<string, number>();
  for (const end of ends) {
    if (end.turnId !== undefined) endIds.set(end.turnId, (endIds.get(end.turnId) ?? 0) + 1);
  }
  for (const end of ends) {
    if (end.turnId !== undefined) {
      const matches = stats.filter((stat) => stat.turnId === end.turnId);
      const match = matches[0];
      if (endIds.get(end.turnId) === 1 && matches.length === 1 && match !== undefined) pairs.set(end.index, match);
      continue;
    }
    if (stats.some((stat) => stat.turnId !== undefined)) continue;
    // No opening message means no interval: any stamp before this row may belong to the turn above
    // the page, so the line stays blank until a page brings the start.
    if (end.fromMs === null) continue;
    const from = end.fromMs;
    const position = ordered.indexOf(end);
    const next = ordered[position + 1];
    const until = next?.fromMs ?? Number.POSITIVE_INFINITY;
    const candidates = stats.filter(
      (stat) => stat.atMs >= from && stat.atMs <= end.atMs && stat.atMs < until,
    );
    if (candidates.length !== 1) continue;
    const own = candidates[0];
    if (own === undefined) continue;
    const ambiguous = ordered.some(
      (candidate) =>
        candidate !== end &&
        candidate.fromMs !== null &&
        own.atMs >= candidate.fromMs &&
        own.atMs <= candidate.atMs,
    );
    if (ambiguous) continue;
    pairs.set(end.index, own);
  }
  return pairs;
}
