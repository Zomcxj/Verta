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

function asEvent(payload: unknown): Event | null {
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
  return {
    type: record.type,
    created: typeof record.created === "number" ? record.created : 0,
    data: record.data as Record<string, unknown>,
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
  const event = asEvent(payload);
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
