import { describe, expect, it } from "vitest";
import type { ConversationBlock } from "@/lib/native";
import { transcriptItems, userQuestions } from "./density";

function block(
  id: string,
  kind: ConversationBlock["kind"],
  over: Partial<ConversationBlock> = {},
): ConversationBlock {
  return {
    id,
    role: kind === "tool" ? "tool" : "assistant",
    kind,
    atMs: 1,
    text: null,
    tool: null,
    raw: null,
    ...over,
  };
}

describe("what the transcript draws", () => {
  it("draws one item per block when machinery is not hidden", () => {
    const blocks = [
      block("a", "text", { text: "hello" }),
      block("b", "reasoning"),
      block("c", "tool"),
    ];
    expect(transcriptItems(blocks, "collapsed").map((item) => item.key)).toEqual([
      "a",
      "b",
      "c",
    ]);
  });

  it("folds a run of thoughts and calls into one summary line", () => {
    // Hidden mode used to drop them entirely; the reader asked for opencode's
    // "+ 27 commands, 17 thoughts" line instead of an answer that came from nowhere.
    const blocks = [
      block("a", "text", { text: "hello" }),
      block("b", "reasoning"),
      block("c", "tool"),
      block("d", "tool"),
      block("e", "reasoning"),
      block("f", "text", { text: "bye" }),
    ];
    const items = transcriptItems(blocks, "hidden");
    expect(items).toHaveLength(3);
    expect(items[1]).toMatchObject({
      kind: "machinery",
      tools: [{ name: "tool", count: 2 }],
      thoughts: 2,
    });
    expect(items[2]).toMatchObject({ kind: "block" });
  });

  it("keeps two separate runs separate", () => {
    const blocks = [
      block("a", "tool"),
      block("b", "text", { text: "answer" }),
      block("c", "tool"),
    ];
    const items = transcriptItems(blocks, "hidden");
    expect(items.map((item) => item.kind)).toEqual([
      "machinery",
      "block",
      "machinery",
    ]);
  });

  it("names the kind of work, not just how much of it", () => {
    // "27 commands" says nothing about what happened; a turn that read three files and edited
    // two is a different turn from one that ran twenty-seven shell commands.
    const blocks = [
      block("a", "tool", {
        tool: { name: "read", status: "completed", input: null, output: null },
      }),
      block("b", "tool", {
        tool: { name: "edit", status: "completed", input: null, output: null },
      }),
      block("c", "tool", {
        tool: { name: "edit", status: "completed", input: null, output: null },
      }),
    ];
    const items = transcriptItems(blocks, "hidden");
    expect(items[0]).toMatchObject({
      kind: "machinery",
      tools: [
        { name: "read", count: 1 },
        { name: "edit", count: 2 },
      ],
      thoughts: 0,
    });
  });

  it("finds the reader's own questions and where they sit", () => {
    const blocks = [
      block("q1", "text", { role: "user", text: "first question" }),
      block("a1", "text", { text: "answer" }),
      block("q2", "text", { role: "user", text: "  second  " }),
      block("f1", "file", { role: "user", text: "image (image/png)" }),
      block("blank", "text", { role: "user", text: "   " }),
    ];
    const items = transcriptItems(blocks, "hidden");
    expect(userQuestions(items)).toEqual([
      { key: "q1", index: 0, text: "first question" },
      { key: "q2", index: 2, text: "second" },
    ]);
  });
});
