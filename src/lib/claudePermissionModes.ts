/**
 * The permission modes Claude Code's own `--help` lists, in its order.
 *
 * One list for the three places that need it: the picker that offers them, the command that starts
 * a terminal in one, and the check that keeps any other word out of that command line.
 */
export const CLAUDE_PERMISSION_MODES = [
  "default",
  "plan",
  "acceptEdits",
  "auto",
  "dontAsk",
  "bypassPermissions",
] as const;

export type ClaudePermissionMode = (typeof CLAUDE_PERMISSION_MODES)[number];

/** Whether this is a mode the CLI takes, so it can be spelled into a command. */
export function isClaudePermissionMode(
  value: string | null | undefined,
): value is ClaudePermissionMode {
  return (
    value !== null &&
    value !== undefined &&
    (CLAUDE_PERMISSION_MODES as readonly string[]).includes(value)
  );
}
