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
const surface = readFileSync(new URL("./WorkspaceSurface.tsx", import.meta.url), "utf8");
const chatPane = readFileSync(
  new URL("../../modules/chat/ChatPane.tsx", import.meta.url),
  "utf8",
);
const toggleButton = readFileSync(
  new URL("../../modules/chat/components/ChatViewToggle.tsx", import.meta.url),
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

  it("keeps the way back on every chat tab, including Pi's terminal view", () => {
    // Reported as "pi 从终端切到面板再切到终端，切换按钮就消失了": the button was deliberately
    // hidden for Pi, so the second terminal switch had no way back.
    expect(surface).toContain('activeTab?.kind === "chat" && activeTab.view === "terminal"');
    expect(surface).not.toContain('activeTab.tool !== "pi"');
  });

  it("puts the tool-hide control before the view switch, matching the terminal overlay", () => {
    const headerStart = chatPane.indexOf('<div className="flex shrink-0 items-center gap-2');
    const header = chatPane.slice(headerStart, headerStart + 1200);
    expect(header.indexOf("data-chat-density")).toBeLessThan(
      header.indexOf("<ChatViewToggle"),
    );
    expect(header).toContain("-mr-1");
  });

  it("draws the terminal overlay switch at the same height and colour as the header one", () => {
    expect(surface).toContain("absolute right-2 top-1.5 z-10 flex");
    expect(toggleButton).toContain("text-muted-foreground");
    expect(toggleButton).toContain("h-[18px]");
    expect(toggleButton).toContain("font-mono");
  });

  it("keeps every control in the header corner the same height", () => {
    // Reported as "右上角的几个按钮高度要同步": the density button was sized by its padding and
    // the switch by a fixed height, so the pair sat a couple of pixels apart.
    expect(chatPane).toContain("data-chat-density={density}");
    expect(chatPane).toContain("h-[18px] shrink-0 items-center justify-center rounded border");
    expect(toggleButton).toContain("h-[18px]");
  });
});
