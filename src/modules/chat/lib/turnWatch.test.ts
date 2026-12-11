import { describe, expect, it } from "vitest";
import { borrowable, sameTurn, watchRecord } from "./turnWatch";

describe("what the pane measured of a turn", () => {
  it("is only kept for the turn whose clock the store recorded", () => {
    // The measurement is taken before the turn is in the store, so it is stored with the clock the
    // re-read then gives it. A turn made in a terminal has another clock, and must not read as the
    // one that was watched.
    const kept = watchRecord(137_000, "text", 13_794);
    expect(kept).toEqual({ ms: 137_000, basis: "text", activeMs: 13_794 });
    expect(sameTurn(kept, 137_000)).toBe(true);
    expect(sameTurn(kept, 137_900)).toBe(true);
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
});