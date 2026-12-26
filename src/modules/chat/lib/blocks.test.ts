import type { ConversationBlock } from "@/lib/native";
import { describe, expect, it } from "vitest";
import { chatBlockSummary, clampForDisplay, prettyJson } from "./blocks";

function block(over: Partial<ConversationBlock>): ConversationBlock {
  return {
    id: "b1",
    role: "assistant",
    kind: "text",
    atMs: 1,
    text: null,
    tool: null,
    raw: null,
    ...over,
  };
}

describe("the one line a collapsed block shows", () => {
  it("names a tool and its status, and the tool alone when it has none", () => {
    const tool = (status: string) => ({
      name: "bash",
      status,
      input: null,
      output: null,
    });
    expect(
      chatBlockSummary(block({ kind: "tool", tool: tool("completed") })),
    ).toBe("bash · completed");
    expect(chatBlockSummary(block({ kind: "tool", tool: tool("") }))).toBe("bash");
    expect(chatBlockSummary(block({ kind: "tool" }))).toBe("");
  });

  it("skips leading blank lines and trims the line it keeps", () => {
    expect(chatBlockSummary(block({ text: "\n\n   first line  \nsecond" }))).toBe(
      "first line",
    );
    expect(chatBlockSummary(block({ text: null }))).toBe("");
  });

  it("reads an unknown block from its raw JSON, not from a text it does not have", () => {
    expect(chatBlockSummary(block({ kind: "unknown", raw: "{not json" }))).toBe(
      "{not json",
    );
  });

  it("cuts the summary between characters, never inside one", () => {
    // 130 emoji: cutting by `.length` would cut inside a surrogate pair and leave a lone half,
    // which the browser draws as a replacement character.
    const summary = chatBlockSummary(block({ text: "😀".repeat(130) }));
    const points = Array.from(summary);
    expect(points).toHaveLength(121);
    expect(points.slice(0, -1).every((point) => point === "😀")).toBe(true);
    expect(points[points.length - 1]).toBe("…");
  });

  it("leaves a line that is short enough untouched", () => {
    expect(chatBlockSummary(block({ text: "ok" }))).toBe("ok");
  });
});

describe("pretty-printing a tool's JSON", () => {
  it("indents JSON and hands back anything else as it was", () => {
    expect(prettyJson('{"a":1}')).toBe('{\n  "a": 1\n}');
    expect(prettyJson("plain text")).toBe("plain text");
    expect(prettyJson("")).toBeNull();
    expect(prettyJson(null)).toBeNull();
  });
});

describe("cutting a tool's text for the document", () => {
  it("says whether it cut, and counts code points rather than UTF-16 units", () => {
    expect(clampForDisplay("abc", 5)).toEqual({ text: "abc", truncated: false });
    expect(clampForDisplay("abcdef", 5)).toEqual({
      text: "abcde",
      truncated: true,
    });
    const emoji = clampForDisplay("😀😀😀", 2);
    expect(emoji.truncated).toBe(true);
    expect(Array.from(emoji.text)).toHaveLength(2);
  });
});
