import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");
const settings = readFileSync(new URL("./SessionSettings.tsx", import.meta.url), "utf8");

describe("Pi lifecycle recovery", () => {
  it("refreshes RPC settings only after a successful recall", () => {
    const start = pane.indexOf("const recall = useCallback");
    expect(start).toBeGreaterThan(-1);
    const body = pane.slice(start, pane.indexOf("\n  }, [", start));
    const failed = body.indexOf("if (!attempt.ok)");
    const refreshed = body.indexOf("setPiStateVersion");
    expect(failed).toBeGreaterThan(-1);
    expect(body.slice(failed, refreshed)).toContain("return;");
    expect(refreshed).toBeGreaterThan(body.indexOf("setRecalled"));
    expect(body).toContain('tab.tool === "pi"');
    expect(pane).toContain("piStateVersion={piStateVersion}");
    expect(settings).toContain("refreshVersion={piStateVersion}");
    expect(settings).toContain("[cwd, sessionId, visible, refreshVersion]");
  });

  it("reports a failed Pi pane close outside the unmounted transcript", () => {
    const line = pane.split("\n").find((line) => line.includes("native.piClose"));
    expect(line).toBeDefined();
    expect(line).toContain("toast.error(String(failure))");
    expect(line).not.toContain("catch(() => undefined)");
  });
});
