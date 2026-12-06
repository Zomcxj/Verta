import { describe, expect, it } from "vitest";
import type { Tab } from "@/modules/tabs/lib/useTabs";
import { selectLiveTerminals, usesTerminalLayer } from "./liveTerminals";

function term(id: number, over: Partial<Tab> = {}): Tab {
  return {
    id,
    kind: "terminal",
    title: "shell",
    paneTree: { kind: "leaf", id: id * 10 },
    activeLeafId: id * 10,
    ...over,
  } as Tab;
}

/** A chat tab, with a pane only when one has been opened for its terminal view. */
function chat(
  id: number,
  view: "chat" | "terminal",
  withPane = true,
): Tab {
  return {
    id,
    kind: "chat",
    tool: "opencode",
    sessionId: "ses_1",
    title: "opencode",
    cwd: "/repo",
    view,
    ...(withPane ? { paneTree: { kind: "leaf", id: id * 10 }, activeLeafId: id * 10 } : {}),
  } as Tab;
}

describe("selectLiveTerminals", () => {
  it("excludes cold terminals so they never mount or spawn", () => {
    const tabs: Tab[] = [
      term(1, { cold: true }),
      term(2),
      term(3, { cold: true }),
      term(4, { cold: true }),
    ];
    const live = selectLiveTerminals(tabs);
    expect(live.map((t) => t.id)).toEqual([2]);
  });

  it("keeps warm terminals and ignores kinds without panes", () => {
    const tabs: Tab[] = [
      term(1),
      term(2),
      {
        id: 3,
        kind: "editor",
        title: "x",
        path: "/x.ts",
        dirty: false,
        preview: false,
      },
    ];
    expect(selectLiveTerminals(tabs).map((t) => t.id)).toEqual([1, 2]);
  });

  it("mounts a chat tab's pane once its terminal view has been opened", () => {
    // The pane is the session's own shell, so the terminal layer has to own it the way it owns any
    // terminal's: focused, resized and disposed by the same paths.
    const tabs: Tab[] = [chat(5, "terminal"), chat(6, "chat"), chat(7, "chat", false)];
    expect(selectLiveTerminals(tabs).map((t) => t.id)).toEqual([5, 6]);
  });
});

describe("usesTerminalLayer", () => {
  it("draws the terminal for a terminal tab, cold or not", () => {
    expect(usesTerminalLayer(term(1))).toBe(true);
    expect(usesTerminalLayer(term(1, { cold: true }))).toBe(false);
    expect(usesTerminalLayer(undefined)).toBe(false);
  });

  it("draws it for a chat tab only in the terminal view, and only once the pane exists", () => {
    expect(usesTerminalLayer(chat(5, "terminal"))).toBe(true);
    // The transcript is the surface on screen here: drawing the pane as well would put the shell
    // underneath the conversation.
    expect(usesTerminalLayer(chat(6, "chat"))).toBe(false);
    // Asking for the terminal view has not allocated the pane yet, so there is nothing to draw.
    expect(usesTerminalLayer(chat(7, "terminal", false))).toBe(false);
    expect(
      usesTerminalLayer({
        id: 8,
        kind: "editor",
        title: "x",
        path: "/x.ts",
        dirty: false,
        preview: false,
      }),
    ).toBe(false);
  });
});