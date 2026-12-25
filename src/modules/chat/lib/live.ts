import type { ConversationBlock, PermissionRequest } from "@/lib/native";

/**
 * What the pane knows about a session while it is being worked on.
 *
 * `blocks` is everything on screen: the transcript read from the store, with the turn in flight
 * appended to it. `permissions` is what the agent is waiting for a decision on.
 */
export type LiveState = {
  running: boolean;
  blocks: ConversationBlock[];
  permissions: PermissionRequest[];
  /**
   * The claude message whose deltas are being appended. Its `message_start` names it, and the
   * `assistant` line that settles it carries the same id - so the streamed block and the settled
   * block are the same block, not two.
   */
  streamingMessage?: string;
  /**
   * The model the CLI says it is running, from its own `init` line.
   *
   * It is shown rather than the reader's choice because the two can differ: a name the CLI does
   * not know is echoed back as itself, and a fallback model is announced here too.
   */
  model?: string;
  error?: string;
  codexTurn?: string;
};

/** A transcript that has just been read, with nothing running and nothing to approve. */
export function emptyLive(blocks: ConversationBlock[]): LiveState {
  return { running: false, blocks, permissions: [] };
}

type Event = {
  type: string;
  created: number;
  data: Record<string, unknown>;
};

export function readChatEvent(payload: unknown, sessionId?: string): Event | null {
  // The Rust side forwards the service's own text, so a payload arrives as JSON text.
  let value = payload;
  if (typeof value === "string") {
    try {
      value = JSON.parse(value);
    } catch {
      return null;
    }
  }
  if (typeof value !== "object" || value === null) return null;
  const record = value as { type?: unknown; created?: unknown; data?: unknown };
  if (typeof record.type !== "string") return null;
  if (typeof record.data !== "object" || record.data === null) return null;
  const data = record.data as Record<string, unknown>;
  if (sessionId !== undefined) {
    const form = data.form;
    const owner = data.sessionID ?? (record.type === "form.created" && typeof form === "object" && form !== null
      ? (form as { sessionID?: unknown }).sessionID
      : undefined);
    if (owner !== sessionId) return null;
  }
  return {
    type: record.type,
    created: typeof record.created === "number" ? record.created : 0,
    data,
  };
}

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

/** The text of a tool answer, which arrives as content blocks. */
function contentText(value: unknown): string | null {
  if (!Array.isArray(value)) return null;
  const parts = value
    .map((item) =>
      typeof item === "object" && item !== null
        ? text((item as { text?: unknown }).text)
        : null,
    )
    .filter((part): part is string => part !== null);
  return parts.length === 0 ? null : parts.join("\n");
}

/**
 * Apply one `chat://event` payload.
 *
 * A type this build does not know returns the same state object: the event stream carries more
 * kinds than the pane draws, and a turn is settled from the store when it ends, so a kind that
 * arrives without a rule costs at worst a moment of freshness - never a wrong transcript.
 */
export function applyEvent(state: LiveState, payload: unknown): LiveState {
  const event = readChatEvent(payload);
  if (event === null) return state;
  const { data } = event;
  const callId = text(data.id);

  switch (event.type) {
    case "session.execution.started":
      return state.running ? state : { ...state, running: true };
    case "session.execution.succeeded":
    case "session.execution.failed":
    case "session.execution.interrupted":
      return state.running ? { ...state, running: false } : state;

    case "session.text.started":
    case "session.text.delta":
    case "session.text.ended":
      return withText(state, event, "text");
    case "session.reasoning.started":
    case "session.reasoning.delta":
    case "session.reasoning.ended":
      return withText(state, event, "reasoning");

    case "session.tool.input.started": {
      if (callId === null || state.blocks.some((block) => block.id === callId)) {
        return state;
      }
      return {
        ...state,
        blocks: [
          ...state.blocks,
          {
            id: callId,
            role: "tool",
            kind: "tool",
            atMs: event.created,
            text: null,
            tool: {
              name: text(data.name) ?? "tool",
              status: "running",
              input: null,
              output: null,
            },
            raw: null,
          },
        ],
      };
    }
    case "session.tool.input.delta":
      return withTool(state, callId, (tool) => ({
        ...tool,
        input: `${tool.input ?? ""}${text(data.text) ?? ""}`,
      }));
    case "session.tool.input.ended":
      return withTool(state, callId, (tool) => ({
        ...tool,
        input: text(data.text) ?? tool.input,
      }));
    case "session.tool.called":
      return withTool(state, callId, (tool) => ({
        ...tool,
        input:
          data.input === undefined || data.input === null
            ? tool.input
            : JSON.stringify(data.input),
      }));
    case "session.tool.success":
      return withTool(state, callId, (tool) => ({
        ...tool,
        status: "completed",
        output: contentText(data.content) ?? tool.output,
      }));
    case "session.tool.failed":
      return withTool(state, callId, (tool) => ({
        ...tool,
        status: "error",
        output: contentText(data.content) ?? text(data.error) ?? tool.output,
      }));

    case "permission.asked": {
      const id = text(data.id);
      if (id === null || state.permissions.some((request) => request.id === id)) {
        return state;
      }
      const resources = Array.isArray(data.resources)
        ? data.resources.filter((item): item is string => typeof item === "string")
        : [];
      return {
        ...state,
        permissions: [
          ...state.permissions,
          {
            id,
            action: text(data.action) ?? "",
            resources,
            message: text(data.message),
            input: null,
          },
        ],
      };
    }
    case "permission.replied": {
      const id = text(data.requestID) ?? text(data.id);
      if (id === null || !state.permissions.some((request) => request.id === id)) {
        return state;
      }
      return {
        ...state,
        permissions: state.permissions.filter((request) => request.id !== id),
      };
    }

    default:
      return state;
  }
}

