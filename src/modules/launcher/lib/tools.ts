import type { AgentTool } from "./types";

/**
 * The agents the session list reads, in the order its "by agent" grouping draws them.
 *
 * Every one of them keeps a store this app can read: opencode a database, pi and Claude Code
 * transcripts, zcode a database, codex a database plus its rollouts, dsh a directory of compressed
 * logs. workbuddy is deliberately **not** here: its sessions are read for their usage and can be
 * deleted from the manage view, but they do not belong in this list.
 *
 * Adding a tool means editing this list only: the session list reads it for its grouping and its
 * filters, and the two new-session menus read it through `canUseTerminal`.
 */
export const AGENT_TOOLS: AgentTool[] = [
  "opencode",
  "pi",
  "claude",
  "zcode",
  "codex",
  "dsh",
];

/**
 * The tools this app only reads sessions of: no CLI mode, no terminal, no PTY.
 *
 * zcode's agent is a bundled runtime its Electron app speaks to over stdio, and dsh's resume flag
 * belongs to a one-shot profile, so neither has a command line this app could sit in front of.
 * `resumeCommand` refuses both for the same reason, and `newSessionCommand`'s `cmd` answer for them
 * is unreachable through the menus: this list keeps them out of every terminal action. A new
 * session for either comes from `PANEL_SESSION_TOOLS`, not from a shell.
 *
 * The list lives here, in the tool registry, and not in the chat module: the launcher, projects and
 * explorer modules build their menus from `AGENT_TOOLS`, and a second list in another module is how
 * "open with dsh" survived as a plain shell.
 */
export const PANEL_ONLY_TOOLS: readonly AgentTool[] = ["zcode", "dsh"];

/**
 * Whether this tool has a terminal: a command line that resumes a session, a PTY behind the pane,
 * a new session of its own, and the tab menu item that switches between the two views.
 *
 * One predicate for every affordance and every action guard, so a panel-only tool cannot reach a
 * terminal - or a new session - through a path that forgot to check.
 */
export function canUseTerminal(tool: string): boolean {
  return !(PANEL_ONLY_TOOLS as readonly string[]).includes(tool);
}

/**
 * Whether this tool can start a new session through its own runtime rather than a terminal.
 *
 * zcode's app-server takes a `createSession` command carrying the folder as its workspace and a
 * provider/model from zcode's own provider configuration. dsh's SDK runtime starts with
 * `initialize`, whose route comes from the models the Desktop profile declares (read-only, copied
 * into a Verta-owned patch overlay) plus the built-in DeepSeek routes; `dsh_new` makes the id and
 * the first prompt creates the agent.
 */
export const PANEL_SESSION_TOOLS: readonly AgentTool[] = ["zcode", "dsh"];

export function canStartPanelSession(tool: string): boolean {
  return (PANEL_SESSION_TOOLS as readonly string[]).includes(tool);
}
