import type { ConversationBlock, ConversationPage } from "@/lib/native";
import { questionText } from "./density";
import { RAIL_VISIBLE_QUESTIONS } from "./questionRail";

/**
 * How close to the bottom still counts as reading the newest line.
 *
 * A reader sitting exactly at the bottom is rare - the last block has padding under it - and
 * missing the stick by twenty pixels would leave them staring at an old tail while new
 * messages arrive below.
 */
export const STICK_PX = 48;

/**
 * `current` with an older page in front of it.
 *
 * Pages are cut by time, and a session can hold several blocks in one millisecond, so the
 * boundary block can come back on the next page. Identity is the block id, and the copy that
 * arrives first wins: the order is already on screen.
 */
export function mergeOlder(
  current: ConversationBlock[],
  older: ConversationBlock[],
): ConversationBlock[] {
  if (older.length === 0) return current;
  const known = new Set(current.map((block) => block.id));
  const fresh = older.filter((block) => !known.has(block.id));
  return fresh.length === 0 ? current : [...fresh, ...current];
}

/** Gather the opening window before mounting it so prepends cannot move the first landing. */
export async function readRecentHistory(
  readPage: (cursor: string | null) => Promise<ConversationPage>,
  cancelled: () => boolean,
): Promise<ConversationPage> {
  let page = await readPage(null);
  let blocks = page.blocks;
  while (
    !cancelled() &&
    page.hasMore &&
    page.nextCursor !== null &&
    blocks.filter(questionText).length < RAIL_VISIBLE_QUESTIONS
  ) {
    const older = await readPage(page.nextCursor).catch(() => null);
    if (older === null || older.nextCursor === page.nextCursor) break;
    blocks = mergeOlder(blocks, older.blocks);
    page = older;
  }
  return { ...page, blocks };
}

/** Whether the reader is at the bottom of a scrolled element. */
export function shouldStickToBottom(
  scrollTop: number,
  scrollHeight: number,
  clientHeight: number,
): boolean {
  return scrollHeight - (scrollTop + clientHeight) <= STICK_PX;
}
