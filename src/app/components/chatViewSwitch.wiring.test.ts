import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";

/**
 * The switch reads the rules from `viewMode.ts`, and those rules are what made a chat tab
 * impossible to leave. Read as text, the way the other wiring tests read this repository: there is
 * no component rendering here, and the question is which guard the handler asks.
 */
const app = readFileSync(new URL("../App.tsx", import.meta.url), "utf8");
const rules = readFileSync(
  new URL("../../modules/chat/lib/viewMode.ts", import.meta.url),
  "utf8",
);
const stack = readFileSync(
  new URL("../../modules/chat/ChatStack.tsx", import.meta.url),
  "utf8",
);

describe("the chat tab's view switch", () => {
  it("asks the rule module rather than testing the tab itself", () => {
    expect(app).toContain("blockedReason({ streaming: tab.streaming === true }, target)");
    expect(app).toContain("nextView(tab.view)");
  });

  it("never refuses to come back to the transcript", () => {
    // Reported as "切到终端就切不回来了". The switch back was refused while the pane had a
    // foreground process, which is every moment the resumed agent is running, so the reader could
    // not leave the terminal until they killed it. `canSwitchToChat` takes no argument now: there
    // is no terminal state that can block the transcript.
    expect(rules).toMatch(/export function canSwitchToChat\(\): boolean \{\s*return true;/);
    expect(app).not.toContain("canSwitchToChat(");
    expect(app).not.toMatch(/leafHasForegroundProcess/);
  });

  it("draws one surface at a time, and hides the pane behind the transcript", () => {
    expect(stack).toContain('tab.id === activeId && tab.view !== "terminal"');
  });
});