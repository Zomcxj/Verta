import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * Which directory the status bar and the pane's input bar stand in. Read as text: the answer is
 * the order of two checks in one effect, and there is no component rendering here.
 */
const app = readFileSync(new URL("../App.tsx", import.meta.url), "utf8");

function cwdEffect(): string {
  const start = app.indexOf("const [chatCwd, setChatCwd]");
  expect(start).toBeGreaterThan(-1);
  return app.slice(start, app.indexOf("}, [chatTabSession, chatTabCwd, chatTabTool]);", start));
}

describe("the directory a chat tab stands in", () => {
  it("takes the tab's own directory for every tool, not only opencode", () => {
    // Reported as "panel下的路径又不显示了": a claude or pi tab carries its directory, but the pane
    // dropped it unless the tool was opencode - so the bar said 没有目录 with the path right there.
    const effect = cwdEffect();
    const tabPath = effect.indexOf("setChatCwd(chatTabCwd)");
    const opencodeOnly = effect.indexOf('chatTabTool !== "opencode"');
    expect(tabPath).toBeGreaterThan(-1);
    expect(opencodeOnly).toBeGreaterThan(-1);
    expect(tabPath).toBeLessThan(opencodeOnly);
  });

  it("asks the service only when an opencode tab has no directory of its own", () => {
    const effect = cwdEffect();
    expect(effect).toContain(".chatDirectory(chatTabSession)");
    expect(effect.indexOf("chatDirectory")).toBeGreaterThan(
      effect.indexOf('chatTabTool !== "opencode"'),
    );
  });
});