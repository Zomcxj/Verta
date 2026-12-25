type WheelDelta = Pick<
  WheelEvent,
  "deltaMode" | "deltaX" | "deltaY" | "ctrlKey" | "metaKey"
>;

/** One line of a `deltaMode = 1` wheel event, in pixels. */
const LINE_PIXELS = 16;

/**
 * How far a vertical wheel gesture scrolls the tab strip.
 *
 * `deltaY` is only pixels when `deltaMode` is 0: a mouse that reports lines sends 3 rather than 48,
 * and a page-mode event sends 1 rather than a viewport. Zoom (Ctrl/Cmd) and horizontal gestures are
 * not ours to take over, and answer 0 so the caller leaves them alone.
 */
export function tabWheelPixels(
  event: WheelDelta,
  viewportWidth: number,
): number {
  const { deltaMode, deltaX, deltaY, ctrlKey, metaKey } = event;
  if (ctrlKey || metaKey || Math.abs(deltaY) <= Math.abs(deltaX)) return 0;
  const pixels =
    deltaY *
    (deltaMode === 1 ? LINE_PIXELS : deltaMode === 2 ? viewportWidth : 1);
  return Number.isFinite(pixels) ? pixels : 0;
}
