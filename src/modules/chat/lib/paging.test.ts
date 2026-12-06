import { describe, expect, it } from "vitest";
import type { ConversationBlock, ConversationPage } from "@/lib/native";
import { mergeOlder, readRecentHistory, shouldStickToBottom } from "./paging";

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

describe("readRecentHistory", () => {
  it("loads five distinct questions at open and keeps the cursor for the rest", async () => {
    const question = (id: string) => ({ ...block(id), role: "user" });
    const pages = new Map<string | null, ConversationPage>([
      [null, { blocks: [question("q4"), question("q5"), block("reply")], hasMore: true, nextCursor: "middle" }],
      ["middle", { blocks: [question("q3"), question("q4")], hasMore: true, nextCursor: "older" }],
      ["older", { blocks: [question("q1"), question("q2")], hasMore: true, nextCursor: "rest" }],
    ]);
    const reads: (string | null)[] = [];
    const recent = await readRecentHistory(async (cursor) => {
      reads.push(cursor);
      const page = pages.get(cursor);
      if (!page) throw new Error("unexpected cursor");
      return page;
    }, () => false);

    expect(recent.blocks.map((item) => item.id)).toEqual(["q1", "q2", "q3", "q4", "q5", "reply"]);
    expect(recent.hasMore).toBe(true);
    expect(recent.nextCursor).toBe("rest");
    expect(reads).toEqual([null, "middle", "older"]);
  });
});

describe("shouldStickToBottom", () => {
  it("sticks only when the reader is at the bottom", () => {
    expect(shouldStickToBottom(952, 1000, 100)).toBe(true);
    expect(shouldStickToBottom(900, 1000, 100)).toBe(true);
    expect(shouldStickToBottom(400, 1000, 100)).toBe(false);
  });
});
