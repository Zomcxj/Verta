import type { TurnStat } from "@/lib/native";
import { describe, expect, it } from "vitest";
import { pairTurns, type TurnEnd } from "./turnLog";

function stat(atMs: number, tokens = 100): TurnStat {
  return { atMs, ms: 5_000, activeMs: 4_000, tokens, model: "glm-5.3-flash" };
}

function end(index: number, atMs: number): TurnEnd {
  return { index, atMs, answer: `answer ${index}` };
}

describe("pairing a turn with what it came to", () => {
  it("puts each stat under its own turn even when the turn ended long after its message", () => {
    // Measured on this machine: a stat is stamped with the time the turn's message was created,
    // while the row it belongs under carries the time of the turn's last part - a shell that ran
    // for twelve minutes writes its part twelve minutes later. Matching by time within two minutes
    // left every tool-heavy turn without a line, which is what the pane showed: only the newest
    // turn, whose answer came straight out of the model, had one.
    const ends = [end(2, 1_000), end(9, 720_000), end(15, 1_440_000)];
    const stats = [stat(1_000), stat(20_000), stat(740_000)];
    const pairs = pairTurns(ends, stats);
    expect([...pairs.keys()].sort((a, b) => a - b)).toEqual([2, 9, 15]);
    expect(pairs.get(9)?.atMs).toBe(20_000);
    expect(pairs.get(15)?.atMs).toBe(740_000);
  });

  it("leaves a turn without a line when there is no stat for it", () => {
    // A page that reaches further back than the store's own list: the older turns are on screen
    // and the stats start later, so only the turns that have a stat get a line.
    const ends = [end(1, 1_000), end(5, 60_000), end(9, 120_000)];
    const pairs = pairTurns(ends, [stat(60_000), stat(120_000)]);
    expect([...pairs.keys()].sort((a, b) => a - b)).toEqual([5, 9]);
  });

  it("refuses a pairing half a day apart rather than putting numbers under the wrong answer", () => {
    const ends = [end(1, 1_000)];
    expect(pairTurns(ends, [stat(48 * 60 * 60 * 1000)]).size).toBe(0);
  });

  it("pairs nothing when the store has no stats yet", () => {
    expect(pairTurns([end(1, 1_000)], []).size).toBe(0);
  });
});
