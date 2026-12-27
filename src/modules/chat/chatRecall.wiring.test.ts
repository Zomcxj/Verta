import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * What taking a message back does to the session, and what it leaves alone. Read as text, the way
 * the other wiring tests in this repository are: the question is which call the handler makes.
 */
const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");
const close = readFileSync(
  new URL("../../../src-tauri/src/modules/agent_sessions/pi_chat.rs", import.meta.url),
  "utf8",
);
const native = readFileSync(
  new URL("../../../src/lib/native.ts", import.meta.url),
  "utf8",
);

function recallBody(): string {
  const start = pane.indexOf("const recall = useCallback");
  expect(start).toBeGreaterThan(-1);
  return pane.slice(start, pane.indexOf("\n  }, [", start));
}

describe("a recall", () => {
  it("rewrites the session's store, so a terminal on the same session reads a recall", () => {
    // Reported as "panel撤回 目前在cli显示被打断不是撤回": hiding the turn in the pane only left the
    // terminal drawing a reply that was interrupted. The store is what both views read.
    const body = recallBody();
    expect(body).toContain("recallTurn");
    expect(body).toContain("chatRecall");
    expect(body).toContain("storeMovedRef.current()");
    expect(body).toContain("rememberRecalled");
  });

  it("only forwards the session and pid for a shell with a stop control", () => {
    expect(pane).toMatch(/if \(job\.cancel === "pid"\) \{\s*void native\s*\.piKillProcess\(tab\.sessionId, Number\(job\.id\)\)/);
    expect(native).toMatch(/"pi_kill_process",\s*\{ sessionId, pid \}/);
  });

  it("takes the launch window from the session file, not from the renderer", () => {
    // A renderer-supplied timestamp was the whole identity evidence: with none, every live process
    // was trustable. The window now comes from the `bash` call and result the session recorded,
    // and the command does not accept a time from outside.
    const start = close.indexOf("pub async fn pi_kill_process");
    expect(start).toBeGreaterThan(-1);
    const body = close.slice(start, close.indexOf("fn questions_for_card", start));
    expect(body).not.toContain("launched_ms");
    expect(body).toContain("pi_stop_windows");
  });

  it("offers no recall for a tool whose store cannot take a message back", () => {
    // dsh has no rewind RPC and its log is never rewritten within a generation; zcode's rewind
    // forks or edits rather than removing. A local tombstone alone would make the pane disagree
    // with the store.
    expect(pane).toContain("onRecall={canRecall(tab.tool) ? recall : undefined}");
  });
});
