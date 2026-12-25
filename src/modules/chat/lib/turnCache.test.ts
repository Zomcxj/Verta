import { describe, expect, it, vi } from "vitest";
import { clearTurnStatsAfterRecall } from "./turnCache";
import { loadLastTurn, rememberLastTurn } from "./turnLog";
import { loadWatched, rememberWatched, watchRecord } from "./turnWatch";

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

describe("turn stats after recall", () => {
  it("clears displayed and persisted turn state before rereading after success", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const turn = { ms: 10_000, activeMs: 8_000, tokens: 100, model: "model" };
    const otherTurn = { ms: 20_000, activeMs: 16_000, tokens: 200, model: "other" };
    const watched = watchRecord(10_000, "text", 8_000);
    const otherWatched = watchRecord(20_000, "text", 16_000);
    if (watched === null || otherWatched === null) throw new Error("expected timed records");
    rememberLastTurn("pi", "session-a", turn);
    rememberLastTurn("pi", "session-b", otherTurn);
    rememberLastTurn("claude", "session-a", otherTurn);
    rememberWatched("pi", "session-a", watched);
    rememberWatched("pi", "session-b", otherWatched);
    rememberWatched("claude", "session-a", otherWatched);
    let stats = [turn];
    let remembered = turn;
    const events: string[] = [];

    clearTurnStatsAfterRecall(true, "pi", "session-a", () => {
      stats = [];
      remembered = null as never;
      events.push("clear-display");
    }, () => {
      expect(stats).toEqual([]);
      expect(remembered).toBeNull();
      expect(loadLastTurn("pi", "session-a")).toBeNull();
      expect(loadWatched("pi", "session-a")).toBeNull();
      expect(loadLastTurn("pi", "session-b")).toEqual(otherTurn);
      expect(loadLastTurn("claude", "session-a")).toEqual(otherTurn);
      expect(loadWatched("pi", "session-b")).toEqual(otherWatched);
      expect(loadWatched("claude", "session-a")).toEqual(otherWatched);
      events.push("reload");
    });

    expect(events).toEqual(["clear-display", "reload"]);
  });

  it("preserves displayed and persisted turn state when recall fails", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const turn = { ms: 10_000, activeMs: 8_000, tokens: 100, model: "model" };
    const watched = watchRecord(10_000, "text", 8_000);
    if (watched === null) throw new Error("expected timed record");
    rememberLastTurn("pi", "session-a", turn);
    rememberWatched("pi", "session-a", watched);
    const clearDisplay = vi.fn();
    const reload = vi.fn();

    clearTurnStatsAfterRecall(false, "pi", "session-a", clearDisplay, reload);

    expect(clearDisplay).not.toHaveBeenCalled();
    expect(reload).not.toHaveBeenCalled();
    expect(loadLastTurn("pi", "session-a")).toEqual(turn);
    expect(loadWatched("pi", "session-a")).toEqual(watched);
  });

  it("clears the current display before reload can observe persisted state", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const turn = { ms: 10_000, activeMs: 8_000, tokens: 100, model: "model" };
    rememberLastTurn("pi", "session-a", turn);
    const watched = watchRecord(10_000, "text", 8_000);
    if (watched === null) throw new Error("expected timed record");
    rememberWatched("pi", "session-a", watched);
    let displayed = true;
    clearTurnStatsAfterRecall(true, "pi", "session-a", () => {
      displayed = false;
    }, () => {
      expect(displayed).toBe(false);
      expect(loadLastTurn("pi", "session-a")).toBeNull();
      expect(loadWatched("pi", "session-a")).toBeNull();
    });
  });
});
