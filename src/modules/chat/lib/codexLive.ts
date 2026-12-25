import type { ConversationBlock, PermissionRequest, SessionForm } from "@/lib/native";
import type { LiveState } from "./live";

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasOwn(value: Record<string, unknown>, key: string): boolean {
  return Object.keys(value).includes(key);
}

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function addScope(resources: string[], value: unknown): void {
  if (typeof value === "string" && value.length > 0) resources.push(value);
  else if (Array.isArray(value)) {
    for (const item of value) addScope(resources, item);
  }
}

function addObjectScope(resources: string[], value: unknown): void {
  if (record(value) || Array.isArray(value)) resources.push(JSON.stringify(value));
}

function knownPermissions(value: unknown): boolean {
  if (!record(value) || !hasOwn(value, "network") || !hasOwn(value, "fileSystem") || Object.keys(value).some((key) => key !== "network" && key !== "fileSystem")) return false;
  if (value.network != null) {
    if (!record(value.network) || Object.keys(value.network).some((key) => key !== "enabled") || !hasOwn(value.network, "enabled")) return false;
    if (value.network.enabled !== null && typeof value.network.enabled !== "boolean") return false;
  }
  if (value.fileSystem != null) {
    const fs = value.fileSystem;
    if (!record(fs) || Object.keys(fs).some((key) => !["read", "write", "entries", "globScanMaxDepth"].includes(key)) || !hasOwn(fs, "read") || !hasOwn(fs, "write")) return false;
    for (const paths of [fs.read, fs.write]) {
      if (paths !== null && (!Array.isArray(paths) || !paths.every((path) => typeof path === "string" && path.trim()))) return false;
    }
    if (fs.globScanMaxDepth !== undefined && (typeof fs.globScanMaxDepth !== "number" || !Number.isInteger(fs.globScanMaxDepth) || fs.globScanMaxDepth < 0)) return false;
    if (fs.entries !== undefined) {
      if (!Array.isArray(fs.entries) || !fs.entries.every((entry) => {
        if (!record(entry) || Object.keys(entry).some((key) => key !== "path" && key !== "access") ||
          !hasOwn(entry, "access") || typeof entry.access !== "string" || !["read", "write", "deny"].includes(entry.access) ||
          !hasOwn(entry, "path") || !record(entry.path)) return false;
        const path = entry.path;
        if (path.type === "path") return Object.keys(path).every((key) => key === "type" || key === "path") && typeof path.path === "string" && path.path.trim().length > 0;
        if (path.type === "glob_pattern") return Object.keys(path).every((key) => key === "type" || key === "pattern") && typeof path.pattern === "string" && path.pattern.trim().length > 0;
        if (path.type !== "special" || Object.keys(path).some((key) => key !== "type" && key !== "value") || !record(path.value)) return false;
        const special = path.value;
        if (special.kind === "project_roots") return Object.keys(special).every((key) => key === "kind" || key === "subpath") &&
          hasOwn(special, "subpath") && (special.subpath === null || typeof special.subpath === "string");
        return typeof special.kind === "string" && ["root", "minimal", "tmpdir", "slash_tmp"].includes(special.kind) && Object.keys(special).length === 1;
      })) return false;
    }
  }
  return value.network != null || value.fileSystem != null;
}

function fileChangeScope(resources: string[], value: unknown): boolean {
  if (!record(value) || Array.isArray(value) || Object.keys(value).length === 0) return false;
  const paths: string[] = [];
  for (const [path, change] of Object.entries(value)) {
    if (!path.trim() || !record(change) || typeof change.type !== "string" || !["add", "delete", "update"].includes(change.type)) return false;
    if (change.move_path != null && typeof change.move_path !== "string") return false;
    paths.push(JSON.stringify({ path, kind: change.type, move_path: change.move_path ?? null }));
  }
  resources.push(...paths);
  return true;
}

