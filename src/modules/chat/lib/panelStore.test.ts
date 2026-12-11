import type { PanelJob } from "@/lib/native";
import { beforeEach, describe, expect, it } from "vitest";
import { panelKey, useChatPanelStore } from "./panelStore";

function job(id: string, title = id): PanelJob {
  return {
    id,
    kind: "agent",
    title,
    status: "running",
    sinceMs: 1,
    childSessionId: null,
    cancel: null,
  };
}

function entry(key: string) {
  return useChatPanelStore.getState().entries[key];
}

describe("the chat panel's shared session state", () => {
  beforeEach(() => {
    useChatPanelStore.setState({ entries: {} });
  });

  it("shares a stopped task with every tab showing the same session", () => {
    const store = useChatPanelStore.getState();
    store.stopTask(panelKey("pi", "ses-a"), "job-1");
    expect(entry("pi:ses-a")?.stopped).toEqual(["job-1"]);
    expect(entry("pi:ses-b")?.stopped).toBeUndefined();
    expect(entry("claude:ses-a")?.stopped).toBeUndefined();
  });

  it("keeps only the newest job window when two rows are opened quickly", () => {
    const store = useChatPanelStore.getState();
    const key = panelKey("pi", "ses-a");
    const first = store.openJob(key, job("job-1"));
    const second = store.openJob(key, job("job-2"));
    store.commitJob(key, first, "job-1", "old answer");
    expect(entry(key)?.job?.job.id).toBe("job-2");
    expect(entry(key)?.job?.text).toBe("");
    store.commitJob(key, second, "job-2", "new answer");
    expect(entry(key)?.job?.text).toBe("new answer");
  });

  it("keeps the loading line while the runner has only written the task", () => {
    const store = useChatPanelStore.getState();
    const key = panelKey("pi", "ses-a");
    const request = store.openJob(key, job("job-1"));
    store.commitJob(key, request, "job-1", "user: do it\n", false, true);
    expect(entry(key)?.job?.loading).toBe(true);
    expect(entry(key)?.job?.text).toBe("user: do it\n");
    store.refreshJob(key, "job-1", "user: do it\nassistant: done\n");
    expect(entry(key)?.job?.loading).toBe(false);
    expect(entry(key)?.job?.text).toContain("done");
  });

  it("closes the window only when the last tab showing the session leaves", () => {
    const store = useChatPanelStore.getState();
    const key = panelKey("pi", "ses-a");
    store.enter(key);
    store.enter(key);
    store.openJob(key, job("job-1"));
    store.leave(key);
    store.closeJobIfUnseen(key);
    expect(entry(key)?.job).not.toBeNull();
    store.leave(key);
    store.closeJobIfUnseen(key);
    expect(entry(key)?.job).toBeNull();
  });
});