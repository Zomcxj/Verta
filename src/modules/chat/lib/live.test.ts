import type { ConversationBlock } from "@/lib/native";
import { describe, expect, it } from "vitest";
import { applyClaudeLine, applyEvent, applyPiRecord, emptyLive, readChatEvent } from "./live";
import { optimisticUser } from "./optimistic";

function event(type: string, data: Record<string, unknown>, created = 1000) {
  return { id: "evt_1", created, type, data };
}

function textEvent(kind: "text" | "reasoning", name: string, delta: string) {
  return event(`session.${kind}.${name}`, {
    sessionID: "ses_1",
    assistantMessageID: "msg_1",
    text: delta,
  });
}

function blocksOf(state: { blocks: ConversationBlock[] }): ConversationBlock[] {
  return state.blocks;
}

describe("applyPiRecord", () => {
  it("keeps a second turn's answer instead of replacing the first", () => {
    // Pi restarts `contentIndex` at 0 for every message, so a block id without the message id made
    // turn two overwrite turn one - which looked like "the answer switches" rather than "the
    // conversation grows".
    const delta = (messageId: string, text: string) => ({
      type: "message_update",
      messageId,
      assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta: text },
    });
    let state = applyPiRecord(emptyLive([]), delta("m1", "first answer"));
    state = applyPiRecord(state, delta("m2", "second answer"));
    const answers = state.blocks.filter((block) => block.role === "assistant");
    expect(answers.map((block) => block.text)).toEqual(["first answer", "second answer"]);
  });

  it("settles the pane's own optimistic bubble instead of adding a second one", () => {
    // What the reader saw happen: the pane adds its bubble on send, Pi echoes the same message
    // back, and for one render the message was on screen twice.
    let state = {
      ...emptyLive([]),
      blocks: [optimisticUser("ship it", 1)],
    };
    state = applyPiRecord(state, {
      type: "message_end",
      message: { role: "user", timestamp: 2, content: "ship it" },
    });
    const mine = state.blocks.filter((block) => block.role === "user");
    expect(mine).toHaveLength(1);
    expect(mine[0].text).toBe("ship it");
  });

  it("keeps the sent prompt and shows one tool block when Pi starts executing it", () => {
    let state = applyPiRecord(emptyLive([]), {
      type: "message_end", message: { role: "user", timestamp: 1, content: "Ask a question" },
    });
    state = applyPiRecord(state, {
      type: "message_end", message: { role: "assistant", content: [{ type: "toolCall", id: "ask-1", name: "ask_user" }] },
    });
    state = applyPiRecord(state, { type: "tool_execution_start", toolCallId: "ask-1", toolName: "ask_user" });
    expect(state.blocks.map((block) => [block.kind, block.text ?? block.tool?.name])).toEqual([
      ["text", "Ask a question"], ["tool", "ask_user"],
    ]);
  });

  it("gives a streamed Claude reply a real timestamp so it stays below a just-submitted answer", () => {
    const state = applyClaudeLine(emptyLive([]), {
      type: "stream_event",
      event: { type: "content_block_delta", delta: { type: "text_delta", text: "reply" } },
    });
    expect(state.blocks).toHaveLength(1);
    expect(state.blocks[0].atMs).toBeGreaterThan(0);
  });

  it("replaces a just-sent optimistic Pi message with the RPC copy, not two bubbles", () => {
    const optimistic = {
      id: "live:user:1:1", role: "user" as const, kind: "text" as const,
      atMs: 1, text: "follow up", tool: null, raw: null,
    };
    const state = applyPiRecord(emptyLive([optimistic]), {
      type: "message_end",
      message: { role: "user", content: "follow up", timestamp: 2 },
    });
    expect(state.blocks.filter((block) => block.text === "follow up")).toHaveLength(1);
  });

  it("settles the Pi turn only on agent_settled", () => {
    const started = applyPiRecord(emptyLive([]), { type: "agent_start" });
    expect(started.running).toBe(true);
    expect(applyPiRecord(started, { type: "agent_end" }).running).toBe(true);
    expect(applyPiRecord(started, { type: "agent_settled" }).running).toBe(false);
  });

  it("keeps a later input dialog separate instead of folding it into a select card", () => {
    const title = "Pick one";
    let state = applyPiRecord(emptyLive([]), { type: "extension_ui_request", id: "a", method: "select", title, options: ["One", "Two"] });
    state = applyPiRecord(state, { type: "extension_ui_request", id: "b", method: "input", title, message: title, options: undefined });
    expect(state.permissions.map((item) => item.id)).toEqual(["a", "b"]);
    expect(state.permissions.every((item) => !item.id.includes(":"))).toBe(true);
  });
});

