import { describe, expect, it } from "vitest";
import type { ConversationBlock } from "@/lib/native";
import { mergeOlder, shouldStickToBottom } from "./paging";

function block(id: string): ConversationBlock {
  return {
    id,
    role: "assistant",
    kind: "text",
    atMs: 1,
    text: id,
    tool: null,
    raw: null,
  };
}

describe("mergeOlder", () => {
  it("puts an older page in front without duplicating ids", () => {
    const current = [block("b3"), block("b4")];
    const older = [block("b1"), block("b2"), block("b3")];
    expect(mergeOlder(current, older).map((b) => b.id)).toEqual([
      "b1",
      "b2",
      "b3",
      "b4",
    ]);
  });

  it("hands back the same array when the page adds nothing", () => {
    const current = [block("b1")];
    expect(mergeOlder(current, [block("b1")])).toBe(current);
    expect(mergeOlder(current, [])).toBe(current);
  });
});

describe("shouldStickToBottom", () => {
  it("sticks only when the reader is at the bottom", () => {
    expect(shouldStickToBottom(952, 1000, 100)).toBe(true);
    expect(shouldStickToBottom(900, 1000, 100)).toBe(true);
    expect(shouldStickToBottom(400, 1000, 100)).toBe(false);
  });
});
