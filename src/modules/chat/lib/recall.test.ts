import type { ConversationBlock } from "@/lib/native";
import { describe, expect, it, vi } from "vitest";
import { isRecalled, loadRecalled, rememberRecalled, turnOf } from "./recall";

function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, value); },
  };
}

function sent(id: string, atMs: number, text = "deploy it"): ConversationBlock {
  return { id, role: "user", kind: "text", atMs, text, tool: null, raw: null };
}

describe("recalled chat messages", () => {
  it("remembers one recalled block per session without crossing sessions", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    expect(loadRecalled("pi", "ses-a")).toEqual([]);
    const recalled = rememberRecalled("pi", "ses-a", sent("block-1", 1));
    expect(recalled.map((entry) => entry.id)).toEqual(["block-1"]);
    expect(loadRecalled("pi", "ses-a").map((entry) => entry.id)).toEqual(["block-1"]);
    expect(loadRecalled("pi", "ses-b")).toEqual([]);
    expect(loadRecalled("claude", "ses-a")).toEqual([]);
  });

  it("selects the user's words and everything after them", () => {
    const user = sent("u1", 1);
    const thought: ConversationBlock = { ...sent("a1", 2), role: "assistant", text: "thinking" };
    const reply: ConversationBlock = { ...sent("a2", 3), role: "assistant", text: "done" };
    const next = sent("u2", 4);
    // A rewind takes the point and every turn after it: leaving a later turn behind would leave a
    // reply to a question the reader has just taken back.
    expect(turnOf([user, thought, reply, next], user).map((block) => block.id)).toEqual([
      "u1",
      "a1",
      "a2",
      "u2",
    ]);
    expect(turnOf([user, thought, reply, next], next).map((block) => block.id)).toEqual(["u2"]);
  });

  it("hides the whole turn, including the reply that follows the user's words", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const user = sent("user-1", 1);
    const reply: ConversationBlock = { ...sent("reply-1", 2), role: "assistant", text: "for sure" };
    const recalled = rememberRecalled("opencode", "ses-a", [user, reply]);
    expect(isRecalled(recalled, user)).toBe(true);
    expect(isRecalled(recalled, reply)).toBe(true);
    expect(recalled.map((entry) => entry.id)).toEqual(["user-1", "reply-1"]);
  });

  it("keeps a queued message recalled when the agent settles it under a new id", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const recalled = rememberRecalled("pi", "ses-a", sent("live:user:1:1", 1));
    // The RPC copy lands with a different id, but the same words shortly afterwards.
    expect(isRecalled(recalled, sent("live:pi:user:2:0", 2))).toBe(true);
    expect(isRecalled(recalled, sent("live:pi:user:2:1", 2, "something else"))).toBe(false);
    expect(isRecalled([], sent("live:pi:user:2:0", 2))).toBe(false);
  });

  it("draws the same words again when they are sent after the recall", () => {
    // Reported as "撤回再次发 我的输入就没了": a recall puts the words back in the box, and sending
    // them again hid the new message because the tombstone matched on the words alone.
    vi.stubGlobal("localStorage", memoryStorage());
    const now = Date.now();
    const recalled = rememberRecalled("claude", "ses-a", sent("user-7", now - 4000));
    expect(isRecalled(recalled, sent("user-9", now + 1000))).toBe(false);
    // A copy the agent wrote before the recall is still the recalled message.
    expect(isRecalled(recalled, sent("store-7", now - 3500))).toBe(true);
  });
});
