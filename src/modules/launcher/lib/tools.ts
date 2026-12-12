import type { AgentTool } from "./types";

/**
 * The agents the session list reads, in the order its "by agent" grouping draws them.
 *
 * Every one of them keeps a store this app can read: opencode a database, pi and Claude Code
 * transcripts, zcode a database, codex a database plus its rollouts, dsh a directory of compressed
 * logs. workbuddy is deliberately **not** here: its sessions are read for their usage and can be
 * deleted from the manage view, but they do not belong in this list.
 *
 * Adding a tool means editing this list only: the session list and the project row's new-session
 * action both read it.
 */
export const AGENT_TOOLS: AgentTool[] = [
  "opencode",
  "pi",
  "claude",
  "zcode",
  "codex",
  "dsh",
];
