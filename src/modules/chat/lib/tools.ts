import type { AgentTool } from "@/modules/launcher/lib/types";

/**
 * The tools whose stored transcript this app can read.
 *
 * OpenCode keeps a structured SQLite transcript; Claude Code, Pi, Codex, zcode and dsh keep JSONL
 * or SQLite histories of their own.
 */
export const CHAT_TOOLS = [
  "opencode",
  "claude",
  "pi",
  "codex",
  "dsh",
] as const satisfies readonly AgentTool[];

export type ChatTool = (typeof CHAT_TOOLS)[number];

/**
 * The tools this app reads only through their own runtime or store: no CLI mode, no terminal, no
 * PTY. Their rows open the chat pane and nothing else.
 *
 * zcode and dsh are both here: zcode's agent is a bundled runtime its Electron app speaks to over
 * stdio, and dsh's resume flag belongs to a one-shot profile, so neither has a terminal session a
 * reader could sit in front of. `resumeCommand` already refuses both for the same reason.
 */
const PANEL_ONLY: readonly string[] = ["zcode", "dsh"];

export function isChatTool(tool: string): tool is ChatTool {
  return (CHAT_TOOLS as readonly string[]).includes(tool);
}

/**
 * Whether this tool has a terminal: a command line that resumes a session, a PTY behind the pane,
 * and the tab menu item that switches between the two views.
 *
 * One predicate for every affordance and every action guard, so a panel-only tool cannot reach a
 * terminal through a path that forgot to check.
 */
export function canUseTerminal(tool: string): boolean {
  return !PANEL_ONLY.includes(tool);
}

/**
 * Whether a message the reader sent can be taken back out of the agent's own store.
 *
 * dsh has no rewind RPC at all, and its log is never rewritten within a generation, so there is
 * nothing this panel could ask it to remove. zcode's rewind forks or edits the conversation rather
 * than taking a message back out. A local tombstone alone would leave the pane disagreeing with
 * the store, so the control is not offered.
 */
export function canRecall(tool: string): boolean {
  return !PANEL_ONLY.includes(tool);
}

/**
 * Whether a session row may open a chat pane.
 *
 * Both halves matter: the tool has to keep a transcript this app can read, and the session has to
 * live on this machine - a distro's session is read and sent to through its own store and its own
 * service, which this pane does not do, so offering the item would open a pane that shows the
 * wrong session and sends nowhere.
 */
export function canOpenInChat(session: {
  tool: string;
  distro: string | null;
  parentId: string | null;
}): boolean {
  if (session.distro !== null || !isChatTool(session.tool)) return false;
  // A claude subagent is not a session: its row's id is an agent id, which `--resume` refuses.
  // opencode's child sessions carry real session ids, so they stay readable and sendable.
  if (session.tool === "claude" && session.parentId !== null) return false;
  // A dsh subagent is a session, but `session/resume` refuses to resume one directly and tells the
  // caller to resume the root instead, so there is nothing this pane could send into.
  return !(session.tool === "dsh" && session.parentId !== null);
}
