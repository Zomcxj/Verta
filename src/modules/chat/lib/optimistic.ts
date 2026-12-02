import type { ConversationBlock } from "@/lib/native";

/**
 * How many messages this pane has sent, so two sent in the same millisecond still get their own
 * block. Only used for the id React keys on; a re-read from the store replaces these blocks.
 */
let sent = 0;

/**
 * The block for a message the reader has just sent.
 *
 * It is added only once the service has accepted the message, so a send that failed leaves the
 * transcript alone and the draft in the composer. What the store ends up holding for it replaces
 * this block on the next read.
 */
export function optimisticUser(text: string, atMs: number): ConversationBlock {
  sent += 1;
  return {
    id: `live:user:${atMs}:${sent}`,
    role: "user",
    kind: "text",
    atMs,
    text,
    tool: null,
    raw: null,
  };
}
