import type { AgentTool } from "@/modules/launcher/lib/types";

/**
 * The tools whose stored transcript this app can read.
 *
 * Both keep one outside their own screen: opencode in the `message` and `part` tables of its
 * SQLite store, claude as JSONL lines under `~/.claude`. pi keeps nothing this app can parse,
 * so its sessions stay in the terminal and are not offered a chat pane.
 */
export const CHAT_TOOLS = [
  "opencode",
  "claude",
] as const satisfies readonly AgentTool[];

export type ChatTool = (typeof CHAT_TOOLS)[number];

export function isChatTool(tool: string): tool is ChatTool {
  return (CHAT_TOOLS as readonly string[]).includes(tool);
}
