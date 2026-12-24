type Point = { x: number; y: number };

/**
 * The client point a native drop landed on.
 *
 * Tauri hands over the drop position as a `PhysicalPosition` on every platform, but the numbers
 * inside it are only physical on Windows: WebView2 forwards client pixels scaled by the display,
 * while Cocoa and GTK report widget points already in logical pixels. Dividing only when the point
 * overflows the viewport misses every scaled display whose physical point still fits inside it
 * (a 125% or 150% window drops onto the wrong pane, or onto none).
 */
export function nativeDropClientPoint(
  position: Point,
  isWindows: boolean,
  pixelRatio: number,
): Point {
  if (
    !isWindows ||
    !Number.isFinite(pixelRatio) ||
    pixelRatio <= 0 ||
    pixelRatio === 1
  )
    return position;
  return { x: position.x / pixelRatio, y: position.y / pixelRatio };
}