function itemFileChangeScope(resources: string[], state: LiveState, itemId: unknown): boolean {
  if (typeof itemId !== "string") return false;
  const item = state.blocks.find((block) => block.id === `live:codex:${itemId}`);
  if (!item?.tool?.input || item.raw !== '{"type":"fileChange"}') return false;
  try {
    const parsed: unknown = JSON.parse(item.tool.input);
    if (!Array.isArray(parsed) || parsed.length === 0) return false;
    const paths: string[] = [];
    for (const change of parsed) {
      if (!record(change) || typeof change.path !== "string" || !change.path.trim() || !record(change.kind)) return false;
      if (typeof change.kind.type !== "string" || !["add", "delete", "update"].includes(change.kind.type)) return false;
      if (change.kind.move_path != null && typeof change.kind.move_path !== "string") return false;
      paths.push(JSON.stringify({ path: change.path, kind: change.kind }));
    }
    resources.push(...paths);
    return true;
  } catch {
    return false;
  }
}

function codexApprovalScope(state: LiveState, method: string, params: Record<string, unknown>): { resources: string[]; canApprove: boolean } {
  const resources: string[] = [];
  addScope(resources, params.command);
  addScope(resources, params.cwd);
  addScope(resources, params.environmentId);
  addScope(resources, params.kind);
  addScope(resources, params.grantRoot);
  if (record(params.networkApprovalContext)) addObjectScope(resources, params.networkApprovalContext);
  if (record(params.permissions)) addObjectScope(resources, params.permissions);
  if (Array.isArray(params.commandActions)) addObjectScope(resources, params.commandActions);
  if (Array.isArray(params.parsedCmd)) addObjectScope(resources, params.parsedCmd);
  if (Array.isArray(params.proposedExecpolicyAmendment)) addObjectScope(resources, params.proposedExecpolicyAmendment);
  if (Array.isArray(params.proposedNetworkPolicyAmendments)) addObjectScope(resources, params.proposedNetworkPolicyAmendments);

  let scoped = false;
  if (method === "item/fileChange/requestApproval") {
    scoped = itemFileChangeScope(resources, state, params.itemId);
  } else if (method === "applyPatchApproval") {
    scoped = fileChangeScope(resources, params.fileChanges);
  } else if (method === "execCommandApproval") {
    scoped = Array.isArray(params.command) && params.command.length > 0 && params.command.every((arg) => typeof arg === "string") && params.command.some((arg) => arg.trim());
  } else if (method === "item/permissions/requestApproval") {
    scoped = knownPermissions(params.permissions);
  } else if (method === "item/commandExecution/requestApproval") {
    scoped = typeof params.command === "string" && params.command.trim().length > 0;
  }
  return { resources: [...new Set(resources)], canApprove: scoped };
}

function upsert(state: LiveState, block: ConversationBlock): LiveState {
  const found = state.blocks.some((item) => item.id === block.id);
  return { ...state, blocks: found ? state.blocks.map((item) => item.id === block.id ? block : item) : [...state.blocks, block] };
}

function itemBlock(item: Record<string, unknown>, atMs: number): ConversationBlock | null {
  const itemId = text(item.id);
  if (!itemId) return null;
  const id = `live:codex:${itemId}`;
  const base = { id, atMs, text: null, tool: null, raw: null };
  if (item.type === "agentMessage" || item.type === "plan") {
    return { ...base, role: "assistant", kind: "text", text: text(item.text) };
  }
  if (item.type === "reasoning") {
    const lines = Array.isArray(item.summary) ? item.summary : [];
    return { ...base, role: "assistant", kind: "reasoning", text: lines.filter((line): line is string => typeof line === "string").join("\n") };
  }
  if (item.type === "userMessage" && Array.isArray(item.content)) {
    return { ...base, role: "user", kind: "text", text: item.content.filter(record).map((part) => text(part.text) ?? "").join("\n") };
  }
  const name = item.type === "commandExecution" ? "shell"
    : item.type === "fileChange" ? "edit"
    : item.type === "webSearch" ? "web_search"
    : text(item.tool);
  if (!name) return null;
  const status = item.status === "completed" ? "completed"
    : item.status === "failed" || item.status === "declined" || item.success === false ? "error" : "running";
  return {
    ...base, role: "tool", kind: "tool",
    raw: item.type === "fileChange" ? '{"type":"fileChange"}' : null,
    tool: {
      name, status,
      input: item.type === "fileChange" ? JSON.stringify(item.changes ?? []) : text(item.command) ?? JSON.stringify(item.arguments ?? item.changes ?? item.prompt ?? {}),
      output: text(item.aggregatedOutput) ?? (item.result === undefined ? null : JSON.stringify(item.result)),
      childSessionId: Array.isArray(item.receiverThreadIds) ? text(item.receiverThreadIds[0]) : undefined,
    },
  };
}