describe("applyEvent", () => {
  it("accumulates a streamed text delta into one block", () => {
    let state = emptyLive([]);
    state = applyEvent(state, textEvent("text", "delta", "hel"));
    state = applyEvent(state, textEvent("text", "delta", "lo"));
    expect(blocksOf(state)).toHaveLength(1);
    expect(state.blocks[0].kind).toBe("text");
    expect(state.blocks[0].text).toBe("hello");
  });

  it("keeps a thought apart from the answer it belongs to", () => {
    let state = emptyLive([]);
    state = applyEvent(state, textEvent("reasoning", "delta", "thinking"));
    state = applyEvent(state, textEvent("text", "delta", "answer"));
    expect(state.blocks.map((block) => block.kind)).toEqual([
      "reasoning",
      "text",
    ]);
  });

  it("shows a tool call as running, then filled in", () => {
    let state = emptyLive([]);
    state = applyEvent(
      state,
      event("session.tool.input.started", { id: "c1", name: "shell" }),
    );
    expect(state.blocks[0].tool).toMatchObject({
      name: "shell",
      status: "running",
    });
    state = applyEvent(
      state,
      event("session.tool.success", {
        id: "c1",
        content: [{ type: "text", text: "ok" }],
      }),
    );
    expect(state.blocks[0].tool).toMatchObject({
      status: "completed",
      output: "ok",
    });
  });

  it("keeps a call that arrives twice as one block", () => {
    let state = emptyLive([]);
    const started = event("session.tool.input.started", {
      id: "c1",
      name: "shell",
    });
    state = applyEvent(applyEvent(state, started), started);
    expect(blocksOf(state)).toHaveLength(1);
  });

  it("ignores an event it does not know, without copying the state", () => {
    const state = emptyLive([]);
    expect(applyEvent(state, event("session.unknown.thing", {}))).toBe(state);
    expect(applyEvent(state, "not an event")).toBe(state);
    expect(applyEvent(state, { type: "session.text.delta" })).toBe(state);
  });

  it("carries a streaming string input without parsing it", () => {
    let state = emptyLive([]);
    state = applyEvent(
      state,
      event("session.tool.input.started", { id: "c1", name: "shell" }),
    );
    state = applyEvent(
      state,
      event("session.tool.input.ended", { id: "c1", text: '{"command":' }),
    );
    expect(state.blocks[0].tool?.input).toBe('{"command":');
  });

  it("fills a call's arguments from the parsed form when it arrives", () => {
    let state = emptyLive([]);
    state = applyEvent(
      state,
      event("session.tool.input.started", { id: "c1", name: "shell" }),
    );
    state = applyEvent(
      state,
      event("session.tool.called", { id: "c1", input: { command: "ls" } }),
    );
    expect(state.blocks[0].tool?.input).toBe('{"command":"ls"}');
  });

  it("marks a failed call as an error and keeps what it said", () => {
    let state = emptyLive([]);
    state = applyEvent(
      state,
      event("session.tool.input.started", { id: "c1", name: "read" }),
    );
    state = applyEvent(
      state,
      event("session.tool.failed", {
        id: "c1",
        content: [{ type: "text", text: "no such file" }],
      }),
    );
    expect(state.blocks[0].tool).toMatchObject({
      status: "error",
      output: "no such file",
    });
  });

  it("tracks a permission from asked to replied", () => {
    let state = applyEvent(
      emptyLive([]),
      event("permission.asked", {
        id: "per_1",
        action: "shell",
        resources: ["rm -rf build"],
        message: "delete build output",
      }),
    );
    expect(state.permissions).toHaveLength(1);
    expect(state.permissions[0]).toMatchObject({
      action: "shell",
      resources: ["rm -rf build"],
    });
    state = applyEvent(state, event("permission.replied", { requestID: "per_1" }));
    expect(state.permissions).toHaveLength(0);
  });

  it("reads a payload the way the service sent it, as JSON text", () => {
    const payload = JSON.stringify(
      event("session.execution.started", { sessionID: "ses_1" }),
    );
    expect(applyEvent(emptyLive([]), payload).running).toBe(true);
    expect(applyEvent(emptyLive([]), "{oops").running).toBe(false);
  });

  it("routes OpenCode form events only to the pane for the owning session", () => {
    const created = event("form.created", { form: { id: "frm_1", sessionID: "ses_1" } });
    const replied = event("form.replied", { id: "frm_1", sessionID: "ses_1" });
    expect(readChatEvent(created, "ses_1")?.type).toBe("form.created");
    expect(readChatEvent(replied, "ses_1")?.type).toBe("form.replied");
    expect(readChatEvent(created, "ses_other")).toBeNull();
    expect(readChatEvent(replied, "ses_other")).toBeNull();
  });

  it("marks the turn running and then not", () => {
    expect(
      applyEvent(emptyLive([]), event("session.execution.started", {})).running,
    ).toBe(true);
    expect(
      applyEvent(emptyLive([]), event("session.execution.succeeded", {})).running,
    ).toBe(false);
    expect(
      applyEvent(emptyLive([]), event("session.execution.interrupted", {})).running,
    ).toBe(false);
  });

  it("keeps the blocks that were already read from the store", () => {
    const read: ConversationBlock[] = [
      {
        id: "msg_0:text",
        role: "user",
        kind: "text",
        atMs: 1,
        text: "earlier",
        tool: null,
        raw: null,
      },
    ];
    const state = applyEvent(
      emptyLive(read),
      textEvent("text", "delta", "new reply"),
    );
    expect(state.blocks.map((block) => block.text)).toEqual([
      "earlier",
      "new reply",
    ]);
  });
});

