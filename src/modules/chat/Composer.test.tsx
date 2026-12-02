import { MESSAGES } from "@/modules/i18n";
import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { Composer } from "./Composer";
import { draftKey, saveDraft } from "./lib/drafts";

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

/** The message in either language, since the test runner reports no locale. */
function eitherLanguage(key: keyof (typeof MESSAGES)["en"]): string[] {
  return [MESSAGES.zh[key], MESSAGES.en[key]];
}

describe("Composer", () => {
  it("shows the draft it kept for this session", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    saveDraft(draftKey("opencode", "ses_1"), "carry this over");
    const html = renderToString(
      createElement(Composer, { tool: "opencode", sessionId: "ses_1" }),
    );
    expect(html).toContain("carry this over");
  });

  it("shows another session's draft as empty", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    saveDraft(draftKey("opencode", "ses_1"), "carry this over");
    const html = renderToString(
      createElement(Composer, { tool: "opencode", sessionId: "ses_2" }),
    );
    expect(html).not.toContain("carry this over");
  });

  it("offers a send button that cannot be pressed, and says why", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const html = renderToString(
      createElement(Composer, { tool: "claude", sessionId: "ses-abc" }),
    );
    expect(html).toMatch(/disabled/);
    const reason = eitherLanguage("chat.sendLater");
    expect(reason.some((message) => html.includes(message))).toBe(true);
  });
});
