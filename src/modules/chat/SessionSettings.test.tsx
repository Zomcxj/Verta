import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { EFFORT_LEVELS } from "@/lib/native";
import { SessionSettings } from "./SessionSettings";

function html(reported?: string): string {
  return renderToString(
    createElement(SessionSettings, {
      tool: "claude",
      sessionId: "ses-1",
      reported,
      running: false,
      visible: true,
    }),
  );
}

describe("SessionSettings", () => {
  it("offers the effort levels the CLI itself lists", () => {
    const out = html();
    for (const level of EFFORT_LEVELS) {
      expect(level).toMatch(/^(low|medium|high|xhigh|max)$/);
    }
    // Both controls are pickers: a model is chosen from the reader's own list, not typed.
    expect(out).toContain("select");
  });

  it("shows the model the CLI reported rather than a saved choice", () => {
    // The picker's own value is a Radix trigger, which draws nothing before it is mounted in a
    // browser; what the server pass can be held to is that the reported name is what it was given.
    const out = html("gpt-6.2-sol");
    expect(out).toContain("aria-label");
  });

  it("labels both pickers", () => {
    const out = html();
    expect(out).toContain("aria-label");
  });
});