describe("applyClaudeLine", () => {
  function line(value: unknown) {
    return JSON.stringify(value);
  }

  function start(id = "m1") {
    return line({
      type: "stream_event",
      event: { type: "message_start", message: { id, content: [] } },
    });
  }

  function delta(kind: "text_delta" | "thinking_delta", text: string) {
    return line({
      type: "stream_event",
      event: { type: "content_block_delta", delta: { type: kind, text } },
    });
  }

  it("accumulates claude's text deltas into one block", () => {
    let state = emptyLive([]);
    state = applyClaudeLine(state, start());
    state = applyClaudeLine(state, delta("text_delta", "hel"));
    state = applyClaudeLine(state, delta("text_delta", "lo"));
    expect(state.blocks).toHaveLength(1);
    expect(state.blocks[0].kind).toBe("text");
    expect(state.blocks[0].text).toBe("hello");
  });

  it("keeps a thought apart from the answer it belongs to", () => {
    let state = emptyLive([]);
    state = applyClaudeLine(state, start());
    state = applyClaudeLine(state, delta("thinking_delta", "hmm"));
    state = applyClaudeLine(state, delta("text_delta", "done"));
    expect(state.blocks.map((block) => block.kind)).toEqual([
      "reasoning",
      "text",
    ]);
  });

  it("settles a block from the whole assistant message", () => {
    let state = emptyLive([]);
    state = applyClaudeLine(state, start("m1"));
    state = applyClaudeLine(state, delta("text_delta", "partial"));
    state = applyClaudeLine(
      state,
      line({
        type: "assistant",
        message: { id: "m1", content: [{ type: "text", text: "complete" }] },
      }),
    );
    const texts = state.blocks
      .filter((block) => block.kind === "text")
      .map((block) => block.text);
    expect(texts).toEqual(["complete"]);
  });

  it("fills a tool block from the result that answers it", () => {
    let state = applyClaudeLine(
      emptyLive([]),
      line({
        type: "assistant",
        message: {
          id: "m1",
          content: [
            { type: "tool_use", id: "t1", name: "Bash", input: { command: "ls" } },
          ],
        },
      }),
    );
    expect(state.blocks[0].tool).toMatchObject({ name: "Bash", status: "running" });
    expect(state.blocks[0].tool?.input).toContain("ls");
    state = applyClaudeLine(
      state,
      line({
        type: "user",
        message: {
          content: [
            { type: "tool_result", tool_use_id: "t1", content: "ok", is_error: false },
          ],
        },
      }),
    );
    expect(state.blocks[0].tool).toMatchObject({ status: "completed", output: "ok" });
  });

  it("turns a tool request into a permission", () => {
    const state = applyClaudeLine(
      emptyLive([]),
      line({
        type: "control_request",
        request_id: "req_1",
        request: {
          subtype: "can_use_tool",
          tool_name: "Bash",
          input: { command: "rm -rf build" },
        },
      }),
    );
    expect(state.permissions).toHaveLength(1);
    expect(state.permissions[0].action).toBe("Bash");
    expect(state.permissions[0].resources.join(" ")).toContain("rm -rf build");
  });

  it("removes the matching Claude question when the CLI cancels the request", () => {
    const state = applyClaudeLine(emptyLive([]), {
      type: "control_request",
      request_id: "req_1",
      request: { subtype: "can_use_tool", tool_name: "AskUserQuestion", input: {} },
    });
    expect(state.permissions[0].action).toBe("AskUserQuestion");
    expect(applyClaudeLine(state, {
      type: "control_cancel_request",
      request_id: "req_1",
    }).permissions).toEqual([]);
  });

  it("starts the turn at init and ends it at result", () => {
    let state = applyClaudeLine(
      emptyLive([]),
      line({ type: "system", subtype: "init", session_id: "s" }),
    );
    expect(state.running).toBe(true);
    state = applyClaudeLine(state, line({ type: "result", subtype: "success" }));
    expect(state.running).toBe(false);
  });

  it("takes the model the CLI reports rather than the one that was asked for", () => {
    // A name the CLI does not know is echoed back as itself, so the pane shows what runs.
    const state = applyClaudeLine(
      emptyLive([]),
      line({ type: "system", subtype: "init", model: "gpt-6.2-sol" }),
    );
    expect(state.model).toBe("gpt-6.2-sol");
  });

  it("ignores a line it does not know, without copying the state", () => {
    const state = emptyLive([]);
    expect(
      applyClaudeLine(state, line({ type: "system", subtype: "status" })),
    ).toBe(state);
    expect(applyClaudeLine(state, "not json")).toBe(state);
    expect(applyClaudeLine(state, 42)).toBe(state);
  });
});
