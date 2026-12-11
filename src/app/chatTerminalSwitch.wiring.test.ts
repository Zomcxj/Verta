import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");

function callbackBody(name: string): string {
  const start = app.indexOf(`const ${name} = useCallback(`);
  expect(start, `${name} is gone`).toBeGreaterThan(-1);
  const end = app.indexOf("  );", start);
  expect(end, `${name}'s body cannot be read`).toBeGreaterThan(start);
  return app.slice(start, end);
}

describe("chat to terminal switches", () => {
  it("resumes every chat-capable agent and leaves the pane's own process running", () => {
    const toggle = callbackBody("toggleChatView");
    expect(toggle).not.toContain("chat.terminalUnsupported");
    expect(toggle).toContain("planSessionResume(tab.tool");
    // The pane's process holds the background work - shells and subagents - so switching the view
    // must not end it. Closing it here is what killed a running subagent and had the terminal's own
    // CLI record it as "didn't finish before the previous session ended".
    expect(toggle).not.toContain("claudeClose");
    expect(toggle).not.toContain("piClose");
  });
});
