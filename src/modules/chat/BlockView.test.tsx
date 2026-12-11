import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { ConversationBlock } from "@/lib/native";
import { BlockView } from "./BlockView";
import { chatBlockSummary } from "./lib/blocks";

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

function html(value: ConversationBlock): string {
  return renderToString(createElement(BlockView, { source: SOURCE, block: value }));
}

describe("BlockView", () => {
  it("draws a picture only when it is asked for", () => {
    // A page holds dozens of blocks and an attachment can be megabytes: the line is all that is
    // drawn until the reader clicks, and no <img> is in the document before that.
    const shot = block({ kind: "file", text: "shot.png (image/png)" });
    const out = html(shot);
    expect(out).toContain("shot.png");
    expect(out).not.toContain("<img");
    // A file that is not a picture has nothing to open, so it is not a button either.
    const notes = block({ kind: "file", text: "notes.md (text/markdown)" });
    expect(html(notes)).not.toContain("<button");
  });

  it("does not put a file payload in the document", () => {
    const file = block({
      kind: "file",
      text: "shot.png (image/png)",
      // A file part carries its bytes as a data URL; the pane must never see them.
      raw: "data:image/png;base64,AAAA",
    });
    const out = html(file);
    expect(out).toContain("shot.png");
    expect(out).not.toContain("data:image");
    expect(out).not.toContain("AAAA");
  });

  it("summarises a tool block in one line and hides the output until expanded", () => {
    const tool = block({
      kind: "tool",
      role: "tool",
      tool: {
        name: "edit",
        status: "completed",
        input: '{"filePath":"a.rs"}',
        output: "x".repeat(5000),
      },
    });
    expect(chatBlockSummary(tool)).toContain("edit");
    const out = html(tool);
    // The line names the call, and the 5000 characters of output are not in the document.
    expect(out).toContain("edit");
    expect(out).not.toContain("xxxx");
    // The 5000 characters would put this far past a few hundred; the line is one row either way,
    // and the icon's own markup is what makes the row's serialised length more than a plain string.
    expect(out.length).toBeLessThan(3000);
  });

  it("renders an unknown block as raw text", () => {
    const out = html(
      block({ kind: "unknown", raw: '{"type":"weird","payload":"future"}' }),
    );
    expect(out).toContain("weird");
  });

  it("names the files a patch touched without pretending to show the change", () => {
    const out = html(
      block({ kind: "patch", text: "D:/work/a.rs, D:/work/b.rs" }),
    );
    expect(out).toContain("a.rs");
    // The part carries a hash and file names, never a diff; the pane must not invent one.
    expect(out).not.toContain("@@");
    expect(out).not.toContain("<pre");
  });

  it("keeps a reasoning block collapsed to its preview", () => {
    const thought = block({
      kind: "reasoning",
      text: "the reader wants the diff, not the file list",
    });
    const out = html(thought);
    expect(out).toContain("diff");
    // Collapsed: the full thought is only in the summary line, never as a body.
    expect(out).not.toContain("<pre");
  });
});
