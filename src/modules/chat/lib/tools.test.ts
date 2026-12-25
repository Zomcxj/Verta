import { describe, expect, it } from "vitest";
import { canOpenInChat } from "./tools";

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
