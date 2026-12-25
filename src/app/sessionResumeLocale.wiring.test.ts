import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");

describe("session resume feedback locale", () => {
  it("refreshes the resume callback when the active translator changes", () => {
    const start = app.indexOf("const handleOpenSession = useCallback(");
    expect(start).toBeGreaterThan(-1);
    const end = app.indexOf("\n  );", start);
    expect(end).toBeGreaterThan(start);
    const callback = app.slice(start, end);

    expect(callback).toContain('t("launcher.resumeUnavailable"');
    expect(callback).toMatch(/\[newAgentTab,[^\]]*\bt\b[^\]]*\]/);
  });
});
