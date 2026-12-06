import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { QuestionRail } from "./QuestionRail";
import type { TranscriptQuestion } from "./lib/density";

function questions(count: number): TranscriptQuestion[] {
  return Array.from({ length: count }, (_, index) => ({
    key: `q${index}`,
    index: index * 2,
    text: `question ${index + 1}`,
  }));
}

function html(
  count: number,
  activeLine: number,
  initialExpanded = false,
) {
  return renderToString(
    createElement(QuestionRail, {
      questions: questions(count),
      activeLine,
      onJump: () => {},
      initialExpanded,
    }),
  );
}

describe("the question rail", () => {
  it("fits five rows in the collapsed scrollport without removing older questions", () => {
    const out = html(12, 0);
    expect(out).toContain('data-chat-question-rail="collapsed"');
    expect(out).toContain("max-height:50px");
    expect(out).toContain("overscroll-contain");
    expect(out.match(/height:10px/g)?.length).toBe(12);
  });

  it("scales the dots equally in both axes around the active question", () => {
    const out = html(4, 1);
    const scales = [...out.matchAll(/scale\(([\d.]+)\)/g)].map((match) =>
      Number(match[1]),
    );
    expect(scales).toEqual([0.85, 1, 0.85, 0.7]);
  });

  it("marks the active question dot", () => {
    const out = html(3, 2);
    expect(out.match(/data-chat-question-active=""/g)?.length).toBe(1);
    expect(out).toContain('aria-current="true"');
  });

  it("expands into a floating directory overlay with index numbers and counter", () => {
    const out = html(5, 2, true);
    expect(out).toContain('data-chat-question-rail="expanded"');
    expect(out).toContain("data-chat-question-toc");
    expect(out).toContain("verta-float verta-float-mask");
    expect(out).toContain("3 / 5");
    expect(out).toContain("question 1");
    expect(out).toContain("question 5");
    expect(out.match(/data-chat-question=""/g)?.length).toBe(5);
    expect(out.match(/data-chat-question-active=""/g)?.length).toBe(1);
  });
});
