import { create } from "zustand";
import { deleteAgentSessions } from "./sessions";
import type { DeleteOutcome, SessionTarget } from "./types";

/**
 * A delete that outlives the panel.
 *
 * The panel is unmounted when the sidebar switches to the file tree, and a delete takes as long as
 * the stores under it: sessions in a distro are removed by a program run inside that distro, which
 * is seconds. Kept in component state, the request kept running but its result landed on a component
 * that no longer existed, so the row came back on the next read with nothing said about why, and the
 * "Done" button came back enabled while a delete was still in flight.
 *
 * The job lives here instead, outside React, and the panel reads it when it mounts: a reader who
 * leaves the sessions view mid-delete and comes back sees the same job still running, then its
 * outcome.
 */
export type DeletionJob =
  | { kind: "idle" }
  | { kind: "running" }
  /** Finished. `failures`, `failed` and `deleted` are what the panel has not shown yet. */
  | {
      kind: "settled";
      /** The targets that really went, so the panel can untick exactly those. */
      deleted: readonly SessionTarget[];
      failures: readonly DeleteOutcome[];
      failed: string | null;
    };

type State = {
  job: DeletionJob;
  /** Starts one delete. A second call while one is running is refused: it would be two dialogs
   * racing over one list, and the panel disables the button anyway. */
  run: (targets: readonly SessionTarget[]) => Promise<void>;
  /** Clears a settled job once the panel has shown it, so a remount does not repeat it. */
  clear: () => void;
};

export const useDeletionStore = create<State>((set, get) => ({
  job: { kind: "idle" },
  run: async (targets) => {
    if (targets.length === 0) return;
    if (get().job.kind === "running") return;
    set({ job: { kind: "running" } });
    const sent = [...targets];
    try {
      const report = await deleteAgentSessions(sent);
      set({
        job: {
          kind: "settled",
          deleted: deletedOf(sent, report.outcomes),
          failures: report.outcomes.filter((outcome) => !outcome.deleted),
          failed: null,
        },
      });
    } catch (error) {
      set({
        job: {
          kind: "settled",
          deleted: [],
          failures: [],
          failed: String(error),
        },
      });
    }
  },
  clear: () => set({ job: { kind: "idle" } }),
}));

/**
 * Which of the targets that were sent really went.
 *
 * Matched by tool and id rather than by position: the answer's order is the backend's business, and
 * a row that stayed because the delete failed is still on screen and still ticked.
 */
function deletedOf(
  sent: readonly SessionTarget[],
  outcomes: readonly DeleteOutcome[],
): SessionTarget[] {
  const remaining = [...sent];
  const gone: SessionTarget[] = [];
  for (const outcome of outcomes) {
    if (!outcome.deleted) continue;
    const at = remaining.findIndex(
      (target) => target.tool === outcome.tool && target.id === outcome.id,
    );
    if (at < 0) continue;
    gone.push(remaining[at]);
    remaining.splice(at, 1);
  }
  return gone;
}
