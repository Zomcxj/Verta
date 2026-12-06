import type { TranscriptQuestion } from "./density";

export const RAIL_PITCH_PX = 10;
export const RAIL_FADE_PX = 8;
export const RAIL_VISIBLE_QUESTIONS = 5;
export const RAIL_MAX_HEIGHT_PX = RAIL_VISIBLE_QUESTIONS * RAIL_PITCH_PX;

/** Minimum offset past the scrollport top before an item counts as the reading anchor. */
const TOP_ANCHOR_GRACE_PX = 24;
/** Tolerance for treating the scrollport as parked at the newest message. */
const BOTTOM_TOLERANCE_PX = 8;

export type VirtualRow = {
  index: number;
  start: number;
  end: number;
};

export function dotScale(distance: number): number {
  return Math.max(0.35, Math.round((1 - distance * 0.15) * 100) / 100);
}

/**
 * Which question in `questions` the viewport is currently reading.
 *
 * Clicking a question aligns it to the top of the viewport (`align: "start"`), so the
 * reading anchor is measured near the top rather than at the bottom: otherwise jumping
 * to a question whose short reply fits on screen would immediately move the peak to a
 * later question visible lower down. A clicked question near the clamped bottom keeps
 * `pinnedKey` until the reader manually scrolls away.
 */
export function resolveActiveQuestionLine({
  questions,
  items,
  scrollTop,
  clientHeight,
  scrollHeight,
  pinnedKey,
}: {
  questions: readonly TranscriptQuestion[];
  items: readonly VirtualRow[];
  scrollTop: number;
  clientHeight: number;
  scrollHeight: number;
  pinnedKey: string | null;
}): number {
  if (questions.length === 0) return -1;
  if (pinnedKey !== null) {
    const pinned = questions.findIndex((question) => question.key === pinnedKey);
    if (pinned >= 0) return pinned;
  }
  if (
    scrollHeight > 0 &&
    clientHeight > 0 &&
    scrollTop + clientHeight >= scrollHeight - BOTTOM_TOLERANCE_PX
  ) {
    return questions.length - 1;
  }
  const anchor =
    items.find((item) => item.end > scrollTop + TOP_ANCHOR_GRACE_PX) ?? items[0];
  if (!anchor) return 0;
  let active = 0;
  for (let index = 0; index < questions.length; index += 1) {
    const question = questions[index];
    if (question && question.index <= anchor.index) active = index;
    else break;
  }
  return active;
}
