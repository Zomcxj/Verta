import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * A panel-only tool has no terminal, so no path may allocate a PTY for it.
 *
 * Read as text, the way the other wiring tests in this directory do: this repository renders no
 * components. Each assertion names the file and the guard that closes one door; a door that is
 * opened again by a later edit turns this red before it reaches a user.
 */
const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");

describe("panel-only tools never reach a terminal", () => {
  it("opens a dsh row in the chat pane instead of planning a shell command", () => {
    const app = read("../../app/App.tsx");
    expect(app).toContain("canUseTerminal(session.tool)");
    expect(app).toContain("handleOpenChat(session);");
  });

  it("guards the preload, the pane attach, the restart and the view switch", () => {
    const app = read("../../app/App.tsx");
    expect(app).toContain("if (!canUseTerminal(tab.tool)) return;");
    expect(app).toContain('if (!canUseTerminal(tab.tool)) throw new Error(t("chat.terminalUnavailable"));');
  });

  it("refuses to attach or restart a PTY pane on a panel-only tab", () => {
    const tabs = read("../tabs/lib/useTabs.ts");
    expect(tabs).toContain("if (!canUseTerminal(tab.tool)) return null;");
  });

  it("hides the terminal switch in the tab menu", () => {
    const chip = read("../tabs/TabChip.tsx");
    expect(chip).toContain("isChatTool(agent) && canUseTerminal(agent)");
  });

  it("draws one panel action for a panel-only row, not a dead CLI action", () => {
    const list = read("../launcher/components/SessionList.tsx");
    expect(list).toContain("const panelOnly = isChatTool(session.tool) && !canUseTerminal(session.tool);");
  });

  it("gives a tool with no settings controls none, not opencode's", () => {
    // The last branch used to be the opencode fallback, so any new tool landed in another agent's
    // pickers. The branch is explicit now and this pins it.
    const settings = read("./SessionSettings.tsx");
    expect(settings).toContain(') : tool === "opencode" ? (');
  });
});