export function applyPiRecord(state: LiveState, record: unknown): LiveState {
  if (typeof record !== "object" || record === null) return state;
  const event = record as Record<string, unknown>;
  const type = typeof event.type === "string" ? event.type : "";
  if (type === "agent_start") return { ...state, running: true };
  if (type === "agent_settled") return { ...state, running: false };
  if (type === "extension_ui_response") {
    return state;
  }
  if (type === "message_update" && isRecord(event.assistantMessageEvent)) {
    const update = event.assistantMessageEvent;
    const index = typeof update.contentIndex === "number" ? update.contentIndex : 0;
    const kind = update.type === "thinking_delta" ? "reasoning" : update.type === "text_delta" ? "text" : null;
    if (kind === null || typeof update.delta !== "string") return state;
    // The message id is part of the block id. Without it every turn of a conversation streamed
    // into the same two blocks, because Pi restarts `contentIndex` at 0 for each message - so a
    // second answer replaced the first on screen instead of following it.
    const messageId = piMessageId(update) ?? piMessageId(event) ?? "current";
    const id = `live:pi:${messageId}:${index}:${kind}`;
    const existing = state.blocks.find((block) => block.id === id);
    const block: ConversationBlock = { id, role: "assistant", kind, atMs: Date.now(), text: `${existing?.text ?? ""}${update.delta}`, tool: null, raw: null };
    if (existing) {
      return { ...state, blocks: state.blocks.map((item) => item.id === id ? block : item) };
    }
    // Pi streams a message's parts by content index, but a later part can start before an earlier
    // one is announced: inserting by index keeps a thought above the answer it precedes instead of
    // leaving the text first until the turn settles.
    const prefix = `live:pi:${messageId}:`;
    const at = state.blocks.findIndex(
      (item) => item.id.startsWith(prefix) && piContentIndex(item.id) > index,
    );
    const blocks = at === -1
      ? [...state.blocks, block]
      : [...state.blocks.slice(0, at), block, ...state.blocks.slice(at)];
    return { ...state, blocks };
  }
  if (type === "message_end" && isRecord(event.message)) {
    const message = event.message;
    if (message.role === "assistant" && Array.isArray(message.content)) {
      const atMs = typeof message.timestamp === "number" ? message.timestamp : Date.now();
      const id = typeof message.id === "string" ? message.id : `pi-assistant:${state.blocks.length}`;
      const settled = message.content.flatMap((item, index): ConversationBlock[] => {
        if (!isRecord(item)) return [];
        if (item.type === "text" && typeof item.text === "string") return [{ id: `${id}:${index}`, role: "assistant", kind: "text", atMs, text: item.text, tool: null, raw: null }];
        if (item.type === "thinking" && typeof item.thinking === "string") return [{ id: `${id}:${index}`, role: "assistant", kind: "reasoning", atMs, text: item.thinking, tool: null, raw: null }];
        return [];
      });
      // Only this message's streamed blocks are settled: the pattern carries the message id, so a
      // previous turn's blocks are left where they are.
      const streaming = new RegExp(`^live:pi:${escapeRegExp(id)}:\\d+:`);
      return { ...state, blocks: [...state.blocks.filter((block) => !streaming.test(block.id)), ...settled] };
    }
    if (message.role === "user") {
      const atMs = typeof message.timestamp === "number" ? message.timestamp : Date.now();
      const text = userMessageText(message.content);
      // A queued follow-up is shown as soon as it is accepted; the RPC copy settles that same
      // bubble rather than adding a second one when the agent finally records the message.
      //
      // Both optimistic prefixes are matched. The pane's own is `live:user:`; pi's echo of the
      // same message is `live:pi:user:`, and matching only the first left the reader looking at
      // their message twice until the next read from the store collapsed the pair.
      const kept = state.blocks.filter((block) => !(
        (block.id.startsWith("live:user:") || block.id.startsWith("live:pi:user:")) &&
        block.role === "user" &&
        block.text === text
      ));
      return { ...state, blocks: [...kept, { id: `live:pi:user:${atMs}:${kept.length}`, role: "user", kind: "text", atMs, text, tool: null, raw: null }] };
    }
  }
  if (type === "tool_execution_start") {
    const id = String(event.toolCallId ?? "");
    if (!id) return state;
    return {
      ...state,
      blocks: [...state.blocks, { id: `live:pi:tool:${id}`, role: "tool", kind: "tool", atMs: Date.now(), text: null, tool: { name: String(event.toolName ?? "tool"), status: "running", input: JSON.stringify(event.args ?? {}), output: null }, raw: null }],
    };
  }
  if (type === "tool_execution_end") {
    const id = String(event.toolCallId ?? "");
    return {
      ...state,
      blocks: state.blocks.map((block) => block.id === `live:pi:tool:${id}` && block.tool ? { ...block, tool: { ...block.tool, status: event.isError === true ? "error" : "completed", output: contentText((event.result as Record<string, unknown> | undefined)?.content) } } : block),
      permissions: state.permissions,
    };
  }
  if (type === "extension_ui_request" && ["select", "confirm", "input", "editor"].includes(String(event.method))) {
    const request: PermissionRequest = { id: String(event.id ?? ""), action: String(event.method), resources: Array.isArray(event.options) ? event.options.filter((item): item is string => typeof item === "string") : [], message: typeof event.message === "string" ? event.message : null, input: event, receivedAt: Date.now(), timeoutMs: typeof event.timeout === "number" ? event.timeout : undefined };
    if (request.id && !state.permissions.some((item) => item.id === request.id)) {
      return { ...state, permissions: [...state.permissions, request] };
    }
    return state;
  }
  return state;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function userMessageText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content.filter(isRecord).filter((part) => part.type === "text").map((part) => String(part.text ?? "")).join("\n");
}

