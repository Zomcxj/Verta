// Probe-only transport. Unknown IPC is rejected; no command can reach Tauri or an agent.
const questions = [
  { id: "format", question: "Format?", options: [{ label: "Brief" }, { label: "Detailed" }] },
  { id: "sections", question: "Sections?", multiSelect: true, options: [{ label: "API" }, { label: "Notes" }] },
];
const fields = [
  { key: "format", title: "Format?", type: "string", options: [{ value: "Brief", label: "Brief" }, { value: "Detailed", label: "Detailed" }] },
  { key: "sections", title: "Sections?", type: "multiselect", options: [{ value: "API", label: "API" }, { value: "Notes", label: "Notes" }] },
];
// Vite can load this shim through both optimized dependencies and source aliases.
// Keep one capture buffer across those module instances.
const shared = window as unknown as { questionCalls?: { command: string; args: Record<string, unknown> }[]; questionReplied?: Set<string> };
export const calls = shared.questionCalls ??= [];
const replied = shared.questionReplied ??= new Set<string>();
export async function listen() { return () => {}; }
export async function emit() {}
export function isTauri() { return false; }
export function getCurrentWebview() { return { onDragDropEvent: async () => () => {} }; }
export function convertFileSrc() { throw new Error("File access disabled in question probe"); }
export class Resource {
  constructor(public rid: number) {}
  async close() {}
}
export async function addPluginListener() { throw new Error("Plugins disabled in question probe"); }
export async function invoke(command: string, args: Record<string, unknown> = {}): Promise<unknown> {
  if (["codex_permission_reply", "claude_permission_reply", "chat_form_reply"].includes(command)) {
    calls.push({ command, args });
    const recovery = new URLSearchParams(location.search).get("recovery");
    if (recovery && calls.length === 1) {
      if (recovery === "stale") {
        replied.add(String(args.formId ?? args.requestId));
        throw new Error(command === "chat_form_reply" ? "opencode service returned 404 Not Found" : "request is no longer pending");
      }
      throw new Error("reply failed: connection reset");
    }
    replied.add(String(args.formId ?? args.requestId));
    return;
  }
  switch (command) {
    case "codex_state": return { installed: true, running: false, pending: ["submit", "skip"].filter((kind) => !replied.has(`req-${kind}`)).map((kind) => ({ id: `req-${kind}`, method: "item/tool/requestUserInput", params: { questions } })), models: [] };
    case "claude_state": return { installed: true, busy: false, running: false, pending: ["submit", "skip"].map((kind) => ({ id: `req-${kind}`, action: "AskUserQuestion", resources: [], input: { questions } })) };
    case "chat_forms": return ["submit", "skip"].filter((kind) => !replied.has(`frm_${kind}`)).map((kind) => ({ id: `frm_${kind}`, title: "Question", fields }));
    case "agent_conversation": return { blocks: [], hasMore: false, nextCursor: null };
    case "chat_turns": return [];
    case "agent_panel": return { jobs: [], tasks: [], model: null };
    case "running_sessions": return {};
    case "chat_watch": case "chat_unwatch": case "codex_close": case "claude_close": return;
    // Settings are unrelated to question routing; no provider or filesystem is consulted.
    case "claude_settings": case "claude_options": case "chat_model": case "chat_models": throw new Error("settings unavailable in isolated probe");
    default: throw new Error(`Unexpected isolated IPC: ${command}`);
  }
}