/** Apply only the app-server records belonging to this pane's thread. Routing is done by the host. */
export function applyCodexRecord(state: LiveState, value: unknown): LiveState {
  if (!record(value) || !record(value.params)) return state;
  const params = value.params;
  const method = text(value.method);
  const atMs = typeof value.emittedAtMs === "number" ? value.emittedAtMs : Date.now();
  if (method === "turn/started") return { ...state, running: true, error: undefined, codexTurn: record(params.turn) ? text(params.turn.id) ?? undefined : undefined };
  if (method === "turn/completed") {
    const turn = record(params.turn) ? params.turn : {};
    if (state.codexTurn && typeof turn.id === "string" && turn.id !== state.codexTurn) return state;
    const error = record(turn.error) ? text(turn.error.message) : null;
    return { ...state, running: false, permissions: [], error: error ?? undefined, codexTurn: undefined };
  }
  if (method === "error") {
    const error = record(params.error) ? text(params.error.message) : text(params.message);
    return error ? { ...state, error } : state;
  }
  if (method === "item/agentMessage/delta" || method === "item/reasoning/summaryTextDelta" || method === "item/reasoning/textDelta") {
    const itemId = text(params.itemId);
    const delta = text(params.delta);
    if (!itemId || delta === null) return state;
    const id = `live:codex:${itemId}`;
    const existing = state.blocks.find((block) => block.id === id);
    return upsert(state, { id, role: "assistant", kind: method === "item/agentMessage/delta" ? "text" : "reasoning", atMs: existing?.atMs ?? atMs, text: `${existing?.text ?? ""}${delta}`, tool: null, raw: null });
  }
  if ((method === "item/started" || method === "item/completed") && record(params.item)) {
    const block = itemBlock(params.item, atMs);
    if (block === null) return state;
    // The server's user echo settles this send, not a second bubble with the same words.
    const kept = block.role === "user" ? { ...state, blocks: state.blocks.filter((item) => !(item.id.startsWith("live:user:") && item.text === block.text)) } : state;
    return upsert(kept, block);
  }
  if (method === "item/commandExecution/outputDelta") {
    const id = `live:codex:${String(params.itemId ?? "")}`;
    const block = state.blocks.find((block) => block.id === id);
    if (!block?.tool || typeof params.delta !== "string") return state;
    return upsert(state, { ...block, tool: { ...block.tool, output: `${block.tool.output ?? ""}${params.delta}` } });
  }
  if (method === "serverRequest/resolved") {
    const id = JSON.stringify(params.requestId);
    return { ...state, permissions: state.permissions.filter((request) => request.id !== id) };
  }
  if (value.id !== undefined && method && (method.endsWith("/requestApproval") || method === "item/tool/requestUserInput" || method === "execCommandApproval" || method === "applyPatchApproval")) {
    const id = JSON.stringify(value.id);
    if (state.permissions.some((request) => request.id === id)) return state;
    if (method === "item/tool/requestUserInput") {
      return { ...state, permissions: [...state.permissions, { id, action: method, resources: [], message: text(params.reason), input: params }] };
    }
    const scope = codexApprovalScope(state, method, params);
    return { ...state, permissions: [...state.permissions, { id, action: method, ...scope, message: text(params.reason), input: params }] };
  }
  return state;
}

export function codexQuestionForm(request: PermissionRequest): SessionForm | null {
  if (request.action !== "item/tool/requestUserInput" || !record(request.input) || !Array.isArray(request.input.questions)) return null;
  return {
    id: request.id, title: "",
    fields: request.input.questions.filter(record).map((question) => ({
      key: String(question.id ?? ""), title: text(question.question) ?? "", required: true,
      ...{
        type: "string" as const, secret: question.isSecret === true, custom: question.isOther === true || question.options == null,
        options: Array.isArray(question.options) ? question.options.filter(record).map((option) => ({ value: String(option.label ?? ""), label: String(option.label ?? ""), description: text(option.description) ?? undefined })) : undefined,
      },
    })),
  };
}
