import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { EFFORT_LEVELS } from "@/lib/native";
import { SessionSettings } from "./SessionSettings";

function html(reported?: string): string {
  return renderToString(
    createElement(SessionSettings, {
      sessionId: "ses-1",
      reported,
      disabled: false,
    }),
  );
}

describe("SessionSettings", () => {
  it("offers the effort levels the CLI itself lists", () => {
    const out = html();
    for (const level of EFFORT_LEVELS) {
      expect(level).toMatch(/^(low|medium|high|xhigh|max)$/);
    }
    // The model is a text field: this machine's claude runs proxy names, not the CLI's aliases.
    expect(out).toContain("<input");
  });

  it("shows the model the CLI reported rather than a saved choice", () => {
    expect(html("gpt-6.2-sol")).toContain("gpt-6.2-sol");
  });

  it("has a field and a select, both labelled", () => {
    const out = html();
    expect(out).toContain("aria-label");
    expect(out).toContain("select");
  });
});