/**
 * One block per message and kind: the deltas of a reply all land in the same block.
 *
 * A `delta` appends, and an event that carries the whole text (as `ended` can) replaces it - the
 * difference is visible in the payload, not in the event name, so both are handled the same way.
 */
function withText(state: LiveState, event: Event, kind: "text" | "reasoning"): LiveState {
  const message = text(event.data.assistantMessageID) ?? "live";
  const id = `live:${message}:${kind}`;
  const delta = text(event.data.text);
  const index = state.blocks.findIndex((block) => block.id === id);
  if (index === -1) {
    return {
      ...state,
      blocks: [
        ...state.blocks,
        {
          id,
          role: "assistant",
          kind,
          atMs: event.created,
          text: delta ?? "",
          tool: null,
          raw: null,
        },
      ],
    };
  }
  if (delta === null) return state;
  const blocks = state.blocks.slice();
  blocks[index] = {
    ...blocks[index],
    text: `${blocks[index].text ?? ""}${delta}`,
  };
  return { ...state, blocks };
}

/** Update the tool block one call owns, if that call has been seen. */
function withTool(
  state: LiveState,
  callId: string | null,
  update: (tool: NonNullable<ConversationBlock["tool"]>) => NonNullable<ConversationBlock["tool"]>,
): LiveState {
  if (callId === null) return state;
  const index = state.blocks.findIndex((block) => block.id === callId);
  if (index === -1) return state;
  const block = state.blocks[index];
  if (block.tool === null) return state;
  const blocks = state.blocks.slice();
  blocks[index] = { ...block, tool: update(block.tool) };
  return { ...state, blocks };
}

// ---------------------------------------------------------------------------
// claude
// ---------------------------------------------------------------------------

