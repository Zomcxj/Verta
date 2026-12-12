import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import type { AgentStateDot } from "@/modules/terminal/AgentStateDot";
import type { AgentTool } from "@/modules/launcher/lib/types";
import type { Tab } from "@/modules/tabs/lib/useTabs";
import {
  ACTIVE_WINDOW_BY_TOOL,
  activeByWindow,
  activeWithService,
  backgroundStateById,
  sessionStateById,
  waitingFirst,
} from "./sessionActivity";

/** A terminal tab with one leaf, opened for a session. */
function terminalTab(
  sessionId: string | undefined,
  leafId: number,
  extra?: { split?: number },
): Tab {
  const tree =
    extra?.split === undefined
      ? { kind: "leaf" as const, id: leafId }
      : {
          kind: "split" as const,
          id: 900,
          dir: "row" as const,
          children: [
            { kind: "leaf" as const, id: leafId },
            { kind: "leaf" as const, id: extra.split },
          ],
        };
  return {
    id: 1,
    kind: "terminal",
    title: "session",
    paneTree: tree,
    activeLeafId: leafId,
    ...(sessionId !== undefined && { sessionId }),
  } as Tab;
}

describe("sessionStateById", () => {
  it("finds a session's state through the tab that resumed it", () => {
    const states = sessionStateById({
      tabs: [terminalTab("ses_a", 5)],
      leafPty: { 5: 42 },
      phases: { 42: "working" },
      agents: {},
      unseenDone: {},
    });
    expect(states.get("ses_a")).toBe("working");
  });

  it("leaves a session with no tab out of the map", () => {
    // Nothing is running for it: the honest answer is "no state", not "idle".
    const states = sessionStateById({
      tabs: [],
      leafPty: {},
      phases: { 42: "attention" },
      agents: {},
      unseenDone: {},
    });
    expect(states.size).toBe(0);
  });

  it("ignores a tab that is not a resumed session", () => {
    const states = sessionStateById({
      tabs: [terminalTab(undefined, 5)],
      leafPty: { 5: 42 },
      phases: { 42: "attention" },
      agents: {},
      unseenDone: {},
    });
    expect(states.size).toBe(0);
  });

  it("ignores a tab whose leaves have no pty yet", () => {
    // A restored tab that has not been started has no pty, so no state to show.
    const states = sessionStateById({
      tabs: [terminalTab("ses_a", 5)],
      leafPty: {},
      phases: { 42: "attention" },
      agents: {},
      unseenDone: {},
    });
    expect(states.size).toBe(0);
  });

  it("takes the loudest state of a session split across panes", () => {
    const states = sessionStateById({
      tabs: [terminalTab("ses_a", 5, { split: 6 })],
      leafPty: { 5: 42, 6: 43 },
      phases: { 42: "working", 43: "attention" },
      agents: {},
      unseenDone: {},
    });
    expect(states.get("ses_a")).toBe("attention");
  });

  it("folds two tabs opened for the same session into one state", () => {
    // One end of the session is at rest and the other has just ended: with the ending still
    // unseen the session reads as ended, and once it has been looked at both are just "at rest".
    const base = {
      tabs: [terminalTab("ses_a", 5), { ...terminalTab("ses_a", 6), id: 2 }],
      leafPty: { 5: 42, 6: 43 },
      phases: { 42: "idle", 43: "finished" },
      agents: { 42: "opencode", 43: "opencode" },
    } as const;
    expect(
      sessionStateById({ ...base, unseenDone: { 43: 1_000 } }).get("ses_a"),
    ).toBe("finished");
    expect(sessionStateById({ ...base, unseenDone: {} }).get("ses_a")).toBe(
      "idle",
    );
  });

  it("keeps two sessions apart", () => {
    const states = sessionStateById({
      tabs: [
        { ...terminalTab("ses_a", 5), id: 1 },
        { ...terminalTab("ses_b", 6), id: 2 },
      ],
      leafPty: { 5: 42, 6: 43 },
      phases: { 42: "working", 43: "attention" },
      agents: {},
      unseenDone: {},
    });
    expect(states.get("ses_a")).toBe("working");
    expect(states.get("ses_b")).toBe("attention");
  });

  it("says nothing for a session whose pty the store never heard of", () => {
    const states = sessionStateById({
      tabs: [terminalTab("ses_a", 5)],
      leafPty: { 5: 42 },
      phases: {},
      agents: {},
      unseenDone: {},
    });
    expect(states.size).toBe(0);
  });
});

