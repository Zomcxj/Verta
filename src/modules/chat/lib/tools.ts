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
}): boolean {
  return session.distro === null && isChatTool(session.tool);
}
