import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");

/** The effect that subscribes to one agent, and the cleanup that ends it. */
function effectAfter(marker: string): string {
  const start = pane.indexOf(marker);
  expect(start).toBeGreaterThan(-1);
  const end = pane.indexOf("\n  }, [", start);
  expect(end).toBeGreaterThan(start);
  return pane.slice(start, end);
}

describe("chat pane lifetime", () => {
  it("keeps a claude or pi turn alive when another tab is on screen", () => {
    // Switching tabs must not close the process: a card waiting for an answer is the whole
    // reason the reader comes back, and a killed process leaves the CLI blocked on a tool.
    const owned = effectAfter("The stream for the two agents this app runs itself.");
    expect(owned).toContain("native.claudeClose");
    expect(owned).toContain("native.piClose");
    const dependencies = pane.slice(
      pane.indexOf("\n  }, [", pane.indexOf("The stream for the two agents")),
      pane.indexOf("\n", pane.indexOf("\n  }, [", pane.indexOf("The stream for the two agents")) + 2),
    );
    expect(dependencies).not.toContain("visible");
  });

  it("does not drop the service subscription while the tab is hidden", () => {
    const service = effectAfter("// The service's stream:");
    expect(service).toContain("native.chatWatch");
    const dependencies = pane.slice(
      pane.indexOf("\n  }, [", pane.indexOf("// The service's stream:")),
      pane.indexOf("\n", pane.indexOf("\n  }, [", pane.indexOf("// The service's stream:")) + 2),
    );
    expect(dependencies).not.toContain("visible");
  });

  it("keeps a session's stopped jobs and floating window outside the tab", () => {
    // Two tabs can show the same pi session. Each one used to own its stopped ids and its window,
    // so stopping a row in one left it running in the other.
    expect(pane).toContain("useChatPanelSession");
    expect(pane).toContain("stopSessionTask");
    expect(pane).toContain("openSessionJob");
    expect(pane).not.toContain("const [stoppedTasks, setStoppedTasks]");
    expect(pane).not.toContain("const [jobView, setJobView]");
  });

  it("stops each agent through the process that owns its turn", () => {
    // A pi session id is a UUID, not opencode's `ses...`. Sending it to `chat_interrupt` answered
    // 400 and left the turn running; pi's RPC abort is the stop that process understands.
    const start = pane.indexOf("const stop = useCallback");
    expect(start).toBeGreaterThan(-1);
    const stop = pane.slice(start, pane.indexOf("\n  }, [", start));
    expect(stop).toContain("native.claudeStop");
    expect(stop).toContain("native.piAbort");
    expect(stop).toContain("native.chatInterrupt");
  });
});
