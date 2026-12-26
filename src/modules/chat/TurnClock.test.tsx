import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BREWING, BREWING_EVERY_MS, TurnClock } from "./TurnClock";

/** The phrase the line says, which is everything before the ellipsis. */
function phraseOf(html: string): string {
  const text = html.replace(/<[^>]*>/g, "");
  return text.slice(0, text.indexOf("…"));
}

describe("the line under a running turn", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("counts from the turn's own start, not from the epoch", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-26T12:00:00Z"));
    const out = renderToString(
      createElement(TurnClock, { startedAt: Date.now() - 12_300, brewing: 0 }),
    );
    expect(out).toContain("data-chat-turn-clock");
    expect(out).toContain("12.3s");
  });

  it("reads as no time at all until the run's start is recorded", () => {
    // `startedAt` is null between the pane mounting and the first event of the run; counting from
    // the epoch would print a figure of several decades.
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-26T12:00:00Z"));
    const out = renderToString(
      createElement(TurnClock, { startedAt: null, brewing: 0 }),
    );
    expect(out).toContain("0.0s");
  });

  it("moves the phrase on every quarter of a minute, starting from the turn's own one", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-26T12:00:00Z"));
    const now = Date.now();
    const at = (elapsed: number, brewing = 0) =>
      phraseOf(
        renderToString(
          createElement(TurnClock, { startedAt: now - elapsed, brewing }),
        ),
      );
    expect(at(0)).toBe(at(BREWING_EVERY_MS - 1));
    expect(at(BREWING_EVERY_MS)).not.toBe(at(0));
    // The start offset picks the phrase the turn opens on, so two turns in a row do not say the
    // same thing while they wait.
    expect(at(0, 1)).not.toBe(at(0, 0));
    // And the cycle wraps rather than running off the end of the list.
    expect(at(BREWING_EVERY_MS * BREWING.length)).toBe(at(0));
  });
});