describe("waitingFirst", () => {
  const rows = [
    { id: "a" },
    { id: "b" },
    { id: "c" },
  ];

  it("returns the list untouched when nothing is waiting", () => {
    const state = new Map([["b", "working" as const]]);
    expect(waitingFirst(rows, state)).toBe(rows);
  });

  it("lifts the waiting session to the top", () => {
    const state = new Map([["c", "attention" as const]]);
    expect(waitingFirst(rows, state).map((row) => row.id)).toEqual([
      "c",
      "a",
      "b",
    ]);
  });

  it("keeps the order of everything else, and of several waiters", () => {
    const state = new Map([
      ["a", "attention" as const],
      ["c", "attention" as const],
      ["b", "finished" as const],
    ]);
    expect(waitingFirst(rows, state).map((row) => row.id)).toEqual([
      "a",
      "c",
      "b",
    ]);
  });

  it("leaves rows with no state where they were", () => {
    const state = new Map<string, "attention">([["b", "attention"]]);
    expect(waitingFirst(rows, state).map((row) => row.id)).toEqual([
      "b",
      "a",
      "c",
    ]);
  });
});
describe("the background read", () => {
  const panel = readFileSync(
    new URL("../components/LauncherPanel.tsx", import.meta.url),
    "utf8",
  );

  it("stops asking while the window is put away", () => {
    // "Only when somebody could see it" has to include the window sitting in the tray, where the
    // panel stays mounted and nothing can be looked at.
    expect(panel).toContain("useWindowHidden()");
    expect(panel).toMatch(/windowHidden/);
  });

  it("takes its times from the rows, with no query of its own", () => {
    // The whole point of this signal is that it is already in the list: a read of its own would be a
    // second source of truth for the same fact.
    expect(panel).toContain("activeByWindow(");
    expect(panel).toContain("ACTIVE_WINDOW_BY_TOOL");
    expect(panel).not.toContain("agentBackgroundSessions");
  });
});

describe("backgroundStateById", () => {
  const row = (id: string, parentId: string | null = null) => ({ id, parentId });

  it("fills in a session that was written to but has no tab", () => {
    // The case the user asked for: an opencode left running without a terminal in this window.
    const merged = backgroundStateById(
      new Map(),
      new Set(["ses_live"]),
      [row("ses_live"), row("ses_quiet")],
    );
    expect(merged.get("ses_live")).toBe("background");
    expect(merged.has("ses_quiet")).toBe(false);
  });

  it("lets the tab's own reading win, whatever it says", () => {
    // A question waiting is blue; a recent write must never paint over it orange.
    const states = new Map<string, AgentStateDot>([["ses_live", "attention"]]);
    const merged = backgroundStateById(states, new Set(["ses_live"]), [row("ses_live")]);
    expect(merged.get("ses_live")).toBe("attention");
    // And the map it was given is not mutated.
    expect([...states.entries()]).toEqual([["ses_live", "attention"]]);
  });

  it("leaves subagent sessions to their parent", () => {
    // A subagent writes through its parent: marking it separately would light two rows for one
    // agent.
    const merged = backgroundStateById(new Map(), new Set(["ses_child"]), [
      row("ses_child", "ses_parent"),
    ]);
    expect(merged.has("ses_child")).toBe(false);
  });

  it("ignores ids that are not in the list at all", () => {
    const merged = backgroundStateById(new Map(), new Set(["ses_gone"]), [row("ses_other")]);
    expect(merged.size).toBe(0);
  });
});

