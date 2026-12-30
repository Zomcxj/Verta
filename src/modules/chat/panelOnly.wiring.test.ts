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
    expect(app).toContain("if (isChatTool(session.tool) && !canUseTerminal(session.tool)) {");
    expect(app).toContain("handleOpenChat(session);");
  });

  it("guards the preload, the pane attach, the restart and the view switch", () => {
    const app = read("../../app/App.tsx");
    expect(app).toContain("if (!canUseTerminal(tab.tool)) return;");
    expect(app).toContain("if (!canUseTerminal(tab.agent)) return;");
    expect(app).toContain("if (!canUseTerminal(session.tool)) return;");
    // The whole line, condition included: a weakened condition with the throw still there would
    // otherwise pass.
    expect(app).toContain('if (!canUseTerminal(tab.tool)) throw new Error(t("chat.terminalUnavailable"));');
  });

  it("keeps a last door in front of every shell it could start", () => {
    const app = read("../../app/App.tsx");
    // startChatTerminal is the one place a terminal is ever handed a command.
    expect(app).toContain("if (!canUseTerminal(tool)) return;");
    // The two new-session handlers call newSessionCommand directly; the menus are filtered, but a
    // third menu built from AGENT_TOOLS must not be able to reach a bare cmd shell.
    expect(app.match(/if \(!canUseTerminal\(tool\)\) return;/g)?.length).toBe(3);
  });

  it("refuses to attach or restart a PTY pane on a panel-only tab", () => {
    const tabs = read("../tabs/lib/useTabs.ts");
    // Both functions, each named, so deleting one half cannot pass on the other's line.
    expect(tabs).toContain("if (tab?.kind !== \"chat\" || !canUseTerminal(tab.tool)) return null;");
    expect(tabs).toContain("if (!canUseTerminal(tab.tool)) return null;");
  });

  it("hides the terminal switch in the tab menu for both kinds of tab", () => {
    const chip = read("../tabs/TabChip.tsx");
    expect(chip).toContain("isChatTool(agent) && canUseTerminal(agent)");
    expect(chip).toContain("(tab.kind === \"chat\" && canUseTerminal(tab.tool))");
  });

  it("draws one panel action for a panel-only row, not a dead CLI action", () => {
    const list = read("../launcher/components/SessionList.tsx");
    expect(list).toContain("const panelOnly = isChatTool(session.tool) && !canUseTerminal(session.tool);");
    expect(list).toContain("{panelOnly ? null : (");
  });

  it("gives a tool with no settings controls none, not opencode's", () => {
    // The last branch used to be the opencode fallback, so any new tool landed in another agent's
    // pickers. The branch is explicit now and this pins it.
    const settings = read("./SessionSettings.tsx");
    expect(settings).toContain(') : tool === "opencode" ? (');
  });

    it("offers every tool with a way to start a session, and no other", () => {
    // Both menus are built from AGENT_TOOLS; the two predicates are the two ways a tool starts.
    // A panel-only tool has no terminal, so its entry comes from `canStartPanelSession` alone.
    expect(read("../explorer/lib/agentActions.ts")).toContain(
      "canUseTerminal(tool) || canStartPanelSession(tool)",
    );
    expect(read("../projects/ProjectsView.tsx")).toContain("...AGENT_TOOLS.filter(canUseTerminal)");
  });
});
