import type { ConversationBlock, TurnStat } from "@/lib/native";
import { describe, expect, it } from "vitest";
import type { TranscriptItem } from "./density";
import { pairTurns, rememberedMatches, turnEnds, type TurnEnd } from "./turnLog";

function stat(atMs: number, overrides: Partial<TurnStat> = {}): TurnStat {
  return { atMs, ms: 5_000, activeMs: 4_000, tokens: 100, model: "glm-5.3-flash", ...overrides };
}

/** A turn the reader opened at `fromMs` and closed at `atMs`; null start means the page begins inside it. */
function end(index: number, fromMs: number | null, atMs: number): TurnEnd {
  return { index, fromMs, atMs, answer: `answer ${index}` };
}

describe("pairing a turn with what it came to", () => {
  it("keeps a completion rounded to whole seconds under the answer whose row closes it", () => {
    // Reported from a live Codex session: the saved completion is a whole second, 764 ms before the
    // row that closes the turn, so it sits just before the next turn opens and the answer before
    // this one looked like its owner. The two replies then showed each other's numbers:
    // `12.9s · 158 tok/s` under the older reply and `46.5s · 201 tok/s` under the new one.
    const ends = [end(0, 1_797_056_378_000, 1_797_056_386_764), end(3, 1_797_060_424_007, 1_797_060_435_764)];
    const stats = [
      stat(1_797_056_386_000, { ms: 88_596, activeMs: 48_919, tokens: 10_574, model: "glm-5.3-flash" }),
      stat(1_797_060_435_000, { ms: 12_930, activeMs: 1_696, tokens: 268, model: "deepseek-v4.1-flash" }),
    ];
    const pairs = pairTurns(ends, stats);
    expect(pairs.get(0)?.model).toBe("glm-5.3-flash");
    expect(pairs.get(0)?.tokens).toBe(10_574);
    expect(pairs.get(3)?.model).toBe("deepseek-v4.1-flash");
    expect(pairs.get(3)?.tokens).toBe(268);
  });

  it("gives each turn the stat that was stamped inside it, not the one in the same position", () => {
    // Reported from a live session: clicking the same tab twice showed `2.4s` and then
    // `3m 44s · 113 tok/s` under one answer. The two lists are not the same length - a recalled
    // turn and a turn still running on screen leave stats behind - so pairing by position slid
    // every line one turn out of step and put one answer's numbers under the next one.
    const ends = [end(0, 500, 1_000), end(4, 15_000, 20_000), end(9, 800_000, 900_000)];
    const stats = [stat(1_000), stat(20_000), stat(500_000), stat(900_000)];
    const pairs = pairTurns(ends, stats);
    expect(pairs.get(0)?.atMs).toBe(1_000);
    expect(pairs.get(4)?.atMs).toBe(20_000);
    expect(pairs.get(9)?.atMs).toBe(900_000);
  });

  it("puts a stat under a turn whose last row a long tool wrote much later", () => {
    // The stat is stamped when the model finished; the row that closes the turn is the tool call
    // that followed it, written minutes later. The next turn's start, not this turn's row, is what
    // bounds the search, so the stat stays with its own answer and the next one keeps its own.
    const ends = [end(2, 200_000, 1_500_000), end(9, 1_800_000, 2_400_000)];
    const stats = [stat(900_000), stat(1_900_000)];
    const pairs = pairTurns(ends, stats);
    expect(pairs.get(2)?.atMs).toBe(900_000);
    expect(pairs.get(9)?.atMs).toBe(1_900_000);
  });

  it("leaves a turn with no line when its own stat was never stamped", () => {
    // A turn cut short writes a row and no assistant message, so no stat: it must borrow nothing.
    const ends = [end(1, 1_000, 10_000), end(5, 30_000, 60_000), end(9, 90_000, 120_000)];
    const pairs = pairTurns(ends, [stat(10_000), stat(120_000)]);
    expect([...pairs.keys()].sort((a, b) => a - b)).toEqual([1, 9]);
    expect(pairs.has(5)).toBe(false);
  });

  it("refuses a pairing a day apart rather than putting numbers under the wrong answer", () => {
    const ends = [end(1, 500, 1_000)];
    expect(pairTurns(ends, [stat(1_000 + 48 * 60 * 60 * 1000)]).size).toBe(0);
  });

  it("does not take the stat of a recalled turn that sits between two answers", () => {
    // The recalled turn left a stat but no row: both answers keep their own and the middle stamp
    // goes to nobody.
    const ends = [end(0, 500, 1_000), end(5, 7_000, 9_000)];
    const stats = [stat(1_000), stat(5_000), stat(8_000)];
    const pairs = pairTurns(ends, stats);
    expect(pairs.get(0)?.atMs).toBe(1_000);
    expect(pairs.get(5)?.atMs).toBe(8_000);
  });

  it("leaves a turn blank rather than borrow a stat stamped after it ends", () => {
    // The middle turn never got a stat. The one stamped after its last row belongs to the turn
    // whose start the page does not show, so nothing may be put under the middle answer.
    const ends = [end(0, 500, 1_000), end(5, 7_000, 9_000)];
    const pairs = pairTurns(ends, [stat(5_000), stat(8_000)]);
    expect(pairs.has(0)).toBe(false);
    expect(pairs.get(5)?.atMs).toBe(8_000);
  });

  it("keeps two turns that end in the same second apart", () => {
    // A quick exchange: both rows carry the same whole second, so only the start of the next turn
    // says where the first one stopped.
    const ends = [
      { ...end(1, 400, 1_000), turnId: "turn-a" },
      { ...end(3, 900, 1_000), turnId: "turn-b" },
    ];
    const pairs = pairTurns(ends, [stat(800, { turnId: "turn-a" }), stat(1_000, { turnId: "turn-b" })]);
    expect(pairs.get(1)?.atMs).toBe(800);
    expect(pairs.get(3)?.atMs).toBe(1_000);
  });

  it("leaves a stamp blank when overlapping turn intervals could both own it", () => {
    const ends = [end(0, 1_000, 5_000), end(1, 4_500, 9_000)];
    expect(pairTurns(ends, [stat(4_800)]).size).toBe(0);
  });

  it("does not assign an exact endpoint shared with an earlier overlapping turn", () => {
    const ends = [end(0, 1_000, 5_000), end(1, 4_500, 4_800)];
    expect(pairTurns(ends, [stat(4_800)]).size).toBe(0);
  });

  it("pairs Codex turns by turn identity when timestamps overlap", () => {
    const ends = [
      { ...end(0, 1_000, 5_000), turnId: "codex-turn-a" },
      { ...end(1, 4_500, 4_800), turnId: "codex-turn-b" },
    ];
    const stats = [
      stat(4_800, { turnId: "codex-turn-b" }),
      stat(4_900, { turnId: "codex-turn-a" }),
    ];
    const pairs = pairTurns(ends, stats);
    expect(pairs.get(0)?.atMs).toBe(4_900);
    expect(pairs.get(1)?.atMs).toBe(4_800);
  });

  it("joins a Codex transcript turn to its matching stat through block turn IDs", () => {
    const items = [
      row({ ...block("u-a", "user", "text", 1_000, "first"), turnId: "turn-a" }),
      row({ ...block("a-a", "assistant", "text", 5_000, "answer A"), turnId: "turn-a" }),
      row({ ...block("u-b", "user", "text", 4_500, "second"), turnId: "turn-b" }),
      row({ ...block("a-b", "assistant", "text", 4_800, "answer B"), turnId: "turn-b" }),
    ];
    const ends = turnEnds(items, false);
    const pairs = pairTurns(ends, [
      stat(4_800, { turnId: "turn-b" }),
      stat(4_900, { turnId: "turn-a" }),
    ]);
    expect(ends.map(({ turnId }) => turnId)).toEqual(["turn-a", "turn-b"]);
    expect(pairs.get(1)?.atMs).toBe(4_900);
    expect(pairs.get(3)?.atMs).toBe(4_800);
  });

  it("does not attribute an opening ID when the closing row belongs to another turn", () => {
    const items = [
      row({ ...block("u", "user", "text", 1_000, "question"), turnId: "turn-a" }),
      row({ ...block("a", "assistant", "text", 2_000, "answer"), turnId: "turn-b" }),
      row({ ...block("u-next", "user", "text", 3_000, "next question"), turnId: "turn-c" }),
    ];
    expect(turnEnds(items, false)[0]?.turnId).toBeUndefined();
  });

  it("does not reuse one identity-matched stat for repeated transcript ends", () => {
    const ends = [
      { ...end(1, 1_000, 2_000), turnId: "same-turn" },
      { ...end(3, 2_100, 3_000), turnId: "same-turn" },
    ];
    expect(pairTurns(ends, [stat(2_000, { turnId: "same-turn" })]).size).toBe(0);
  });

  it("does not reorder the transcript by a delayed tool's completion", () => {
    const ends = [
      { ...end(1, 1_000, 12_000), turnId: "turn-a" },
      { ...end(3, 6_000, 8_000), turnId: "turn-b" },
    ];
    const pairs = pairTurns(ends, [stat(4_000, { turnId: "turn-a" }), stat(8_000, { turnId: "turn-b" })]);
    expect(pairs.get(1)?.atMs).toBe(4_000);
    expect(pairs.get(3)?.atMs).toBe(8_000);
  });

  it("leaves a turn blank when more than one stat could belong to it", () => {
    const ends = [end(1, 1_000, 5_000)];
    expect(pairTurns(ends, [stat(2_000), stat(4_000)]).size).toBe(0);
  });

  it("gives an answer with no loaded start no line rather than a neighbouring stat", () => {
    // The newest page starts with an answer whose question is not loaded, so its interval has no
    // floor: the stamps above the page and its own are indistinguishable to the pairing. It keeps
    // a blank line until the page carries the start, and the answer that has one keeps its own.
    const ends = [end(0, null, 900_000), end(4, 1_500_000, 1_800_000)];
    const stats = [stat(100_000), stat(900_000), stat(1_600_000)];
    const pairs = pairTurns(ends, stats);
    expect(pairs.has(0)).toBe(false);
    expect(pairs.get(4)?.atMs).toBe(1_600_000);
  });

  it("does not borrow a neighbouring stat for an unstarted answer whose own is missing", () => {
    // The same page, with the partial answer's stat never stamped: the nearest stamp left is the
    // turn above the page, and a blank line is the only honest answer.
    const ends = [end(0, null, 900_000), end(4, 1_500_000, 1_800_000)];
    const stats = [stat(100_000), stat(1_600_000)];
    const pairs = pairTurns(ends, stats);
    expect(pairs.has(0)).toBe(false);
    expect(pairs.get(4)?.atMs).toBe(1_600_000);
  });

  it("pairs nothing when the store has no stats yet", () => {
    expect(pairTurns([end(1, 500, 1_000)], []).size).toBe(0);
  });
});