/**
 * Apply one line of claude's stream-json output.
 *
 * claude has no event bus: the lines are the CLI's own protocol, and the shapes the pane uses are
 * `system:init`, the `stream_event` deltas, the settled `assistant` message, the `user` line that
 * carries a tool's result, `control_request` for a tool that needs approval, and `result` at the
 * end of a turn. Anything else - status lines, cost updates - returns the same state.
 */
export function applyClaudeLine(state: LiveState, line: unknown): LiveState {
  let value = line;
  if (typeof value === "string") {
    try {
      value = JSON.parse(value);
    } catch {
      return state;
    }
  }
  if (typeof value !== "object" || value === null) return state;
  const record = value as Record<string, unknown>;
  const type = typeof record.type === "string" ? record.type : null;
  if (type === null) return state;

  switch (type) {
    case "system": {
      if (record.subtype !== "init") return state;
      // The `init` line is also where the CLI names the model it will actually use.
      const model = typeof record.model === "string" ? record.model : state.model;
      if (state.running && model === state.model) return state;
      return { ...state, running: true, model };
    }
    case "stream_event":
      return withClaudeDelta(state, record.event);
    case "assistant":
      return withClaudeAssistant(state, record.message);
    case "user":
      return withClaudeToolResult(state, record.message);
    case "control_request":
      return withClaudeRequest(state, record);
    case "control_cancel_request": {
      const id = text(record.request_id);
      if (!state.permissions.some((request) => request.id === id)) return state;
      return { ...state, permissions: state.permissions.filter((request) => request.id !== id) };
    }
    case "result":
      return state.running || state.permissions.length > 0
        ? { ...state, running: false, permissions: [] }
        : state;
    default:
      return state;
  }
}

/** One token chunk of the reply or of the thought behind it. */
function withClaudeDelta(state: LiveState, event: unknown): LiveState {
  if (typeof event !== "object" || event === null) return state;
  const record = event as { type?: unknown; message?: unknown; delta?: unknown };
  if (record.type === "message_start") {
    const id = messageIdOf(record.message) ?? state.streamingMessage;
    return id === undefined || id === state.streamingMessage
      ? state
      : { ...state, streamingMessage: id };
  }
  if (record.type !== "content_block_delta") return state;
  const delta = record.delta;
  if (typeof delta !== "object" || delta === null) return state;
  const { type, text } = delta as { type?: unknown; text?: unknown };
  if (typeof text !== "string") return state;
  const kind =
    type === "thinking_delta"
      ? "reasoning"
      : type === "text_delta"
        ? "text"
        : null;
  if (kind === null) return state;
  return withClaudeText(state, kind, text, false);
}

/** The whole message, which settles whatever the deltas had accumulated. */
function withClaudeAssistant(state: LiveState, message: unknown): LiveState {
  if (typeof message !== "object" || message === null) return state;
  const record = message as { id?: unknown; content?: unknown };
  const id = messageIdOf(message) ?? state.streamingMessage ?? "current";
  if (!Array.isArray(record.content)) return state;
  let next: LiveState = { ...state, streamingMessage: id };
  for (const item of record.content) {
    if (typeof item !== "object" || item === null) continue;
    const block = item as {
      type?: unknown;
      text?: unknown;
      thinking?: unknown;
      id?: unknown;
      name?: unknown;
      input?: unknown;
    };
    if (block.type === "text" && typeof block.text === "string") {
      next = withClaudeText(next, "text", block.text, true);
    } else if (block.type === "thinking" && typeof block.thinking === "string") {
      next = withClaudeText(next, "reasoning", block.thinking, true);
    } else if (block.type === "tool_use" && typeof block.id === "string") {
      next = withClaudeTool(next, block.id, {
        name: typeof block.name === "string" ? block.name : "tool",
        status: "running",
        input:
          block.input === undefined || block.input === null
            ? null
            : JSON.stringify(block.input),
        output: null,
      });
    }
  }
  return next;
}

/** The line that answers a tool call. */
function withClaudeToolResult(state: LiveState, message: unknown): LiveState {
  if (typeof message !== "object" || message === null) return state;
  const content = (message as { content?: unknown }).content;
  if (!Array.isArray(content)) return state;
  let next = state;
  for (const item of content) {
    if (typeof item !== "object" || item === null) continue;
    const result = item as {
      type?: unknown;
      tool_use_id?: unknown;
      content?: unknown;
      is_error?: unknown;
    };
    if (result.type !== "tool_result" || typeof result.tool_use_id !== "string") {
      continue;
    }
    const output =
      typeof result.content === "string"
        ? result.content
        : contentText(result.content);
    next = withClaudeTool(next, result.tool_use_id, (tool) => ({
      ...tool,
      status: result.is_error === true ? "error" : "completed",
      output: output ?? tool.output,
    }));
  }
  return next;
}

