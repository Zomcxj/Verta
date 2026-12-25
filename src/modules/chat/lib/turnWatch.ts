/**
 * What the pane measured of the turn it watched, kept per session so a re-read finds it again.
 *
 * The store is the authority on a turn's clock and usage, but not on how fast it was written: for
 * claude the transcript keeps no writing window at all, and opencode's window is the model call's
 * own time. The pane sees every delta arrive, so it alone can time the writing.
 *
 * A measurement is tied to one turn, so it carries the clock the store recorded for that turn: a
 * re-read of the same session can then tell whether the newest turn is the one that was watched, or
 * a later one it never saw. A reader that made a turn in a terminal, or a store that records a
 * window of its own, would otherwise silently borrow the pane's figure - measured here: a one-word
 * reply reading `0 tok/s` and `82 tok/s` where its own window gives about 62.
 */
const KEY = "verta:chat:watch";

export type Watched = {
  /** The turn's own clock as the store ended up recording it. `null` until a re-read sees it. */
  ms: number | null;
  /**
   * `text` when the measurement covers the reply's prose, `reasoning` when the model answered with
   * nothing but thinking - a store whose window includes the thinking can then only be compared
   * with the first kind.
   */
  basis: "text" | "reasoning";
  /** The writing time measured, in milliseconds. */
  activeMs: number;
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

function watched(value: unknown): Watched | null {
  if (typeof value !== "object" || value === null) return null;
  const row = value as Record<string, unknown>;
  if (typeof row.activeMs !== "number" || row.activeMs <= 0) return null;
  return {
    ms: typeof row.ms === "number" ? row.ms : null,
    basis: row.basis === "reasoning" ? "reasoning" : "text",
    activeMs: row.activeMs,
  };
}

export function loadWatched(tool: string, sessionId: string): Watched | null {
  const store = storage();
  if (store === null) return null;
  try {
    const raw = store.getItem(KEY);
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    return watched(parsed[keyFor(tool, sessionId)]);
  } catch {
    return null;
  }
}

export function rememberWatched(tool: string, sessionId: string, entry: Watched): void {
  const store = storage();
  if (store === null) return;
  try {
    const raw = store.getItem(KEY);
    const parsed = raw === null ? {} : (JSON.parse(raw) as Record<string, unknown>);
    parsed[keyFor(tool, sessionId)] = entry;
    store.setItem(KEY, JSON.stringify(parsed));
  } catch {
    // A full or disabled store must not stop the turn line from drawing.
  }
}

export function clearWatched(tool: string, sessionId: string): void {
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
 * Whether this measurement may stand in for the store's figure for its turn.
 *
 * It may only when the store kept none, and only for the turn it was measured on: a store that
 * records a window is the model call's own time and is never replaced, and a turn the pane never
 * watched has nothing to borrow.
 *
 * The newest turn's clock is what says whether it is that turn. Two windows differ by their own
 * start, not by their end - a wider window reads a lower rate - so a measured figure that is lower
 * than the store's is the shape of a turn that saw the tool calls waiting, and is not accepted
 * either.
 */
export function borrowable(tool: string, storeMs: number, storeActiveMs: number): boolean {
  // A store that records its own window is the model call's own time, and is never replaced.
  if (storeActiveMs > 0 || storeMs <= 0) return false;
  // claude keeps no window at all. pi records `durationMs`, which is the call's whole span - the
  // minutes spent waiting included - and a store listing it is read without it (see `pi_turns`);
  // both therefore have nothing to divide by unless the pane timed the turn itself.
  return tool === "claude" || tool === "pi";
}

/**
 * The measurement to keep for this turn, once the store has recorded it.
 *
 * `basis` says what was timed: the reply's prose, or - for a model that answered with nothing but
 * thinking - the thinking. A store whose window includes the thinking is only comparable with the
 * first, so the second is kept but never borrowed for a tool that records its own window.
 */
export function watchRecord(ms: number | null, basis: "text" | "reasoning", activeMs: number): Watched | null {
  if (activeMs <= 0) return null;
  return { ms, basis, activeMs };
}

/**
 * Whether this measurement may stand in for a claude turn's missing window.
 *
 * claude's transcript keeps no window at all, so the pane's own timing is the only figure there
 * is - but only for the turn it watched. The store's clock for the newest turn is what identifies
 * it: a turn made in a terminal, or one recorded after the pane stopped watching, has a different
 * clock and may not borrow it.
 */
export function sameTurn(entry: Watched | null, storeMs: number): entry is Watched {
  return entry !== null && entry.ms !== null && entry.ms === storeMs;
}
