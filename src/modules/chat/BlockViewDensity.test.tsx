import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { ConversationBlock } from "@/lib/native";
import { BlockView } from "./BlockView";
import { nextDensity } from "./lib/density";

const SOURCE = { tool: "opencode", sessionId: "ses_1" };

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

const thought = block({
  kind: "reasoning",
  text: "the reader wants the diff, not the file list",
});

const call = block({
  kind: "tool",
  role: "tool",
  tool: {
    name: "edit",
    status: "completed",
    input: '{"filePath":"a.rs"}',
    output: "done",
  },
});

function html(value: ConversationBlock, density?: "collapsed" | "hidden" | "expanded") {
  return renderToString(
    createElement(BlockView, density === undefined ? { source: SOURCE, block: value } : { source: SOURCE, block: value, density }),
  );
}

describe("BlockView density", () => {
  it("keeps a thought and a call as one line when folded", () => {
    const out = html(thought, "collapsed") + html(call, "collapsed");
    expect(out).toContain("diff");
    expect(out).toContain("edit");
    // Folded means folded: neither body is in the document.
    expect(out).not.toContain("<pre");
  });

  it("drops thoughts and calls entirely when hidden, and keeps the prose", () => {
    expect(html(thought, "hidden")).toBe("");
    expect(html(call, "hidden")).toBe("");
    expect(html(block({ text: "the answer" }), "hidden")).toContain("the answer");
  });

  it("opens a thought and a call when expanded", () => {
    expect(html(thought, "expanded")).toContain("<pre");
    expect(html(call, "expanded")).toContain("<pre");
  });

  it("keeps files and patches even when the machinery is hidden", () => {
    // A file the answer is about is not machinery: hiding it would hide the answer's subject.
    expect(html(block({ kind: "file", text: "shot.png" }), "hidden")).toContain("shot.png");
  });

  it("lights a tool by whether it is still running", () => {
    const running = block({
      kind: "tool",
      role: "tool",
      tool: { name: "edit", status: "running", input: "{}", output: null },
    });
    expect(html(running)).toContain('data-chat-light="running"');
    expect(html(call)).toContain('data-chat-light="done"');
    const failed = block({
      kind: "tool",
      role: "tool",
      tool: { name: "edit", status: "error", input: "{}", output: "boom" },
    });
    expect(html(failed)).toContain('data-chat-light="error"');
  });

  it("breathes only while the turn is still in flight", () => {
    // A thought that has settled is a finished light; one still arriving breathes.
    const live = block({ id: "live:m1:reasoning", kind: "reasoning", text: "thinking" });
    expect(
      renderToString(
        createElement(BlockView, { source: SOURCE, block: live, density: "collapsed", running: true }),
      ),
    ).toContain('data-chat-light="running"');
    expect(html(live)).toContain('data-chat-light="done"');
  });

  it("cycles folded, hidden, open and back", () => {
    expect(nextDensity("collapsed")).toBe("hidden");
    expect(nextDensity("hidden")).toBe("expanded");
    expect(nextDensity("expanded")).toBe("collapsed");
  });
});
