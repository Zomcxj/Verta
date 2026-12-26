import { afterEach, describe, expect, it, vi } from "vitest";
import { GlyphRasterizer } from "./GlyphRasterizer";
import { deriveFontMetrics } from "./terminalVisuals";

const METRICS = deriveFontMetrics(
  {
    family: '"JetBrains Mono", monospace',
    size: 14,
    lineHeight: 1.2,
    letterSpacing: 0,
    weight: "400",
  },
  1,
  { advance: 8.4, ascent: 11, descent: 3 },
);

/**
 * A canvas stub whose glyph always reports the same ink box. The Powerline separators
 * `E0B0..E0BF`, `E0D2` and `E0D4` are drawn procedurally (`powerline.ts`) and never reach
 * this path, so the symbols here are the ones the font draws: `E0C0..E0CD` (Powerline
 * Extra, two cells) and `E0D6..E0D7` (one cell).
 */
function stub(ink: { left: number; right: number }) {
  const drawn: Array<[string, number, number]> = [];
  const transforms: string[] = [];
  const clips: number[][] = [];
  const context = {
    textAlign: "",
    textBaseline: "",
    fillStyle: "",
    font: "",
    clearRect: () => undefined,
    save: () => transforms.push("save"),
    restore: () => transforms.push("restore"),
    beginPath: () => undefined,
    clip: () => transforms.push("clip"),
    rect: (...args: number[]) => clips.push(args),
    translate: (x: number, y: number) =>
      transforms.push(`translate ${x.toFixed(2)} ${y.toFixed(2)}`),
    scale: (x: number) => transforms.push(`scale ${x.toFixed(3)}`),
    fillText: (text: string, x: number, y: number) => drawn.push([text, x, y]),
    measureText: () => ({
      width: METRICS.deviceCellWidth,
      actualBoundingBoxLeft: ink.left,
      actualBoundingBoxRight: ink.right,
      actualBoundingBoxAscent: 11,
      actualBoundingBoxDescent: 3,
    }),
    getImageData: (_x: number, _y: number, width: number, height: number) => ({
      data: new Uint8ClampedArray(width * height * 4).fill(255),
    }),
  };
  vi.stubGlobal("document", {
    createElement: () => ({ width: 0, height: 0, getContext: () => context }),
  });
  return { drawn, transforms, clips };
}

describe("GlyphRasterizer private-use symbols", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("stretches a one-cell separator over exactly its cell", () => {
    const s = stub({ left: 1, right: METRICS.deviceCellWidth + 2 });
    const glyph = new GlyphRasterizer(METRICS).rasterize("\ue0d6", 0);
    // The ink box is mapped onto the cell plus the rasterizer's padding.
    expect(glyph.width).toBe(METRICS.deviceCellWidth + 4);
    expect(glyph.height).toBe(METRICS.deviceCellHeight + 4);
    expect(glyph.bearingX).toBe(-2);
    expect(glyph.bearingY).toBe(-2);
    // A cell-filling shape is final, so no text contrast may reshape it.
    expect(glyph.exact).toBe(true);
    expect(s.transforms).toEqual([
      "save",
      "clip",
      expect.stringMatching(/^translate /),
      expect.stringMatching(/^scale /),
      "restore",
    ]);
    expect(s.clips[0]).toEqual([
      2,
      2,
      METRICS.deviceCellWidth,
      METRICS.deviceCellHeight,
    ]);
    expect(s.drawn).toEqual([["\ue0d6", 0, 0]]);
  });

  it("leaves an ordinary icon at its designed size and place", () => {
    // An icon about an em wide in a 0.6 em cell: kept as it is, overflow and all.
    const em = METRICS.deviceCellWidth * 1.6;
    const s = stub({ left: 0, right: em });
    const glyph = new GlyphRasterizer(METRICS).rasterize("\ue718", 0);
    expect(s.transforms).toEqual([]);
    expect(s.drawn).toEqual([["\ue718", 2, 2 + 11]]);
    expect(glyph.exact).toBe(false);
  });

  it("shrinks an icon wider than its room instead of painting over the next cell", () => {
    const s = stub({ left: 0, right: METRICS.deviceCellWidth * 3 });
    new GlyphRasterizer(METRICS).rasterize("\ue718", 0, false);
    // Constrained to one cell: scaled down about the pen origin and clipped there.
    expect(s.transforms).toEqual([
      "save",
      "clip",
      expect.stringMatching(/^translate /),
      expect.stringMatching(/^scale /),
      "restore",
    ]);
    // Clipped at the cell's edges, in bitmap space; the bitmap itself runs to the
    // raster limit so the clip, not the bitmap, is what holds the glyph in its cell.
    expect(s.clips[0]).toEqual([2, 0, METRICS.deviceCellWidth, 256]);
  });

  it("gives a Powerline Extra its second cell only when it has room", () => {
    stub({ left: 0, right: METRICS.deviceCellWidth * 2 });
    const wide = new GlyphRasterizer(METRICS).rasterize("\ue0c0", 0, true);
    expect(wide.width).toBe(METRICS.deviceCellWidth * 2 + 4);
    vi.unstubAllGlobals();

    const tight = stub({ left: 0, right: METRICS.deviceCellWidth * 2 });
    const narrow = new GlyphRasterizer(METRICS).rasterize("\ue0c0", 0, false);
    expect(narrow.width).toBe(METRICS.deviceCellWidth + 4);
    expect(tight.clips[0][2]).toBe(METRICS.deviceCellWidth);
  });
});
