import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The settings strip's loaders and the pane's own poll.
 *
 * Every chat tab stays mounted behind the active one, so a loader that ignores `visible` keeps
 * reading a store or a service for a control nobody can see. Read as text, the way the other
 * wiring tests here do: there is no component rendering.
 */
const settings = readFileSync(
  new URL("./SessionSettings.tsx", import.meta.url),
  "utf8",
);
const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");

/** A top-level function's body, up to the next top-level function. */
function functionBody(source: string, name: string): string {
  const start = source.indexOf(`function ${name}(`);
  return start === -1 ? "" : source.slice(start, source.indexOf("\nfunction ", start + 10));
}

describe("the settings strip asks nothing for a hidden pane", () => {
  it("gates each loader on the pane being visible", () => {
    // opencode's model/agent loader, which retries a cold service every 1.5 s for half a minute.
    expect(functionBody(settings, "OpencodeSettingsControls")).toContain(
      "if (!visible) return;",
    );
    // claude's live-mode poll.
    expect(functionBody(settings, "ClaudeSettingsControls")).toContain(
      "if (!visible) return;",
    );
    // codex's state/usage loader, which re-asks every 4 s while a turn runs.
    expect(functionBody(settings, "CodexSettings")).toMatch(/if \(!cwd \|\| !visible\) return;/);
  });

  it("keeps the panel poll on a visible pane only", () => {
    // The four-second `agent_panel` read: a hidden tab reading another session's transcript every
    // four seconds is work for rows nobody is looking at.
    const at = pane.indexOf("setInterval(load, 4000)");
    expect(at).toBeGreaterThan(-1);
    const region = pane.slice(pane.lastIndexOf("useEffect(", at), at);
    expect(region).toContain("if (!visible) return;");
    expect(region).toContain(".agentPanel(");
  });
});
