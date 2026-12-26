import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * How the transcript keeps a streaming answer from re-rendering every row.
 *
 * A turn writes into one block while the pane keeps re-rendering; without a memo on each row and a
 * stable source object, every keystroke of the answer redrew every other block in the session too.
 * Read as text, the way the other wiring tests here do.
 */
const blockView = readFileSync(
  new URL("./BlockView.tsx", import.meta.url),
  "utf8",
);
const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");

describe("the transcript's per-row memo", () => {
  it("draws each block through a memoised component", () => {
    expect(blockView).toContain("export const BlockView = memo(function BlockView(");
    // The props that can change without the block changing are the ones the memo compares: a
    // `source` object built inline per render would make every comparison a miss.
    expect(pane).not.toContain("source={{ tool: tab.tool, sessionId: tab.sessionId }}");
    expect(pane).toContain("source={blockSource}");
    expect(pane).toMatch(/const blockSource = useMemo\(/);
    expect(pane).toMatch(/\[tab\.tool, tab\.sessionId\]/);
  });
});