describe("activeByWindow", () => {
  const MINUTE = 60_000;
  /** One window for both tools, so the arithmetic below is about the boundary and not the table. */
  // The windows this table starts from: three measured, one window each. The walk below is about the
  // rule, not the numbers, so every tool gets the same one.
  const SAME: Readonly<Record<AgentTool, number>> = {
    opencode: MINUTE,
    pi: MINUTE,
    claude: MINUTE,
    zcode: MINUTE,
    codex: MINUTE,
    dsh: MINUTE,
  };
  const row = (
    id: string,
    lastAtMs: number | null,
    parentId: string | null = null,
    tool: "opencode" | "pi" = "opencode",
  ) => ({ id, parentId, tool, lastAtMs });

  it("counts a session written to inside the window", () => {
    const now = 1_000_000;
    const active = activeByWindow([row("a", now - 3_000), row("b", now - 5 * MINUTE)], now, SAME);
    expect([...active]).toEqual(["a"]);
  });

  it("is a window, not a threshold on 'the newest session'", () => {
    // Two sessions writing at the same time are both active: this is not a ranking.
    const now = 1_000_000;
    const active = activeByWindow([row("a", now - 1_000), row("b", now - 2_000)], now, SAME);
    expect([...active].sort()).toEqual(["a", "b"]);
  });

  it("excludes the exact boundary and anything older", () => {
    const now = 1_000_000;
    expect(activeByWindow([row("a", now - MINUTE)], now, SAME).size).toBe(0);
    expect(activeByWindow([row("a", now - MINUTE + 1)], now, SAME).size).toBe(1);
  });

  it("treats a missing time as not active", () => {
    const now = 1_000_000;
    expect(activeByWindow([row("a", null)], now, SAME).size).toBe(0);
  });

  it("counts a time in the future as active rather than arithmetically impossible", () => {
    // The clock going backwards, or the tool writing a time slightly ahead of ours, must not
    // produce a negative age that quietly stops the mark from ever being drawn.
    const now = 1_000_000;
    expect(activeByWindow([row("a", now + 5_000)], now, SAME).size).toBe(1);
  });

  it("counts a parent as running while its subagents are", () => {
    // Measured on this machine (2026-11-16): a Claude Code session waiting on three subagents wrote
    // nothing to its own transcript for minutes while the children wrote every few seconds - and the
    // parent is the only row this list shows, so the whole of that work read as "not running".
    const now = 1_000_000;
    const active = activeByWindow(
      [
        { id: "parent", parentId: null, tool: "claude", lastAtMs: now - 10 * MINUTE },
        { id: "child", parentId: "parent", tool: "claude", lastAtMs: now - 2_000 },
      ],
      now,
      SAME,
    );
    // The parent, not the child: the child has no row of its own while the list is not in managing
    // mode, and a mark on it would be a mark nobody sees.
    expect([...active]).toEqual(["parent"]);
  });

  it("leaves the parent alone when its subagents went quiet too", () => {
    const now = 1_000_000;
    const active = activeByWindow(
      [
        { id: "parent", parentId: null, tool: "claude", lastAtMs: now - 10 * MINUTE },
        { id: "child", parentId: "parent", tool: "claude", lastAtMs: now - 10 * MINUTE },
      ],
      now,
      SAME,
    );
    expect(active.size).toBe(0);
  });

  it("falls back to the session's own update time when it has no conversation time", () => {
    // `statsOf` already treats the two as one number, and a session touched seconds ago is active
    // whichever of the two moved.
    const now = 1_000_000;
    const active = activeByWindow(
      [{ id: "a", parentId: null, tool: "opencode", updatedAtMs: now - 1_000 }],
      now,
      SAME,
    );
    expect([...active]).toEqual(["a"]);
  });

  it("gives both tools the same window, because they were measured to write alike", () => {
    // Watching the files themselves, both wrote every 5-35 seconds with a longest gap inside a turn
    // of 129 seconds (opencode) and 123 (pi). A wider window for pi came from the timestamps inside
    // its session file, which are stamped when a turn starts and so only ever grow.
    expect(ACTIVE_WINDOW_BY_TOOL.opencode).toBe(ACTIVE_WINDOW_BY_TOOL.pi);
    const window = ACTIVE_WINDOW_BY_TOOL.opencode;
    // Covers the longest gap measured on either tool, with room to spare.
    expect(window).toBeGreaterThan(129_000);
    // And a session quiet for longer than a window is let go, whichever tool it is.
    const now = 1_000_000;
    const stale = now - window - 1_000;
    expect(
      activeByWindow(
        [row("o", stale, null, "opencode"), row("p", stale, null, "pi")],
        now,
        ACTIVE_WINDOW_BY_TOOL,
      ).size,
    ).toBe(0);
  });

  it("uses whichever of the two times is later", () => {
    // pi appends a message when its turn ends but stamps it with the time the turn started, so the
    // conversation time can be minutes behind the file's last write. Reading only the conversation
    // time would report a working agent as idle for the rest of its turn.
    const now = 1_000_000;
    const active = activeByWindow(
      [{ id: "a", parentId: null, tool: "opencode", lastAtMs: now - 10 * MINUTE, updatedAtMs: now - 1_000 }],
      now,
      SAME,
    );
    expect([...active]).toEqual(["a"]);
    // And the other way round: a row whose file time is stale but whose conversation is fresh.
    const other = activeByWindow(
      [{ id: "b", parentId: null, tool: "opencode", lastAtMs: now - 1_000, updatedAtMs: now - 10 * MINUTE }],
      now,
      SAME,
    );
    expect([...other]).toEqual(["b"]);
  });
});

