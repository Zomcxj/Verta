import { describe, expect, it, vi } from "vitest";
import { borrowable, clearWatched, loadWatched, rememberWatched, sameTurn, watchRecord } from "./turnWatch";

function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, value); },
  };
}

describe("what the pane measured of a turn", () => {
  it("is only kept for the turn whose clock the store recorded", () => {
    // The measurement is taken before the turn is in the store, so it is stored with the clock the
    // re-read then gives it. A turn made in a terminal has another clock, and must not read as the
    // one that was watched.
    const kept = watchRecord(137_000, "text", 13_794);
    expect(kept).toEqual({ ms: 137_000, basis: "text", activeMs: 13_794 });
    expect(sameTurn(kept, 137_000)).toBe(true);
    expect(sameTurn(kept, 137_900)).toBe(false);
    expect(sameTurn(kept, 4_337)).toBe(false);
    expect(sameTurn(watchRecord(null, "text", 13_794), 137_000)).toBe(false);
    expect(sameTurn(null, 137_000)).toBe(false);
  });

  it("never stands in for a store that records its own window", () => {
    // pi's `durationMs` and OpenCode's stream window are the model call's own time; replacing them
    // with a pane measurement is what made one turn read 106 tok/s and another 0.
    expect(borrowable("claude", 137_000, 0)).toBe(true);
    expect(borrowable("claude", 137_000, 13_794)).toBe(false);
    // pi's `durationMs` is the call's whole span, waiting included, and its store now lists no
    // window at all: measured here, a turn that answered in one line over a three-minute wait
    // recorded 173 s and read 0 tok/s. The pane's own timing is the only honest figure there.
    expect(borrowable("pi", 137_000, 0)).toBe(true);
    expect(borrowable("pi", 137_000, 9_000)).toBe(false);
    expect(borrowable("opencode", 137_000, 0)).toBe(false);
  });

  it("is not kept when nothing was timed", () => {
    expect(watchRecord(137_000, "text", 0)).toBeNull();
  });

  it("clears only the recalled tool and session", () => {
    const store = memoryStorage();
    vi.stubGlobal("localStorage", store);
    const entry = watchRecord(137_000, "text", 13_794);
    if (entry === null) throw new Error("expected timed record");
    rememberWatched("pi", "ses-a", entry);
    rememberWatched("pi", "ses-b", entry);
    rememberWatched("claude", "ses-a", entry);

    clearWatched("pi", "ses-a");

    expect(loadWatched("pi", "ses-a")).toBeNull();
    expect(loadWatched("pi", "ses-b")).toEqual(entry);
    expect(loadWatched("claude", "ses-a")).toEqual(entry);
  });
});
