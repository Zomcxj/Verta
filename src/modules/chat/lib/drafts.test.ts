import { describe, expect, it, vi } from "vitest";
import { draftKey, isDraftSaveShortcut, loadDraft, saveDraft } from "./drafts";

/** The browser's storage, in a test runner that has no window. */
function memoryStorage(): Storage {
  const items = new Map<string, string>();
  return {
    get length() {
      return items.size;
    },
    clear: () => items.clear(),
    getItem: (key: string) => items.get(key) ?? null,
    key: (index: number) => [...items.keys()][index] ?? null,
    removeItem: (key: string) => {
      items.delete(key);
    },
    setItem: (key: string, value: string) => {
      items.set(key, value);
    },
  };
}

describe("drafts", () => {
  it("keeps a draft per session and gives it back", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const key = draftKey("opencode", "ses_1");
    saveDraft(key, "half a thought");
    expect(loadDraft(key)).toBe("half a thought");
    // Another session of the same tool is another conversation.
    expect(loadDraft(draftKey("opencode", "ses_2"))).toBe("");
    // The same id in another store is another session too.
    expect(loadDraft(draftKey("claude", "ses_1"))).toBe("");
  });

  it("removes the entry when the draft is emptied", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const key = draftKey("claude", "ses-abc");
    saveDraft(key, "typing");
    saveDraft(key, "");
    expect(loadDraft(key)).toBe("");
    expect(localStorage.getItem(key)).toBeNull();
  });

  it("survives a webview with no storage at all", () => {
    vi.stubGlobal("localStorage", undefined);
    expect(loadDraft("chat-draft:opencode:ses_1")).toBe("");
    expect(() => saveDraft("chat-draft:opencode:ses_1", "x")).not.toThrow();
  });

  it("recognises the save shortcut and nothing else", () => {
    expect(isDraftSaveShortcut({ key: "s", ctrlKey: true, metaKey: false })).toBe(
      true,
    );
    expect(isDraftSaveShortcut({ key: "S", metaKey: true, ctrlKey: false })).toBe(
      true,
    );
    expect(isDraftSaveShortcut({ key: "s", ctrlKey: false, metaKey: false })).toBe(
      false,
    );
    expect(isDraftSaveShortcut({ key: "a", ctrlKey: true, metaKey: false })).toBe(
      false,
    );
  });
});
