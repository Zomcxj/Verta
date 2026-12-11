import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { SessionPanel } from "@/lib/native";
import {
  JobsChips,
  jobCanCancel,
  jobKind,
  jobOpens,
  nextOpenKind,
  rowsForKind,
} from "./SessionStatus";

const panel = (over: Partial<SessionPanel> = {}): SessionPanel => ({
  jobs: [],
  ...over,
});

describe("the work a session left running", () => {
  it("counts it by kind beside the box", () => {
    // The reader asked for "2 shell 2 subagents" at the box's top-left: counts, not a list, because
    // the box is where the next message is written and the list would push the words down.
    const out = renderToString(
      createElement(JobsChips, {
        tool: "opencode",
        panel: panel({
          jobs: [
            {
              id: "sh_1",
              kind: "shell",
              title: "pnpm dev",
              status: "running",
              sinceMs: 1,
              childSessionId: null,
              cancel: "job",
            },
            {
              id: "sh_2",
              kind: "shell",
              title: "tail -f log",
              status: "running",
              sinceMs: 2,
              childSessionId: null,
              cancel: "job",
            },
            {
              id: "msg_1",
              kind: "agent",
              title: "调研 X",
              status: "running",
              sinceMs: 3,
              childSessionId: "ses_child",
              cancel: "job",
            },
          ],
        }),
      }),
    );
    expect(out).toContain("2 shells");
    expect(out).toContain("1 subagent");
    // One count per kind, and the titles ride along as the button's own hint.
    expect(out.match(/data-chat-job=/g)).toHaveLength(2);
    expect(out).toContain("pnpm dev");
    expect(out).toContain("调研 X");
  });

  it("keeps every kind's rows closed until its own count is clicked", () => {
    // Two counts beside the box are two lists, not one list of everything: opening `shells` must
    // not open the subagents with it.
    const out = renderToString(
      createElement(JobsChips, {
        tool: "opencode",
        panel: panel({
          jobs: [
            {
              id: "sh_1",
              kind: "shell",
              title: "pnpm dev",
              status: "running",
              sinceMs: 1,
              childSessionId: null,
              cancel: "job",
            },
            {
              id: "msg_1",
              kind: "agent",
              title: "调研 X",
              status: "running",
              sinceMs: 2,
              childSessionId: "ses_child",
              cancel: "job",
            },
          ],
        }),
      }),
    );
    expect(out.match(/aria-expanded="false"/g)).toHaveLength(2);
    expect(out).not.toContain("<li");
  });

  it("reads every store's spelling of a subagent as one, so its row can be opened", () => {
    // opencode's job table says `subagent`, a claude transcript says `agent`, a part says `task`.
    // The open button compared the raw word to "agent", which is why an opencode subagent's row
    // could not be opened while a claude one could.
    expect(jobKind("subagent")).toBe("agent");
    expect(jobKind("agent")).toBe("agent");
    expect(jobKind("task")).toBe("agent");
    expect(jobKind("Subagent")).toBe("agent");
    expect(jobKind("shell")).toBe("shell");
    expect(jobKind("bash")).toBe("shell");
  });

  it("opens one count's rows, closes them on a second click, and switches on a third", () => {
    // This environment has no DOM, so a click *is* this call: the component's button is wired to
    // it directly, and the sequence below is what the reader's three clicks produce.
    const jobs = [
      { id: "sh_1", kind: "shell", title: "pnpm dev", status: "running", sinceMs: 1, childSessionId: null, cancel: "job" },
      { id: "msg_1", kind: "agent", title: "调研 X", status: "running", sinceMs: 2, childSessionId: "ses_c", cancel: "job" },
    ];
    let open = nextOpenKind(null, "shell");
    expect(open).toBe("shell");
    expect(rowsForKind(jobs, open).map((job) => job.id)).toEqual(["sh_1"]);
    // The same count again closes it, and nothing is left open.
    open = nextOpenKind(open, "shell");
    expect(open).toBeNull();
    expect(rowsForKind(jobs, open)).toEqual([]);
    // Another count takes over rather than adding a second list.
    open = nextOpenKind("shell", "agent");
    expect(open).toBe("agent");
    expect(rowsForKind(jobs, open).map((job) => job.id)).toEqual(["msg_1"]);
  });

  it("draws the stop control from the store's own handle, not from the kind", () => {
    // claude's subagent rows were the loss: the pane only offered × for shells, so a running
    // subagent could not be stopped even though the CLI takes `stop_task` for one. The store sets
    // `cancel` when it has a handle, and that is the whole rule.
    const job = (kind: string, cancel: string | null) => ({
      id: `${kind}-1`,
      kind,
      title: kind,
      status: "running",
      sinceMs: 1,
      childSessionId: null,
      cancel,
    });
    expect(jobCanCancel(job("agent", "task"))).toBe(true);
    expect(jobCanCancel(job("shell", "task"))).toBe(true);
    expect(jobCanCancel(job("shell", "pid"))).toBe(true);
    expect(jobCanCancel(job("shell", "job"))).toBe(true);
    // pi has no way to stop a detached subagent, so its row is a report.
    expect(jobCanCancel(job("subagent", null))).toBe(false);
  });

  it("offers no window where the store kept nothing to read", () => {
    // pi has no record of a shell it backgrounded - the shell itself was told to go on - so its
    // row names the process and nothing else. A button that opens an empty window is worse than a
    // row that says it is only a report.
    expect(jobOpens("pi", "shell")).toBe(false);
    expect(jobOpens("opencode", "shell")).toBe(true);
    expect(jobOpens("claude", "shell")).toBe(true);
    // A subagent has a conversation of its own in every store.
    expect(jobOpens("pi", "subagent")).toBe(true);
    expect(jobOpens("claude", "agent")).toBe(true);
    expect(jobOpens("opencode", "subagent")).toBe(true);
  });

  it("stays out of the way when nothing is running", () => {
    expect(renderToString(createElement(JobsChips, { panel: null, tool: "opencode" }))).toBe("");
    expect(renderToString(createElement(JobsChips, { panel: panel(), tool: "opencode" }))).toBe("");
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
          cancel: "job",
        })),
      );
      const html = renderToString(createElement(JobsChips, { panel: panel({ jobs }), tool: "opencode" }));
      expect(html).toContain(count === 1 ? ">1 shell</button>" : ">2 shells</button>");
      expect(html).toContain(count === 1 ? ">1 subagent</button>" : ">2 subagents</button>");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
