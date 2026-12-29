import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");
const settings = readFileSync(new URL("./SessionSettings.tsx", import.meta.url), "utf8");
const native = readFileSync(new URL("../../lib/native.ts", import.meta.url), "utf8");
const composer = readFileSync(new URL("./Composer.tsx", import.meta.url), "utf8");

describe("zcode's live path is its own", () => {
  it("subscribes to its own events and attaches before the first send", () => {
    expect(pane).toContain('listen<ZcodeEvent>("zcode://event"');
    expect(pane).toContain('listen<ZcodeExit>("zcode://exit"');
    expect(pane).toContain("await native.zcodeOpen(tab.sessionId)");
    expect(pane).toContain("await native.zcodeSend(tab.sessionId, text)");
  });

  it("stops through the runtime's own command, which keeps the process", () => {
    expect(pane).toContain("await native.zcodeStop(tab.sessionId)");
    expect(pane).toContain("native.zcodeClose(tab.sessionId)");
  });

  it("answers a card through the interaction command, not another agent's reply", () => {
    expect(pane).toContain("await native.zcodeResolveInteraction(tab.sessionId, requestId, decision)");
  });

  it("greys the send box with the runtime's refusal (a subagent, a live owner)", () => {
    expect(pane).toContain("setZcodeRefusal(state.refusal)");
    expect(pane).toContain('tab.tool === "zcode" && zcodeRefusal !== null');
  });

  it("has no image upload: the attach button is off and a drop is ignored", () => {
    expect(pane).toContain('attachmentsDisabled={tab.tool === "zcode"}');
    expect(composer).toContain("attachmentsDisabled = false");
    expect(composer).toContain("attachmentsDisabled) return");
  });

  it("shows the model and context the runtime reports, and offers no model picker", () => {
    expect(settings).toContain('tool === "zcode"');
    expect(settings).toContain("zcodeState");
    expect(native).toContain('invoke<ZcodeState>("zcode_state"');
    expect(native).toContain('invoke<ZcodeState>("zcode_open"');
  });
});
