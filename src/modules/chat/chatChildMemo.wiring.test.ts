import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * What the pane keeps from re-rendering while an answer streams.
 *
 * A turn writes one block at a time and the pane re-renders on every delta; every child that is
 * not memoised, or that takes a prop rebuilt per render, is redrawn for work nobody changed. Read
 * as text, the way the other wiring tests here do.
 */
const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");
const composer = readFileSync(new URL("./Composer.tsx", import.meta.url), "utf8");
const cards = readFileSync(new URL("./PermissionCards.tsx", import.meta.url), "utf8");
const rail = readFileSync(new URL("./QuestionRail.tsx", import.meta.url), "utf8");

describe("the chat pane's memoised children", () => {
  it("draws the composer, the permission cards and the rail through a memo", () => {
    expect(composer).toContain("export const Composer = memo(function Composer(");
    expect(cards).toContain("export const PermissionCards = memo(function PermissionCards(");
    expect(rail).toContain("export const QuestionRail = memo(function QuestionRail(");
  });

  it("hands the composer one settings element per change, not one per render", () => {
    expect(pane).toMatch(/const settingsElement = useMemo\(/);
    expect(pane).toContain("settings={settingsElement}");
    // The terminal-stale callback is an input of that element: a fresh arrow per render would
    // rebuild the element every time and defeat the memo around it.
    expect(pane).toMatch(/const onTerminalStale = useCallback\(/);
  });

  it("hands the rail and the cards stable callbacks and arrays", () => {
    expect(pane).toMatch(/const jumpToQuestion = useCallback\(/);
    expect(pane).toContain("onJump={jumpToQuestion}");
    expect(pane).toMatch(/const permissionRequests = useMemo\(/);
    expect(pane).toContain("requests={permissionRequests}");
  });

  it("keeps the recall callback one identity while the answer streams", () => {
    // The recall handler took `blocks`, so every delta replaced it - and with it the memo on every
    // `BlockView` that takes it as `onRecall`. It reads the blocks through a ref instead.
    expect(pane).toMatch(/const blocksRef = useRef\(blocks\)/);
    expect(pane).toContain("recallTurn(block, blocksRef.current,");
    expect(pane).toMatch(/\[readPage, reloadTurns, resync, tab\.sessionId, tab\.tool\]\);/);
  });
});
