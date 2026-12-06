import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { SessionPanel } from "@/lib/native";
import { JobsChips } from "./SessionStatus";

const panel = (over: Partial<SessionPanel> = {}): SessionPanel => ({
  model: null,
  provider: null,
  effort: null,
  jobs: [],
  ...over,
});

describe("the work a session left running", () => {
  it("counts it by kind beside the box", () => {
    // The reader asked for "2 shell 2 subagents" at the box's top-left: counts, not a list, because
    // the box is where the next message is written and the list would push the words down.
    const out = renderToString(
      createElement(JobsChips, {
        panel: panel({
          jobs: [
            {
              id: "sh_1",
              kind: "shell",
              title: "pnpm dev",
              status: "running",
              sinceMs: 1,
              childSessionId: null,
            },
            {
              id: "sh_2",
              kind: "shell",
              title: "tail -f log",
              status: "running",
              sinceMs: 2,
              childSessionId: null,
            },
            {
              id: "msg_1",
              kind: "agent",
              title: "调研 X",
              status: "running",
              sinceMs: 3,
              childSessionId: "ses_child",
            },
          ],
        }),
      }),
    );
    expect(out).toContain("2 Shells");
    expect(out).toContain("1 子代理");
    // One count per kind, and the titles ride along as the button's own hint.
    expect(out.match(/data-chat-job=/g)).toHaveLength(2);
    expect(out).toContain("pnpm dev");
    expect(out).toContain("调研 X");
  });

  it("stays out of the way when nothing is running", () => {
    expect(renderToString(createElement(JobsChips, { panel: null }))).toBe("");
    expect(renderToString(createElement(JobsChips, { panel: panel() }))).toBe("");
  });

  it.each([1, 2])("uses the English label for %i shells and subagents", (count) => {
    vi.stubGlobal("navigator", { language: "en-US" });
    try {
      const jobs = ["shell", "agent"].flatMap((kind) =>
        Array.from({ length: count }, (_, index) => ({
          id: `${kind}:${index}`,
          kind,
          title: kind,
          status: "running",
          sinceMs: 1,
          childSessionId: null,
        })),
      );
      const html = renderToString(createElement(JobsChips, { panel: panel({ jobs }) }));
      expect(html).toContain(count === 1 ? ">1 Shell</button>" : ">2 Shells</button>");
      expect(html).toContain(count === 1 ? ">1 Subagent</button>" : ">2 Subagents</button>");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
