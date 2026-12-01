import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DeleteReport, SessionTarget } from "./types";

const deleteAgentSessions = vi.fn<(targets: SessionTarget[]) => Promise<DeleteReport>>();

vi.mock("./sessions", () => ({
  deleteAgentSessions: (targets: SessionTarget[]) => deleteAgentSessions(targets),
}));

const { useDeletionStore } = await import("./deletion");

const target = (id: string): SessionTarget => ({
  tool: "opencode",
  id,
  distro: null,
});

const report = (deleted: string[], failed: [string, string][]): DeleteReport => ({
  deleted: deleted.length,
  outcomes: [
    ...deleted.map((id) => ({ tool: "opencode" as const, id, deleted: true, reason: null })),
    ...failed.map(([id, reason]) => ({
      tool: "opencode" as const,
      id,
      deleted: false,
      reason,
    })),
  ],
});

describe("a delete that outlives the panel", () => {
  beforeEach(() => {
    deleteAgentSessions.mockReset();
    useDeletionStore.setState({ job: { kind: "idle" } });
  });

  it("stays running while the panel is gone, and holds the outcome for it", async () => {
    // The failing case this exists for: leaving the sessions view mid-delete lost the result, the
    // row came back on the next read and nothing said why.
    let settle: (value: DeleteReport) => void = () => {};
    deleteAgentSessions.mockReturnValue(
      new Promise<DeleteReport>((resolve) => {
        settle = resolve;
      }),
    );

    const run = useDeletionStore.getState().run([target("ses_a")]);
    expect(useDeletionStore.getState().job).toEqual({ kind: "running" });

    // The panel unmounts here; nothing clears the job.
    settle(report(["ses_a"], [["ses_b", "发行版 Ubuntu-22.04 里没有 pi 的会话目录"]]));
    await run;

    expect(useDeletionStore.getState().job).toEqual({
      kind: "settled",
      deleted: [target("ses_a")],
      failures: [
        {
          tool: "opencode",
          id: "ses_b",
          deleted: false,
          reason: "发行版 Ubuntu-22.04 里没有 pi 的会话目录",
        },
      ],
      failed: null,
    });
  });

  it("names only the targets that really went, so the rest keep their tick", async () => {
    // Clearing the whole selection took the ticks off sessions the delete never touched, and a row
    // that failed came back unticked as if it had gone.
    deleteAgentSessions.mockResolvedValue(
      report(["ses_a"], [["ses_b", "boom"]]),
    );
    await useDeletionStore.getState().run([target("ses_a"), target("ses_b")]);
    const job = useDeletionStore.getState().job;
    expect(job.kind).toBe("settled");
    if (job.kind !== "settled") return;
    expect(job.deleted.map((t) => t.id)).toEqual(["ses_a"]);
    expect(job.failures.map((o) => o.id)).toEqual(["ses_b"]);
  });

  it("keeps the same id in another source apart", async () => {
    // The id alone is not the row: the same id in a distro is a different session, and unticking
    // by id would have taken both.
    deleteAgentSessions.mockResolvedValue(report(["ses_a"], []));
    await useDeletionStore.getState().run([
      { tool: "opencode", id: "ses_a", distro: "Ubuntu-22.04" },
    ]);
    const job = useDeletionStore.getState().job;
    if (job.kind !== "settled") throw new Error("expected settled");
    expect(job.deleted).toEqual([
      { tool: "opencode", id: "ses_a", distro: "Ubuntu-22.04" },
    ]);
  });

  it("keeps a request that failed at the transport as an outcome, not a crash", async () => {
    deleteAgentSessions.mockRejectedValue(new Error("invoke failed"));
    await useDeletionStore.getState().run([target("ses_a")]);
    expect(useDeletionStore.getState().job).toEqual({
      kind: "settled",
      deleted: [],
      failures: [],
      failed: "Error: invoke failed",
    });
  });

  it("does not start a second delete while one is running", async () => {
    let settle: (value: DeleteReport) => void = () => {};
    deleteAgentSessions.mockReturnValue(
      new Promise<DeleteReport>((resolve) => {
        settle = resolve;
      }),
    );
    const first = useDeletionStore.getState().run([target("ses_a")]);
    await useDeletionStore.getState().run([target("ses_b")]);
    expect(deleteAgentSessions).toHaveBeenCalledTimes(1);
    settle(report(["ses_a"], []));
    await first;
  });

  it("refuses an empty target list without touching the backend", async () => {
    await useDeletionStore.getState().run([]);
    expect(deleteAgentSessions).not.toHaveBeenCalled();
    expect(useDeletionStore.getState().job).toEqual({ kind: "idle" });
  });

  it("clears a settled job so a remount does not repeat it", async () => {
    deleteAgentSessions.mockResolvedValue(report([], [["ses_b", "boom"]]));
    await useDeletionStore.getState().run([target("ses_b")]);
    expect(useDeletionStore.getState().job.kind).toBe("settled");
    useDeletionStore.getState().clear();
    expect(useDeletionStore.getState().job).toEqual({ kind: "idle" });
  });
});
