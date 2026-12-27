import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");
const app = readFileSync(new URL("../../app/App.tsx", import.meta.url), "utf8");
const settings = readFileSync(new URL("./SessionSettings.tsx", import.meta.url), "utf8");

describe("Codex panel routing", () => {
  it("uses its own transport and never subscribes a Codex UUID to OpenCode", () => {
    expect(pane).toContain("native.codexSend(");
    expect(pane).toContain("native.codexInterrupt(");
    expect(pane).toContain('if (tab.tool !== "opencode") return;');
  });

  it("does not eagerly start a second writer behind the panel", () => {
    expect(app).toContain('if (!session.cwd || session.tool === "codex") return;');
    expect(app).toContain('if (tab.tool === "codex") return;');
    expect(app).toContain("await native.codexClose(tab.sessionId)");
    expect(app).toContain("stop: native.ptyCodexHandoff");
  });

  it("mounts the session settings its composer needs, whatever the tool", () => {
    // A real Codex session read its history but showed only disabled placeholder controls: the
    // composer was handed no settings because the mount listed claude, opencode and pi, and
    // SessionSettings already answers for codex. A chat tab's tool is one of CHAT_TOOLS, so a list
    // here can only fall behind that one: the mount is not gated on the tool at all.
    const start = pane.indexOf("settingsElement = useMemo(");
    expect(start).toBeGreaterThan(-1);
    const mount = pane.slice(start, pane.indexOf("/>", start));
    expect(mount).toContain("<SessionSettings");
    expect(mount).toContain("tool={tab.tool}");
    expect(mount).not.toContain("tab.tool ===");
    // The element is built once per input change and handed to the memoised composer, so a
    // streaming answer does not re-render the pickers on every delta.
    expect(pane).toContain("settings={settingsElement}");
    // Codex has its own branch in the shared settings, which is what the mount now reaches.
    expect(settings).toContain('tool === "codex" ?');
  });
});
