import { describe, expect, it } from "vitest";
import { useChatActivityStore } from "./activity";

describe("chat activity", () => {
  it("says nothing about a session no pane has reported on", () => {
    expect(useChatActivityStore.getState().running.ses_unknown).toBeUndefined();
  });

  it("reports and clears one session's turn", () => {
    const { setRunning, forget } = useChatActivityStore.getState();
    setRunning("ses_1", true);
    expect(useChatActivityStore.getState().running.ses_1).toBe(true);
    setRunning("ses_1", false);
    expect(useChatActivityStore.getState().running.ses_1).toBe(false);
    forget("ses_1");
    expect(useChatActivityStore.getState().running.ses_1).toBeUndefined();
  });

  it("keeps the same object when nothing changed", () => {
    const { setRunning } = useChatActivityStore.getState();
    setRunning("ses_2", true);
    const before = useChatActivityStore.getState().running;
    setRunning("ses_2", true);
    // A store write per event would re-render every tab chip; an unchanged value must not write.
    expect(useChatActivityStore.getState().running).toBe(before);
  });
});
