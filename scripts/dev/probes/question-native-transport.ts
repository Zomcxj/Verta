// Only the isolated Vite entry aliases Tauri to this module. Replies are NEVER mocked.
import { invoke as syntheticInvoke } from "./question-transport";
export { emit, getCurrentWebview, convertFileSrc, Resource, addPluginListener } from "./question-transport";
export function isTauri() { return false; }
type Case = { agent: string; action: string; command: string; body: Record<string, unknown>; retryOnError: boolean };
type Step = { ok: boolean; value: unknown; error: string | null };
const shared = window as unknown as { nativeQuestionProbe?: {
  current: Case | null; steps: Step[]; pendingCounts: number[]; replied: boolean;
} };
export const probe = shared.nativeQuestionProbe ??= {
  current: null as Case | null,
  steps: [] as Step[],
  pendingCounts: [] as number[],
  replied: false,
};
function fixtureId() {
  const body = probe.current?.body ?? {};
  if (probe.current?.agent === "codex") {
    try { return JSON.parse(String(body.requestId)); } catch { return String(body.requestId ?? ""); }
  }
  return String(body.requestId ?? body.formId ?? "question-request");
}
function questionInput() {
  return { questions: [
    { question: "Format?", options: [{ label: "Brief" }, { label: "Detailed" }] },
    { question: "Sections?", multiSelect: true, options: [{ label: "API" }, { label: "Notes" }] },
  ] };
}
export async function listen<T>(event: string, handler: (event: { payload: T }) => void) {
  if (event === "pi://event" && probe.current?.agent === "pi") {
    queueMicrotask(() => {
      const current = probe.current;
      const sessionId = current?.body.sessionId;
      if (current?.action === "ask_submit" || current?.action === "ask_skip") {
        handler({ payload: {
          sessionId,
          record: {
            type: "extension_ui_request",
            id: `ask:${fixtureId()}`,
            method: "select",
            questions: [{ title: "Held choice?", method: "select", options: ["A\nB"] }],
          },
        } as T });
        return;
      }
      const requestIds = current?.action === "extension_multi"
        ? ["question-request-1", "question-request-2"]
        : [fixtureId()];
      for (const [index, id] of requestIds.entries()) {
        handler({ payload: {
          sessionId,
          record: {
            type: "extension_ui_request",
            id,
            method: "select",
            options: [current?.action === "extension_multi" ? index === 0 ? "First" : "Second" : "A\nB"],
            message: "Fixture choice?",
          },
        } as T });
      }
    });
  }
  return () => {};
}
export function nativeInvoke<T = unknown>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  return (window as any).__TAURI_INTERNALS__.invoke(command, args);
}
export async function invoke(command: string, args: Record<string, unknown> = {}) {
  if (["codex_permission_reply", "claude_permission_reply", "chat_form_reply", "pi_answer_ask", "pi_extension_reply"].includes(command)) {
    if (command !== probe.current?.command || args.sessionId !== probe.current.body.sessionId) throw new Error("Unexpected native fixture reply");
    if (command === "pi_extension_reply" && probe.current.action === "extension_multi") {
      const requestIds = probe.current.body.requestIds;
      if (!Array.isArray(requestIds) || !requestIds.includes(args.requestId)) throw new Error("Unexpected native fixture card reply");
    }
    try {
      const value = await nativeInvoke(command, args);
      probe.steps.push({ ok: true, value: value ?? null, error: null });
      probe.replied = true;
      return value;
    } catch (error) {
      probe.steps.push({ ok: false, value: null, error: String(error) });
      if (String(error).includes("no longer pending")) probe.replied = true;
      throw error;
    } finally {
       probe.pendingCounts.push(await nativeInvoke<number>("native_harness_pending_count", { agent: probe.current?.agent, sessionId: args.sessionId }));
    }
  }
  if (command === "codex_state") return {
    installed: true, running: false, models: [],
    pending: probe.replied ? [] : [{ id: fixtureId(), method: "item/tool/requestUserInput", params: {
      questions: [{ id: "choice", question: "Fixture choice?", options: [{ label: "A\nB" }] }],
    } }],
  };
  if (command === "claude_state") return {
    installed: true, busy: false, running: false, permission: null,
    pending: probe.replied ? [] : [{ id: fixtureId(), action: "AskUserQuestion", resources: [], message: null, input: questionInput() }],
  };
  if (command === "chat_forms") return probe.replied ? [] : [{
    id: fixtureId(), sessionID: probe.current?.body.sessionId, title: "Fixture question",
    fields: [
      { key: "choice", title: "Format?", type: "string", options: [{ value: "Brief", label: "Brief" }, { value: "Detailed", label: "Detailed" }] },
      { key: "confirm", title: "Confirm?", type: "boolean", required: true },
    ],
  }];
  if (command === "pi_state") return { running: false, model: null, thinkingLevel: "medium", isStreaming: false, models: [], contextUsage: null };
  if (command === "claude_settings") return { model: null, effort: null, models: [], efforts: [] };
  if (command === "claude_options") return { model: null, effort: null, permission: null };
  if (command === "chat_directory") return null;
  if (command === "chat_model") return { model: null, providerID: null, variant: null, variants: [] };
  if (command === "chat_models") return [];
  return syntheticInvoke(command, args);
}
