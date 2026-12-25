import { describe, expect, it } from "vitest";
import { attachChatPane, restartChatPane, type ChatTab, type Tab } from "./useTabs";

function piTab(): Tab {
  return {
    id: 9,
    kind: "chat",
    tool: "pi",
    sessionId: "ses-pi",
    title: "pi session",
    view: "chat",
  } satisfies ChatTab;
}

describe("attachChatPane", () => {
  it("keeps both Codex CLI leaves local even if another tab selected WSL", () => {
    const tab: ChatTab = { id: 1, kind: "chat", tool: "codex", title: "test", sessionId: "fixture" };
    const attached = attachChatPane([tab], 1, "F:/work", () => 2);
    const replaced = restartChatPane(attached?.tabs ?? [], 1, "F:/work", () => 3);
    for (const plan of [attached, replaced]) {
      expect(plan?.tabs[0]).toMatchObject({ paneTree: { workspace: { kind: "local" } } });
    }
  });

  it("preloads the terminal pane without changing the surface the reader asked for", () => {
    const plan = attachChatPane([piTab()], 9, "F:\\work", () => 42);
    expect(plan).not.toBeNull();
    if (plan === null) throw new Error("expected a pane plan");
    const [result] = plan.tabs;
    expect(result.kind).toBe("chat");
    if (result.kind !== "chat") throw new Error("expected a chat tab");
    expect(result.view).toBe("chat");
    expect(result.activeLeafId).toBe(42);
    expect(result.paneTree).toEqual({ kind: "leaf", id: 42, cwd: "F:\\work" });
  });
});
