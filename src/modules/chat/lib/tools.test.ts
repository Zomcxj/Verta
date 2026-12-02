import { describe, expect, it } from "vitest";
import { canOpenInChat } from "./tools";

describe("canOpenInChat", () => {
  it("offers a chat pane only for a session this machine can read", () => {
    expect(canOpenInChat({ tool: "opencode", distro: null })).toBe(true);
    expect(canOpenInChat({ tool: "claude", distro: null })).toBe(true);
  });

  it("refuses a session that lives in a distro", () => {
    // Its store and its service are inside the distro; this pane reads and sends to this machine.
    expect(canOpenInChat({ tool: "opencode", distro: "Ubuntu-22.04" })).toBe(
      false,
    );
    expect(canOpenInChat({ tool: "claude", distro: "Ubuntu-22.04" })).toBe(
      false,
    );
  });

  it("refuses a tool that keeps no transcript this app can read", () => {
    expect(canOpenInChat({ tool: "pi", distro: null })).toBe(false);
  });
});
