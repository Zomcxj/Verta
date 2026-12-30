import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");
const settings = readFileSync(new URL("./SessionSettings.tsx", import.meta.url), "utf8");
const native = readFileSync(new URL("../../lib/native.ts", import.meta.url), "utf8");

describe("dsh's live path is its own", () => {
  it("subscribes to its own events and attaches before the first send", () => {
    expect(pane).toContain('listen<DshEvent>("dsh://event"');
    expect(pane).toContain('listen<DshExit>("dsh://exit"');
    expect(pane).toContain("await native.dshOpen(tab.sessionId)");
  });

  it("stops by closing the runtime, which is the only stop dsh has", () => {
    expect(pane).toContain("await native.dshStop(tab.sessionId)");
  });

  it("arms the Stop button for a dsh turn the server accepted", () => {
    // dsh's acceptance is a prompt receipt, not a `session.status`: the pane's Stop button and
    // turn clock hang off `running`, so the send marks the turn in flight itself, like claude's.
    const send = pane.slice(pane.indexOf("const send = useCallback"));
    const start = send.indexOf('if (tab.tool === "dsh") {');
    expect(start).toBeGreaterThan(-1);
    const branch = send.slice(start, send.indexOf("\n      } else {", start));
    expect(branch).toContain("await native.dshSend(tab.sessionId, text, attachments)");
    expect(branch).toContain("setStopped(false)");
    expect(branch).toContain("running: true");
    // Only after the server took the prompt: a refused send leaves the turn as it was.
    expect(branch.indexOf("running: true")).toBeGreaterThan(branch.indexOf("native.dshSend("));
  });

  it("answers approvals and questions through their own commands", () => {
    expect(pane).toContain("native.dshPermissionReply(");
    expect(pane).toContain("native.dshAnswerQuestion(");
    expect(pane).toContain("native.dshCancelQuestion(");
    // The pane's wrappers reach dsh's own commands, not another agent's reply path.
    expect(native).toContain('invoke<void>("dsh_permission_reply"');
    expect(native).toContain('invoke<void>("dsh_answer_question"');
    expect(native).toContain('invoke<void>("dsh_cancel_question"');
  });

  it("shows the route the log recorded and lets the user switch models", () => {
    expect(settings).toContain('tool === "dsh"');
    expect(settings).toContain("dshState");
      expect(settings).toContain(".dshModels(");
      expect(settings).toContain("native.dshSetRoute(");
  });

  it("never routes a dsh record through another agent's reducer", () => {
    expect(pane).not.toContain('tab.tool === "dsh" ? applyCodexRecord');
    expect(pane).not.toContain("applyPiRecord(live");
  });
});
