import { describe, expect, it } from "vitest";
import type { TranscriptQuestion } from "./density";
import { dotScale, resolveActiveQuestionLine } from "./questionRail";

function makeQuestions(indices: number[]): TranscriptQuestion[] {
  return indices.map((index, line) => ({
    key: `q${line}`,
    index,
    text: `Question ${line + 1}`,
  }));
}

describe("dotScale", () => {
  it("peaks at the active dot and tapers down to the floor", () => {
    expect(dotScale(0)).toBe(1);
    expect(dotScale(1)).toBe(0.85);
    expect(dotScale(2)).toBe(0.7);
    expect(dotScale(3)).toBe(0.55);
    expect(dotScale(4)).toBe(0.4);
    expect(dotScale(5)).toBe(0.35);
    expect(dotScale(12)).toBe(0.35);
  });
});

describe("resolveActiveQuestionLine", () => {
  it("returns -1 when there are no questions", () => {
    expect(
      resolveActiveQuestionLine({
        questions: [],
        items: [],
        scrollTop: 0,
        clientHeight: 400,
        scrollHeight: 400,
        pinnedKey: null,
      }),
    ).toBe(-1);
  });

  it("keeps a top-aligned jumped question active even when later questions also fit in view", () => {
    const questions = makeQuestions([0, 4, 8]);
    const items = [
      { index: 3, start: 180, end: 210 },
      { index: 4, start: 210, end: 290 },
      { index: 5, start: 290, end: 420 },
      { index: 8, start: 420, end: 490 },
    ];
    expect(
      resolveActiveQuestionLine({
        questions,
        items,
        scrollTop: 205,
        clientHeight: 350,
        scrollHeight: 1200,
        pinnedKey: null,
      }),
    ).toBe(1);
  });

  it("selects the latest question when scrolled to the bottom", () => {
    const questions = makeQuestions([0, 5, 10]);
    const items = [
      { index: 6, start: 600, end: 760 },
      { index: 10, start: 760, end: 840 },
      { index: 11, start: 840, end: 1000 },
    ];
    expect(
      resolveActiveQuestionLine({
        questions,
        items,
        scrollTop: 600,
        clientHeight: 400,
        scrollHeight: 1000,
        pinnedKey: null,
      }),
    ).toBe(2);
  });

  it("honors a pinned jump target inside the clamped bottom viewport until cleared", () => {
    const questions = makeQuestions([0, 5, 10]);
    const items = [
      { index: 5, start: 700, end: 760 },
      { index: 10, start: 840, end: 900 },
    ];
    expect(
      resolveActiveQuestionLine({
        questions,
        items,
        scrollTop: 600,
        clientHeight: 400,
        scrollHeight: 1000,
        pinnedKey: "q1",
      }),
    ).toBe(1);
  });

  it("clamps to the first question when scrolled above it", () => {
    const questions = makeQuestions([3, 8]);
    const items = [
      { index: 0, start: 0, end: 80 },
      { index: 1, start: 80, end: 160 },
    ];
    expect(
      resolveActiveQuestionLine({
        questions,
        items,
        scrollTop: 0,
        clientHeight: 400,
        scrollHeight: 1200,
        pinnedKey: null,
      }),
    ).toBe(0);
  });
});
