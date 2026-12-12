import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The pane's own surface.
 *
 * A chat tab's terminal runs behind the transcript - the pane is drawn over the session it reads, so
 * switching to the terminal shows a session that is already there. That terminal is not a DOM
 * sibling: every pane is painted by the window's shared render canvas, and the containers only mark
 * where each pane sits. A transparent chat pane therefore lets the terminal's pixels through.
 *
 * Reported as "切回来再切过去 输入框旁边有一条青绿色竖线": the line was the cursor of the session under
 * the pane, and the TUI's footer came with it. `--background` is what the terminal theme paints its
 * own background from, so the two surfaces are the same colour rather than merely both dark.
 *
 * Read as text, the way the other wiring tests in this directory do: this repository renders no
 * components.
 */
const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");

describe("the transcript paints over the terminal it is drawn on", () => {
  it("carries the app's background, not just its layout", () => {
    expect(pane).toContain('className="flex h-full min-h-0 flex-col bg-background"');
  });
});