/** A tool that stopped to ask. */
function withClaudeRequest(state: LiveState, record: Record<string, unknown>): LiveState {
  const requestId =
    typeof record.request_id === "string" ? record.request_id : null;
  const request = record.request;
  if (requestId === null || typeof request !== "object" || request === null) {
    return state;
  }
  const asked = request as { subtype?: unknown; tool_name?: unknown; input?: unknown };
  if (asked.subtype !== "can_use_tool") return state;
  if (state.permissions.some((pending) => pending.id === requestId)) return state;
  const resources: string[] = [];
  if (typeof asked.input === "object" && asked.input !== null) {
    for (const value of Object.values(asked.input)) {
      if (typeof value === "string") resources.push(value);
      else if (Array.isArray(value)) {
        for (const item of value) {
          if (typeof item === "string") resources.push(item);
        }
      }
    }
  }
  return {
    ...state,
    permissions: [
      ...state.permissions,
      {
        id: requestId,
        action: typeof asked.tool_name === "string" ? asked.tool_name : "tool",
        resources,
        message: null,
        input: asked.input ?? null,
      },
    ],
  };
}

/** Append to, or replace, the block one message keeps for one kind of content. */
function withClaudeText(
  state: LiveState,
  kind: "text" | "reasoning",
  text: string,
  replace: boolean,
): LiveState {
  const id = `live:${state.streamingMessage ?? "current"}:${kind}`;
  const index = state.blocks.findIndex((block) => block.id === id);
  if (index === -1) {
    const block: ConversationBlock = {
      id,
      role: "assistant",
      kind,
      atMs: Date.now(),
      text,
      tool: null,
      raw: null,
    };
    // A thought that settles after the answer has already streamed still belongs above it: the
    // order is the message's, not the order the two happened to arrive in.
    if (kind === "reasoning") {
      const textId = `live:${state.streamingMessage ?? "current"}:text`;
      const at = state.blocks.findIndex((item) => item.id === textId);
      if (at !== -1) {
        return {
          ...state,
          blocks: [...state.blocks.slice(0, at), block, ...state.blocks.slice(at)],
        };
      }
    }
    return { ...state, blocks: [...state.blocks, block] };
  }
  const blocks = state.blocks.slice();
  blocks[index] = {
    ...blocks[index],
    text: replace ? text : `${blocks[index].text ?? ""}${text}`,
  };
  return { ...state, blocks };
}

/** Upsert one tool block, keyed by the call's own id. */
function withClaudeTool(
  state: LiveState,
  callId: string,
  update:
    | NonNullable<ConversationBlock["tool"]>
    | ((tool: NonNullable<ConversationBlock["tool"]>) => NonNullable<ConversationBlock["tool"]>),
): LiveState {
  const index = state.blocks.findIndex((block) => block.id === callId);
  if (index === -1) {
    if (typeof update === "function") return state;
    return {
      ...state,
      blocks: [
        ...state.blocks,
        {
          id: callId,
          role: "tool",
          kind: "tool",
          atMs: Date.now(),
          text: null,
          tool: update,
          raw: null,
        },
      ],
    };
  }
  const block = state.blocks[index];
  if (block.tool === null) return state;
  const blocks = state.blocks.slice();
  blocks[index] = {
    ...block,
    tool: typeof update === "function" ? update(block.tool) : update,
  };
  return { ...state, blocks };
}

/** The id Pi gives one message, wherever the shape puts it. */
function piMessageId(value: Record<string, unknown>): string | undefined {
  for (const key of ["messageId", "id", "messageID"]) {
    const found = value[key];
    if (typeof found === "string" && found !== "") return found;
  }
  const nested = value.message;
  if (isRecord(nested)) return piMessageId(nested);
  return undefined;
}

/** A string a `RegExp` treats literally. */
function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** The content index a streamed pi block was written at, for ordering one message's parts. */
function piContentIndex(id: string): number {
  const parts = id.split(":");
  const index = Number(parts[3]);
  return Number.isFinite(index) ? index : Number.MAX_SAFE_INTEGER;
}

/** The id claude gives one message, when the shape carries one. */
function messageIdOf(message: unknown): string | undefined {
  if (typeof message !== "object" || message === null) return undefined;
  const id = (message as { id?: unknown }).id;
  return typeof id === "string" ? id : undefined;
}
