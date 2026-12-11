import type { TurnStat } from "@/lib/native";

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
  return {
    ms: row.ms,
    activeMs: row.activeMs,
    tokens: typeof row.tokens === "number" ? row.tokens : null,
    model: typeof row.model === "string" ? row.model : null,
  };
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

/** Where a turn ends on screen, and what the reader typed to start it. */
export type TurnEnd = { index: number; atMs: number; answer: string };

/**
 * Which stat belongs under which turn.
 *
 * A stat is stamped with the time of the message that finished the turn, while the row it belongs
 * under carries the time of that turn's *last part* - and a tool that ran for minutes writes its
 * part minutes after the message was created. Matching by time therefore worked only for turns
 * that were quick: on a session of long shell calls every line but the newest one fell outside the
 * window and disappeared. Both lists are the same turns in the order they were written, so they are
 * paired from the newest back, and the timestamps are only asked to be plausible - a line under the
 * wrong answer is worse than one left out.
 */
export function pairTurns(
  ends: readonly TurnEnd[],
  stats: readonly TurnStat[],
): Map<number, TurnStat> {
  const pairs = new Map<number, TurnStat>();
  const limit = Math.min(ends.length, stats.length);
  for (let back = 1; back <= limit; back += 1) {
    const end = ends[ends.length - back];
    const stat = stats[stats.length - back];
    if (end === undefined || stat === undefined) break;
    // Half a day apart is not the same turn, it is two different sessions.
    if (Math.abs(stat.atMs - end.atMs) > 12 * 60 * 60 * 1000) continue;
    pairs.set(end.index, stat);
  }
  return pairs;
}