describe("activeWithService", () => {
  const opencode = new Set(["a", "b"]);
  const claude = new Set(["c", "d"]);
  const none = new Set<string>();
  /** Only opencode answered; Claude Code's registry is not there. */
  const service = (ids: Iterable<string> | null) => ({
    opencode: ids === null ? null : new Set(ids),
    claude: null,
  });

  it("settles an opencode session from the service, in both directions", () => {
    // The service knows a turn is on while the writes have gone quiet during a long tool call.
    expect([
      ...activeWithService(new Set(), service(["a"]), opencode, claude),
    ]).toEqual(["a"]);
    // And it knows a session is not running even while its file time keeps moving - measured on
    // this machine (2026-11-03): a session whose turn had ended kept having `updated` rewritten,
    // and the write-time window drew "后台有 agent 在跑" for it forever.
    expect([
      ...activeWithService(new Set(["b"]), service(none), opencode, claude),
    ]).toEqual([]);
    expect([
      ...activeWithService(new Set(["b"]), service(["a"]), opencode, claude),
    ]).toEqual(["a"]);
  });

  it("settles a Claude Code session from its own registry, in both directions", () => {
    // The registry is the same kind of answer: busy is a mark, and a session that is not in it is
    // not running - which is what takes a row dark the moment a turn ends.
    expect([
      ...activeWithService(
        new Set(),
        { opencode: null, claude: new Set(["c"]) },
        opencode,
        claude,
      ),
    ]).toEqual(["c"]);
    // The transcript was written a minute ago and the turn is over: the row goes dark anyway.
    expect([
      ...activeWithService(
        new Set(["d"]),
        { opencode: null, claude: none },
        opencode,
        claude,
      ),
    ]).toEqual([]);
    // One tool's silence says nothing about the other's rows.
    expect([
      ...activeWithService(
        new Set(["d"]),
        { opencode: new Set(["a"]), claude: null },
        opencode,
        claude,
      ),
    ].sort()).toEqual(["a", "d"]);
  });

  it("leaves a session neither source can speak for to the write times", () => {
    // `pi` has no equivalent service, so its rows keep the window they always had.
    const piId = "ses_pi";
    expect([
      ...activeWithService(new Set([piId]), service(none), opencode, claude),
    ]).toEqual([piId]);
    expect([
      ...activeWithService(
        new Set([piId]),
        service(["a"]),
        opencode,
        claude,
      ),
    ].sort()).toEqual(["a", piId]);
  });

  it("falls back to the write times when a source could not be asked", () => {
    // `null` is "no opencode running", not "nothing is running": a stopped service must not empty
    // the list of marks, and an opencode session then keeps its file time like any other row.
    expect([
      ...activeWithService(new Set(["b"]), null, opencode, claude),
    ]).toEqual(["b"]);
    expect(activeWithService(new Set(), null, opencode, claude).size).toBe(0);
    // A registry that is not there does the same for Claude Code's rows and only those.
    expect([
      ...activeWithService(
        new Set(["c"]),
        { opencode: new Set(["a"]), claude: null },
        opencode,
        claude,
      ),
    ].sort()).toEqual(["a", "c"]);
  });

  it("never mutates the set it was given", () => {
    const writes = new Set(["b"]);
    activeWithService(writes, service(["a"]), opencode, claude);
    expect([...writes]).toEqual(["b"]);
  });
});
