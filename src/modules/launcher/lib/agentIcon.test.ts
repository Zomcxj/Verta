import dshMark from "@/assets/agents/dsh.png";
import piMark from "@/assets/agents/pi.png";
import workbuddyMark from "@/assets/agents/workbuddy.png";
import { describe, expect, it } from "vitest";
import { agentColor, agentInkColor, agentMark } from "./agentIcon";

describe("agentMark", () => {
  it("ships a mark for the agents this app reads", () => {
    for (const agent of ["opencode", "pi", "zcode", "workbuddy", "dsh"]) {
      // Imported through Vite, so the URL is the asset's own rather than a hand-written path: that is
      // what makes a replaced tile reach a window that is already open.
      expect(agentMark(agent), agent).toMatch(/\.png(\?.*)?$/);
    }
    expect(agentMark("deepseek-harness")).toBe(dshMark);
    expect(agentMark("workbuddy-ai")).toBe(workbuddyMark);
  });

  it("does not read pi out of another agent's name", () => {
    expect(agentMark("pi")).toBe(piMark);
    expect(agentMark("PI")).toBe(piMark);
    expect(agentMark("copilot")).toBe(null);
    expect(agentMark("api-agent")).toBe(null);
  });

  it("has no mark for an agent it does not ship, so a drawn one is used instead", () => {
    expect(agentMark("claude")).toBe(null);
    expect(agentMark("something-new")).toBe(null);
  });
});

describe("agentColor", () => {
  it("keeps Claude Code's own colour, whatever case the name arrives in", () => {
    expect(agentColor("claude")).toBe("#D97757");
    expect(agentColor("Claude Code")).toBe("#D97757");
  });

  it("still colours an agent the table has never heard of", () => {
    expect(agentColor("something-new")).toMatch(/^#[0-9A-F]{6}$/i);
  });

  it("does not hand every drawn mark the same colour", () => {
    const colors = ["claude", "gemini", "grok", "codex", "unknown"].map(agentColor);
    expect(new Set(colors).size).toBe(colors.length);
  });
});

describe("agentInkColor", () => {
  it("draws Codex's mark in the theme's ink, not a colour of its own", () => {
    // Asked for as "codex图标改成白色的": white on the dark window, and still legible on the light
    // one, where a literal #FFFFFF would be white on white.
    expect(agentInkColor("codex")).toBe("var(--foreground)");
    expect(agentInkColor("Codex")).toBe("var(--foreground)");
    expect(agentInkColor("gpt-5")).toBe("var(--foreground)");
    expect(agentInkColor("openai")).toBe("var(--foreground)");
  });

  it("leaves an agent with a colour of its own alone", () => {
    expect(agentInkColor("claude")).toBe("#D97757");
    expect(agentInkColor("gemini")).toBe("#4285F4");
  });
});