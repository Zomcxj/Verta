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
  it("resumes every chat-capable agent, closing its own in-app process first", () => {
    const toggle = callbackBody("toggleChatView");
    expect(toggle).not.toContain("chat.terminalUnsupported");
    expect(toggle).toContain("planSessionResume(tab.tool");
    expect(toggle).toContain("native.claudeClose(tab.sessionId)");
    expect(toggle).toContain("native.piClose(tab.sessionId)");
  });
});