describe("last-turn cache", () => {
  it("does not match an unanchored cached reading to a newer turn", () => {
    const newest = end(4, 20_000, 30_000);
    expect(rememberedMatches({ ms: 10_000, activeMs: 8_000, tokens: 100, model: "model" }, newest)).toBe(false);
  });

  it("matches a cached reading only through its exact endpoint or turn ID", () => {
    const newest = { ...end(4, 20_000, 30_000), turnId: "turn-b" };
    expect(rememberedMatches({ ms: 10_000, activeMs: 8_000, tokens: 100, model: "model", atMs: 30_000, turnId: "turn-b" }, newest)).toBe(true);
    expect(rememberedMatches({ ms: 10_000, activeMs: 8_000, tokens: 100, model: "model", atMs: 30_000, turnId: "turn-a" }, newest)).toBe(false);
    expect(rememberedMatches({ ms: 10_000, activeMs: 8_000, tokens: 100, model: "model", atMs: 30_000 }, { ...end(4, 20_000, 30_000) })).toBe(true);
    expect(rememberedMatches({ ms: 10_000, activeMs: 8_000, tokens: 100, model: "model", atMs: 29_999 }, { ...end(4, 20_000, 30_000) })).toBe(false);
  });
});

function block(
  id: string,
  role: string,
  kind: ConversationBlock["kind"],
  atMs: number,
  text: string | null,
): ConversationBlock {
  return { id, role, kind, atMs, text, tool: null, raw: null };
}

