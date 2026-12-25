import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { native } from "@/lib/native";
import { mountCodexPanel } from "./codexWriter";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@/modules/workspace", () => ({ LOCAL_WORKSPACE: { kind: "local" } }));

const ipc = vi.mocked(invoke);
beforeEach(() => ipc.mockReset().mockResolvedValue(undefined));

describe("question reply IPC boundary (no agent processes)", () => {
  it("preserves Codex question ids and distinguishes reject from submitted answers", async () => {
    const unmount = mountCodexPanel("isolated-codex");
    try {
    await native.codexPermissionReply("isolated-codex", "request-7", "once", { format: "Brief", sections: ["API", "Notes"] });
    await native.codexPermissionReply("isolated-codex", "request-7", "reject", null);
    expect(ipc.mock.calls).toEqual([
      ["codex_permission_reply", { sessionId: "isolated-codex", requestId: "request-7", decision: "once", answers: { format: "Brief", sections: ["API", "Notes"] } }],
      ["codex_permission_reply", { sessionId: "isolated-codex", requestId: "request-7", decision: "reject", answers: null }],
    ]);
    } finally {
      unmount();
    }
  });

  it("preserves Claude question order and sends no answers on deny", async () => {
    await native.claudePermissionReply("isolated-claude", "request-8", "allow", [["Brief"], ["API", "Notes"]]);
    await native.claudePermissionReply("isolated-claude", "request-8", "deny");
    expect(ipc.mock.calls).toEqual([
      ["claude_permission_reply", { sessionId: "isolated-claude", requestId: "request-8", decision: "allow", answers: [["Brief"], ["API", "Notes"]] }],
      ["claude_permission_reply", { sessionId: "isolated-claude", requestId: "request-8", decision: "deny", answers: null }],
    ]);
  });

  it("keeps OpenCode typed values intact and sends null rather than an empty answer on skip", async () => {
    const answer = { format: "Brief", sections: ["API", "Notes"], confirm: false, count: 0 };
    await native.chatFormReply("isolated-opencode", "frm_9", answer);
    await native.chatFormReply("isolated-opencode", "frm_9", null);
    expect(ipc.mock.calls).toEqual([
      ["chat_form_reply", { sessionId: "isolated-opencode", formId: "frm_9", answer }],
      ["chat_form_reply", { sessionId: "isolated-opencode", formId: "frm_9", answer: null }],
    ]);
  });
});
