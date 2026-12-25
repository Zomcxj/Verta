import type { ContextUsage } from "@/lib/native";

/**
 * Context usage is answered by the agent's own service or RPC, which can take seconds to wake on
 * a cold session. The last reading is kept under one key so opening the pane again can show it at
 * once, then replace it when the agent answers. A corrupt entry is dropped rather than shown.
 */
const KEY = "verta:chat:context-usage";

function storage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

function keyFor(tool: string, sessionId: string): string {
  return `${tool}:${sessionId}`;
}

export function readContextUsage(tool: string, sessionId: string): ContextUsage | null {
  const store = storage();
  if (store === null) return null;
  try {
    const raw = store.getItem(KEY);
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const value = parsed[keyFor(tool, sessionId)];
    if (
      typeof value !== "object" || value === null ||
      typeof (value as ContextUsage).used !== "number"
    ) return null;
    return value as ContextUsage;
  } catch {
    return null;
  }
}

export function writeContextUsage(tool: string, sessionId: string, usage: ContextUsage | null): void {
  const store = storage();
  if (store === null) return;
  try {
    const raw = store.getItem(KEY);
    const parsed = raw === null ? {} : JSON.parse(raw) as Record<string, unknown>;
    if (usage === null) delete parsed[keyFor(tool, sessionId)];
    else parsed[keyFor(tool, sessionId)] = usage;
    store.setItem(KEY, JSON.stringify(parsed));
  } catch {
    // A full or disabled store must not get in the way of reading the conversation.
  }
}

export function createContextUsageEpoch() {
  let epoch = 0;
  return {
    capture: () => epoch,
    invalidate: () => { epoch += 1; },
    isCurrent: (captured: number) => captured === epoch,
  };
}
