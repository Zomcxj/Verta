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
  it("keeps the last context reading per session and tool", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const usage: ContextUsage = { used: 192_000, window: 200_000, model: "glm-5.3-flash" };
    expect(readContextUsage("pi", "ses-a")).toBeNull();
    writeContextUsage("pi", "ses-a", usage);
    expect(readContextUsage("pi", "ses-a")).toEqual(usage);
    expect(readContextUsage("claude", "ses-a")).toBeNull();
  });
});
