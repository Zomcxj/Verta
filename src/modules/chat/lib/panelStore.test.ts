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

  it("keeps the entry when the four-second poll reads the same work", () => {
    // Every read is a new object from the store, so an entry replaced on each poll re-rendered the
    // whole transcript every four seconds while the session's background work had not changed.
    const store = useChatPanelStore.getState();
    const key = panelKey("pi", "ses-a");
    store.setPanel(key, { jobs: [job("job-1")] });
    const first = entry(key);
    store.setPanel(key, { jobs: [job("job-1")] });
    expect(entry(key)).toBe(first);
    expect(entry(key)?.panel).toBe(first?.panel);
  });

  it("takes a read that changed a row, and drops a recorded error on the next good read", () => {
    const store = useChatPanelStore.getState();
    const key = panelKey("pi", "ses-a");
    store.setPanel(key, { jobs: [job("job-1")] });
    store.setPanel(key, { jobs: [job("job-1", "renamed")] });
    expect(entry(key)?.panel?.jobs[0]?.title).toBe("renamed");
    store.setPanel(key, { jobs: [job("job-1", "renamed")] });
    store.setError(key, "the store is locked");
    expect(entry(key)?.error).toBe("the store is locked");
    store.setPanel(key, { jobs: [job("job-1", "renamed")] });
    expect(entry(key)?.error).toBeNull();
  });

  it("reads a row that appeared or went away as a change", () => {
    const store = useChatPanelStore.getState();
    const key = panelKey("pi", "ses-a");
    store.setPanel(key, { jobs: [job("job-1")] });
    const first = entry(key);
    store.setPanel(key, { jobs: [job("job-1"), job("job-2")] });
    expect(entry(key)).not.toBe(first);
    store.setPanel(key, { jobs: [job("job-1")] });
    expect(entry(key)?.panel?.jobs).toHaveLength(1);
  });
});