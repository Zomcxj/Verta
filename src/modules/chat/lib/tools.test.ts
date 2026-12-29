import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { PANEL_ONLY_TOOLS } from "@/modules/launcher/lib/tools";
import { canOpenInChat, canRecall, canUseTerminal, isChatTool } from "./tools";

describe("canOpenInChat", () => {
  it("offers local Codex threads and child threads without crossing environments", () => {
    expect(canOpenInChat({ tool: "codex", distro: null, parentId: null })).toBe(true);
    expect(canOpenInChat({ tool: "codex", distro: null, parentId: "parent" })).toBe(true);
    expect(canOpenInChat({ tool: "codex", distro: "Ubuntu", parentId: null })).toBe(false);
  });
  it("offers a chat pane only for a session this machine can read", () => {
    expect(canOpenInChat({ tool: "opencode", distro: null, parentId: null })).toBe(
      true,
    );
    expect(canOpenInChat({ tool: "claude", distro: null, parentId: null })).toBe(
      true,
    );
  });

  it("refuses a claude subagent, whose id is an agent id and not a session", () => {
    expect(
      canOpenInChat({ tool: "claude", distro: null, parentId: "agent-1" }),
    ).toBe(false);
    // An opencode child session is a real session id, so it stays readable and sendable.
    expect(
      canOpenInChat({ tool: "opencode", distro: null, parentId: "ses_parent" }),
    ).toBe(true);
  });

  it("refuses a session that lives in a distro", () => {
    // Its store and its service are inside the distro; this pane reads and sends to this machine.
    expect(
      canOpenInChat({
        tool: "opencode",
        distro: "Ubuntu-22.04",
        parentId: null,
      }),
    ).toBe(false);
    expect(
      canOpenInChat({ tool: "claude", distro: "Ubuntu-22.04", parentId: null }),
    ).toBe(false);
  });

  it("offers a local Pi session and refuses Pi sessions in a distro", () => {
    expect(canOpenInChat({ tool: "pi", distro: null, parentId: null })).toBe(true);
    expect(canOpenInChat({ tool: "pi", distro: "Ubuntu-22.04", parentId: null })).toBe(false);
  });
});

describe("panel-only tools", () => {
  it("reads a dsh transcript in the panel", () => {
    expect(isChatTool("dsh")).toBe(true);
    expect(canOpenInChat({ tool: "dsh", distro: null, parentId: null })).toBe(true);
  });

  it("reads a zcode transcript in the panel", () => {
    expect(isChatTool("zcode")).toBe(true);
    expect(canOpenInChat({ tool: "zcode", distro: null, parentId: null })).toBe(true);
  });

  it("refuses a zcode session in a distro", () => {
    expect(canOpenInChat({ tool: "zcode", distro: "Ubuntu-22.04", parentId: null })).toBe(
      false,
    );
  });

  it("refuses a dsh subagent, which session/resume rejects", () => {
    // `origin: "subagent"` in the log header is the real marker; the session list surfaces it as
    // parentId, which is what the row carries.
    expect(canOpenInChat({ tool: "dsh", distro: null, parentId: "parent-1" })).toBe(false);
    expect(canOpenInChat({ tool: "dsh", distro: "Ubuntu-22.04", parentId: null })).toBe(false);
  });

  it("offers a zcode subagent's transcript, and leaves the send refusal to the runtime", () => {
    // Its history opens as cold history; `zcode_open` refuses to attach and says why.
    expect(canOpenInChat({ tool: "zcode", distro: null, parentId: "parent-1" })).toBe(true);
  });

  it("gives dsh and zcode no terminal at all", () => {
    expect(canUseTerminal("dsh")).toBe(false);
    expect(canUseTerminal("zcode")).toBe(false);
  });

  it("keeps the terminal for the tools that have one", () => {
    for (const tool of ["opencode", "claude", "pi", "codex"]) {
      expect(canUseTerminal(tool)).toBe(true);
    }
  });

  it("hides recall for the two tools whose store cannot take a message back", () => {
    expect(canRecall("dsh")).toBe(false);
    expect(canRecall("zcode")).toBe(false);
    for (const tool of ["opencode", "claude", "pi", "codex"]) {
      expect(canRecall(tool)).toBe(true);
    }
  });

  it("keeps the panel-only list in the tool registry, not in this module", () => {
    // The launcher, projects and explorer modules build their menus from AGENT_TOOLS; a second
    // list here is how "open with dsh" survived. One list, one place.
    expect(PANEL_ONLY_TOOLS).toEqual(["zcode", "dsh"]);
    const source = readFileSync(new URL("./tools.ts", import.meta.url), "utf8");
    expect(source).not.toContain("PANEL_ONLY:");
    expect(source).not.toContain("const PANEL_ONLY");
  });
});
