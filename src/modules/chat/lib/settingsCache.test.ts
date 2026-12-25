import { describe, expect, it, vi } from "vitest";
import type { ContextUsage } from "@/lib/native";
import { readContextUsage, writeContextUsage } from "./settingsCache";

function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, value); },
  };
}

describe("chat context cache", () => {
  it("forgets just the reverted Codex reading when retained history has no usage", () => {
    const storage = memoryStorage();
    vi.stubGlobal("localStorage", storage);
    const old = { used: 23_456, window: 100_000, model: "model" };
    const other = { ...old, used: 123 };
    writeContextUsage("codex", "thread-a", old);
    writeContextUsage("codex", "thread-b", other);
    writeContextUsage("pi", "thread-a", other);
    // Simulate an IPC state update whose retained history has no token reading.
    const next = JSON.parse('{"contextUsage":null}');
    writeContextUsage("codex", "thread-a", next.contextUsage);
    expect(readContextUsage("codex", "thread-a")).toBeNull();
    expect(readContextUsage("codex", "thread-b")).toEqual(other);
    expect(readContextUsage("pi", "thread-a")).toEqual(other);
    expect(storage.getItem("verta:chat:context-usage")).not.toContain("codex:thread-a");
  });

  it("does not let a state read started before recall become current afterward", async () => {
    const { createContextUsageEpoch } = await import("./settingsCache");
    const epoch = createContextUsageEpoch();
    const beforeRecall = epoch.capture();
    epoch.invalidate();
    expect(epoch.isCurrent(beforeRecall)).toBe(false);
    expect(epoch.isCurrent(epoch.capture())).toBe(true);
  });

  it("keeps the last context reading per session and tool", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const usage: ContextUsage = { used: 192_000, window: 200_000, model: "glm-5.3-flash" };
    expect(readContextUsage("pi", "ses-a")).toBeNull();
    writeContextUsage("pi", "ses-a", usage);
    expect(readContextUsage("pi", "ses-a")).toEqual(usage);
    expect(readContextUsage("claude", "ses-a")).toBeNull();
  });
});
