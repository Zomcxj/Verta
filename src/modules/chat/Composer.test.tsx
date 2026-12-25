import { MESSAGES } from "@/modules/i18n";
import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { Composer } from "./Composer";
import { PermissionCards } from "./PermissionCards";
import { applyCodexRecord } from "./lib/codexLive";
import { draftKey, saveDraft } from "./lib/drafts";
import { emptyLive } from "./lib/live";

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
      createElement(Composer, {
        tool: "opencode",
        sessionId: "ses_1",
        tabId: 1,
        onSend: async () => {},
      }),
    );
    expect(html).toContain("carry this over");
  });

  it("shows another session's draft as empty", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    saveDraft(draftKey("opencode", "ses_1"), "carry this over");
    const html = renderToString(
      createElement(Composer, {
        tool: "opencode",
        sessionId: "ses_2",
        tabId: 1,
        onSend: async () => {},
      }),
    );
    expect(html).not.toContain("carry this over");
  });

  it("cannot send an empty draft", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const html = renderToString(
      createElement(Composer, {
        tool: "opencode",
        sessionId: "ses_1",
        tabId: 1,
        onSend: async () => {},
      }),
    );
    expect(html).toMatch(/disabled/);
  });

  it("offers a way to attach a file beside the box", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const html = renderToString(
      createElement(Composer, {
        tool: "claude",
        sessionId: "ses-abc",
        tabId: 1,
        onSend: async () => {},
      }),
    );
    expect(eitherLanguage("chat.attach").some((label) => html.includes(label))).toBe(
      true,
    );
    // No chip is drawn before anything is attached.
    expect(html).not.toContain("data-chat-attachment");
  });

  it("offers a stop button while a turn is running", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const html = renderToString(
      createElement(Composer, {
        tool: "opencode",
        sessionId: "ses_1",
        tabId: 1,
        onSend: async () => {},
        onStop: async () => {},
      }),
    );
    const stop = eitherLanguage("chat.stop");
    expect(stop.some((label) => html.includes(label))).toBe(true);
  });

  it("keeps sending unavailable for a session it cannot resume, and says why", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const reason = eitherLanguage("chat.cwdUnknown")[0];
    const html = renderToString(
      createElement(Composer, {
        tool: "claude",
        sessionId: "ses-abc",
        tabId: 1,
        unavailable: reason,
      }),
    );
    expect(html).toMatch(/disabled/);
    expect(html).toContain(reason);
  });
});

describe("PermissionCards", () => {
  it("does not offer blind acceptance for a file change whose scope is unavailable", () => {
    const state = applyCodexRecord(emptyLive([]), {
      id: 4,
      method: "item/fileChange/requestApproval",
      params: { itemId: "missing", reason: "update", grantRoot: null },
    });
    const html = renderToString(createElement(PermissionCards, {
      requests: state.permissions,
      answers: "three",
      onReply: async () => {},
    }));
    expect(eitherLanguage("chat.permissionReject").some((label) => html.includes(label))).toBe(true);
    const enabled = (html.match(/<button\b[^>]*>/g) ?? []).filter((tag) => !tag.includes(" disabled="));
    expect(enabled).toHaveLength(1);
  });

  it("renders one card per pending permission with three answers", () => {
    const html = renderToString(
      createElement(PermissionCards, {
        requests: [
          {
            id: "per_1",
            action: "shell",
            resources: ["rm -rf build"],
            message: null,
            input: null,
          },
        ],
        answers: "three",
        onReply: async () => {},
      }),
    );
    expect(html).toContain("rm -rf build");
    for (const key of [
      "chat.permissionAllowOnce",
      "chat.permissionAllowAlways",
      "chat.permissionReject",
    ] as const) {
      expect(eitherLanguage(key).some((label) => html.includes(label))).toBe(
        true,
      );
    }
  });

  it("offers claude two answers and opencode three", () => {
    const request = {
      id: "per_1",
      action: "Bash",
      resources: ["rm -rf build"],
      message: null,
      input: { command: "rm -rf build" },
    };
    const draw = (answers: "two" | "three") =>
      renderToString(
        createElement(PermissionCards, {
          requests: [request],
          answers,
          onReply: async () => {},
        }),
      );
    const always = eitherLanguage("chat.permissionAllowAlways");
    const allow = eitherLanguage("chat.permissionAllow");
    const two = draw("two");
    const three = draw("three");
    // claude's protocol has no "and every one after this", so that button is not offered.
    expect(always.some((label) => two.includes(label))).toBe(false);
    expect(always.some((label) => three.includes(label))).toBe(true);
    expect(allow.some((label) => two.includes(label))).toBe(true);
  });

  it("draws nothing when nothing is waiting", () => {
    const html = renderToString(
      createElement(PermissionCards, {
        requests: [],
        answers: "three",
        onReply: async () => {},
      }),
    );
    expect(html).toBe("");
  });
});
