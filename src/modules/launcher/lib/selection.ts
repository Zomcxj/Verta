import type {
  AgentSession,
  AgentTool,
  DeletableTool,
  SessionTarget,
} from "./types";

/**
 * Selection identity. The two tools mint ids in different shapes, but a key is
 * still qualified by tool and by source so a collision could never select a
 * session the user did not click, and the same id in two stores stays distinct.
 */
export type SessionKey = string & { readonly __sessionKey: unique symbol };

/**
 * The key of a session, whether it is a row of the list or a target the backend reported on.
 *
 * `SessionTarget`'s tool is `DeletableTool`, one wider than the list's: a workbuddy session can be
 * deleted but is not listed, so a delete outcome carries a name no row here has. A key is a string
 * either way, and a tool with no rows simply matches none.
 */
export function sessionKey(session: {
  tool: DeletableTool | AgentTool;
  id: string;
  distro: string | null;
}): SessionKey {
  return `${session.tool}:${session.distro ?? ""}:${session.id}` as SessionKey;
}

export type SelectionMode = "all" | "none";

export function toggleSelection(
  selected: ReadonlySet<string>,
  key: string,
): Set<string> {
  const next = new Set(selected);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  return next;
}

/**
 * Applies select-all / clear to the rows currently on screen, so a selection
 * made under a search term is never silently widened past what the user saw.
 */
export function updateSelection(
  selected: ReadonlySet<string>,
  mode: SelectionMode,
  visibleKeys: string[],
): Set<string> {
  const next = new Set(selected);
  for (const key of visibleKeys) {
    if (mode === "all") next.add(key);
    else next.delete(key);
  }
  return next;
}

export function selectedTargets(
  sessions: AgentSession[],
  selected: ReadonlySet<string>,
): SessionTarget[] {
  return sessions
    .filter((session) => selected.has(sessionKey(session)))
    .map((session) => ({
      tool: session.tool,
      id: session.id,
      distro: session.distro,
    }));
}

export type DeletionSummary = {
  total: number;
  byTool: Record<AgentTool, number>;
  subagents: number;
  hasSubagents: boolean;
};

export function deletionSummary(sessions: AgentSession[]): DeletionSummary {
  // Every tool this build can be handed a row for, zeroed: the map is read by key, and a missing one
  // would make a selected row of that tool vanish from the summary.
  const byTool: Record<AgentTool, number> = {
    opencode: 0,
    pi: 0,
    claude: 0,
    zcode: 0,
    codex: 0,
    dsh: 0,
  };
  let subagents = 0;
  for (const session of sessions) {
    byTool[session.tool] += 1;
    if (session.parentId !== null) subagents += 1;
  }
  return {
    total: sessions.length,
    byTool,
    subagents,
    hasSubagents: subagents > 0,
  };
}
