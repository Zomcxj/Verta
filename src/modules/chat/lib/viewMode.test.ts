import { describe, expect, it } from "vitest";
import {
  blockedReason,
  canSwitchToChat,
  canSwitchToTerminal,
  nextView,
} from "./viewMode";

describe("chat view mode", () => {
  it("starts on the transcript and toggles both ways", () => {
    expect(nextView(undefined)).toBe("terminal");
    expect(nextView("chat")).toBe("terminal");
    expect(nextView("terminal")).toBe("chat");
  });

  it("refuses to open the terminal over a reply that is still streaming", () => {
    expect(canSwitchToTerminal({ streaming: true })).toBe(false);
    expect(canSwitchToTerminal({ streaming: false })).toBe(true);
    expect(blockedReason({ streaming: true }, "terminal")).toBe("streaming");
    expect(blockedReason({ streaming: false }, "terminal")).toBeNull();
  });

  it("never refuses to come back to the transcript, whatever the terminal runs", () => {
    // Reported as "切到终端就切不回来了": the switch back was refused while the pane had a
    // foreground process, which is every moment the agent it resumed is running. The pane is
    // hidden, not torn down, so there is nothing to protect and nothing is lost by looking away.
    expect(canSwitchToChat()).toBe(true);
    expect(blockedReason({ streaming: true }, "chat")).toBeNull();
    expect(blockedReason({ streaming: false }, "chat")).toBeNull();
  });
});