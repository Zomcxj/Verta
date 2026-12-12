import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  clearAllDrafts,
  clearDraftsFromLastRun,
  draftKey,
  loadDraft,
  saveDraft,
} from "./drafts";

function memoryStorage(seed: Record<string, string> = {}): Storage {
  const values = new Map(Object.entries(seed));
  return {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, value); },
  };
}

describe("the box's drafts", () => {
  beforeEach(() => {
    vi.unstubAllGlobals();
  });

  it("keeps each session's draft under its own key", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    saveDraft(draftKey("claude", "ses-a"), "half a thought");
    expect(loadDraft(draftKey("claude", "ses-a"))).toBe("half a thought");
    expect(loadDraft(draftKey("pi", "ses-a"))).toBe("");
    // An emptied draft is removed, not stored as an empty string.
    saveDraft(draftKey("claude", "ses-a"), "");
    expect(loadDraft(draftKey("claude", "ses-a"))).toBe("");
  });

  it("drops every draft when the app leaves, and nothing else", () => {
    // Asked for as "退出后不保留草稿": a message half-written yesterday was restored into the box on
    // the next launch, where it reads as if the reader had typed it that morning.
    const store = memoryStorage({
      "chat-draft:claude:ses-a": "left over",
      "chat-draft:opencode:ses-b": "also left over",
      "verta:ui-theme-id": "dark",
      "chat-stash:claude:ses-a": "[]",
    });
    vi.stubGlobal("localStorage", store);
    clearAllDrafts();
    expect(store.getItem("chat-draft:claude:ses-a")).toBeNull();
    expect(store.getItem("chat-draft:opencode:ses-b")).toBeNull();
    expect(store.getItem("verta:ui-theme-id")).toBe("dark");
    expect(store.getItem("chat-stash:claude:ses-a")).toBe("[]");
  });

  it("does nothing when the store cannot be reached", () => {
    vi.stubGlobal("localStorage", undefined);
    expect(() => clearAllDrafts()).not.toThrow();
  });

  it("drops the last run's drafts at the start of a new one, once", () => {
    // Reported as "草稿怎么还没删": clearing on quit only covered the quit the close guard saw, so a
    // rebuild or a killed process left the box holding yesterday's text. The purge happens when the
    // run starts, and the second call in the same window must not eat what is being typed.
    const store = memoryStorage({ "chat-draft:pi:ses-a": "left over" });
    const session = memoryStorage();
    vi.stubGlobal("localStorage", store);
    vi.stubGlobal("sessionStorage", session);

    clearDraftsFromLastRun();
    expect(loadDraft(draftKey("pi", "ses-a"))).toBe("");

    // Written after the run began: a reload of the same window must leave it alone.
    saveDraft(draftKey("pi", "ses-b"), "typed this run");
    clearDraftsFromLastRun();
    expect(loadDraft(draftKey("pi", "ses-b"))).toBe("typed this run");
  });
});