function row(item: ConversationBlock): TranscriptItem {
  return { kind: "block", key: item.id, block: item };
}

describe("where a turn begins and ends", () => {
  it("carries a Codex turn ID from its opening and ending transcript blocks", () => {
    const items = [
      row({ ...block("u1", "user", "text", 1_000, "question"), turnId: "codex-1" }),
      row({ ...block("a1", "assistant", "text", 2_000, "answer"), turnId: "codex-1" }),
    ];
    expect(turnEnds(items, false)[0]?.turnId).toBe("codex-1");
  });

  it("opens a turn only at a message the reader typed, not at a receipt or a file", () => {
    // The boundary is what pairTurns builds its interval from, so a question card's answer and a
    // file must stay inside the turn the agent is answering: opening one there would put a second
    // start between the stat and its own answer.
    const items: TranscriptItem[] = [
      row(block("u1", "user", "text", 1_000, "first question")),
      row(block("a1", "assistant", "text", 5_000, "first answer")),
      row(block("q1", "user", "question-answer", 6_000, "allow")),
      row(block("a2", "assistant", "text", 9_000, "second answer")),
      row(block("f1", "user", "file", 12_000, "notes.md (text/markdown)")),
      {
        kind: "machinery",
        key: "m1",
        tools: [{ name: "shell", count: 1 }],
        thoughts: 1,
        blocks: [block("r1", "assistant", "reasoning", 15_000, "thinking")],
      },
      row(block("a3", "assistant", "text", 18_000, "third answer")),
      row(block("u2", "user", "text", 20_000, "second question")),
      row(block("a4", "assistant", "text", 25_000, "fourth answer")),
    ];
    const ends = turnEnds(items, false);
    expect(ends).toHaveLength(2);
    expect(ends[0]).toMatchObject({
      index: 6,
      fromMs: 1_000,
      atMs: 18_000,
      answer: "first answer\n\nsecond answer\n\nthird answer",
    });
    expect(ends[1]).toMatchObject({ index: 8, fromMs: 20_000, atMs: 25_000, answer: "fourth answer" });
  });

  it("leaves the newest turn open while it is still running", () => {
    const items = [
      row(block("u1", "user", "text", 1_000, "first question")),
      row(block("a1", "assistant", "text", 5_000, "first answer")),
      row(block("u2", "user", "text", 20_000, "second question")),
      row(block("a2", "assistant", "text", 25_000, "still writing")),
    ];
    expect(turnEnds(items, true)).toHaveLength(1);
    expect(turnEnds(items, true)[0]?.fromMs).toBe(1_000);
  });

  it("reports no start for a page that begins with an answer", () => {
    const items = [
      row(block("a1", "assistant", "text", 5_000, "answer without its question")),
      row(block("u2", "user", "text", 20_000, "next question")),
      row(block("a2", "assistant", "text", 25_000, "next answer")),
    ];
    const ends = turnEnds(items, false);
    expect(ends[0]).toMatchObject({ index: 0, fromMs: null });
    expect(ends[1]).toMatchObject({ index: 2, fromMs: 20_000 });
  });
});
