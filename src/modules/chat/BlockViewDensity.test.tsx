import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { ConversationBlock } from "@/lib/native";
import { BlockView, MachinerySummary } from "./BlockView";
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

  it("opens only the run whose summary was clicked", () => {
    // The folded line is about one run: it draws that run's calls, and nothing about the mode.
    const summary = (open: boolean) =>
      renderToString(
        createElement(
          MachinerySummary,
          { tools: [{ name: "edit", count: 2 }], thoughts: 1, open, onToggle: () => {} },
          createElement(BlockView, { source: SOURCE, block: call, density: "collapsed" }),
        ),
      );
    expect(summary(false)).toContain("edits");
    expect(summary(false)).toContain(">+ ");
    expect(summary(true)).toContain(">- ");
    expect(summary(false)).toContain("text-[12px]");
    expect(summary(false)).toContain("font-semibold");
    // A tool whose name takes `es` takes it: the line is English, not `Bashs`.
    const bashes = renderToString(
      createElement(MachinerySummary, {
        tools: [{ name: "Bash", count: 2 }],
        thoughts: 0,
        open: false,
        onToggle: () => {},
      }),
    );
    expect(bashes).toContain("Bashes");
    expect(summary(false)).not.toContain("data-chat-disclosure");
    // Opened, the run's own calls come back as one grey line each - still folded, so a reader who
    // wanted the lines is not handed every argument as well.
    expect(summary(true)).toContain("data-chat-disclosure");
  });

  it("lets the reader take one of their own messages back", () => {
    const user = block({ role: "user", text: "ship it" });
    const out = renderToString(
      createElement(BlockView, { source: SOURCE, block: user, onRecall: () => {} }),
    );
    expect(out).toContain('data-chat-recall=""');
    // The actions hang under the bubble's right edge, outside it: inside, they took a line of the
    // message being read.
    expect(out.indexOf("bg-accent/50")).toBeLessThan(out.indexOf("data-chat-recall"));
    // Right-aligned under the bubble, not centred in the pane.
    expect(out).toContain("justify-end");
    expect(out).toContain("ml-auto");
    // Every message can be copied, and the reader's own can also be taken back.
    expect(out).toContain('data-chat-copy=""');
    // The agent's own words are never the reader's to take back, and the copy of an answer now
    // sits on the turn line below it, so the answer block carries neither action.
    const answer = html(block({ text: "done" }));
    expect(answer).not.toContain("data-chat-recall");
    expect(answer).not.toContain('data-chat-copy=""');
  });

  it("cycles folded, hidden, open and back", () => {
    expect(nextDensity("collapsed")).toBe("hidden");
    expect(nextDensity("hidden")).toBe("expanded");
    expect(nextDensity("expanded")).toBe("collapsed");
  });
});
