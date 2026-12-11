import { describe, expect, it } from "vitest";
import { restartChatPane, type ChatTab, type Tab } from "./useTabs";

function chatTab(paneTree: ChatTab["paneTree"]): Tab {
  return {
    id: 9,
    kind: "chat",
    tool: "pi",
    sessionId: "ses-pi",
    title: "pi session",
    view: "chat",
    ...(paneTree === undefined ? {} : { paneTree, activeLeafId: 4 }),
  } satisfies ChatTab;
}

const leaf = { kind: "leaf" as const, id: 4, cwd: "F:\\work" };

describe("restartChatPane", () => {
  it("replaces the pane, so the session in it is read again", () => {
    // A resumed agent reads its session once. A store that moved since - a turn from the
    // transcript, a recall - is only picked up by starting that process again, which is a new leaf.
    const plan = restartChatPane([chatTab(leaf)], 9, "F:\\work", () => 42);
    if (plan === null) throw new Error("expected a pane plan");
    const [result] = plan.tabs;
    if (result.kind !== "chat") throw new Error("expected a chat tab");
    expect(plan.leafId).toBe(42);
    expect(result.paneTree).toEqual({ kind: "leaf", id: 42, cwd: "F:\\work" });
    expect(result.activeLeafId).toBe(42);
    expect(result.view).toBe("chat");
  });

  it("leaves a tab with no pane, or a split one, alone", () => {
    expect(restartChatPane([chatTab(undefined)], 9, "F:\\work", () => 42)).toBeNull();
    const split = {
      kind: "split" as const,
      id: 6,
      dir: "row" as const,
      children: [leaf, { kind: "leaf" as const, id: 5, cwd: "F:\\work" }],
    };
    expect(restartChatPane([chatTab(split)], 9, "F:\\work", () => 42)).toBeNull();
    expect(restartChatPane([], 9, "F:\\work", () => 42)).toBeNull();
  });
});
