import type { PanelJob, SessionPanel } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { useState } from "react";

export const composerChipClass = "shrink-0 rounded bg-foreground/5 px-1.5 py-0.5 text-[11px] text-muted-foreground hover:bg-accent/50 hover:text-foreground";
export const composerListClass = "mt-0.5 max-h-24 overflow-y-auto rounded border border-border/60";

/** What a job is, in the reader's language. */
function jobKindLabel(kind: string, t: ReturnType<typeof useT>, count = 1): string {
  const name = jobKind(kind);
  if (name === "shell") return t(count === 1 ? "chat.job.shell" : "chat.job.shellPlural");
  if (name === "agent") return t(count === 1 ? "chat.job.agent" : "chat.job.agentPlural");
  return count === 1 || /s$/i.test(kind) ? kind : `${kind}s`;
}

/**
 * What a job is, for the purpose of what can be done with it.
 *
 * The stores name the same work differently - `agent` in opencode's job table, `subagent` in a
 * claude transcript, `task` in a part - so every decision about a row asks this rather than
 * comparing the spelling. Comparing it directly is what made an opencode subagent's row unopenable
 * while a claude one worked.
 */
/**
 * Whether a row can be opened at all.
 *
 * A subagent has a conversation of its own to read in every store. A shell has one in opencode and
 * in claude - the job's own output, the CLI's task file - but not in pi: there the command was
 * backgrounded by the shell itself, and there is nothing written down to read. A row that can only
 * report "there is nothing to show" is not a control, so it is drawn as plain text rather than as
 * a button that opens an empty window.
 */
/**
 * Which count's rows are open after clicking it.
 *
 * One count at a time: clicking the open one closes it, clicking another closes the first and
 * opens that one. It is a function rather than a line inside the component so the sequence
 * (open, close, switch) is testable - this environment has no DOM, so a click is this call.
 */
export function nextOpenKind(current: string | null, clicked: string): string | null {
  return current === clicked ? null : clicked;
}

/** The rows a count stands for, or none while it is closed. */
export function rowsForKind(jobs: readonly PanelJob[], openKind: string | null): PanelJob[] {
  if (openKind === null) return [];
  return jobs.filter((job) => jobKind(job.kind) === openKind);
}

/**
 * Whether a row carries a stop control./**
 * Whether a row carries a stop control.
 *
 * The store is the authority: it sets `cancel` only when it has a handle that can end the work -
 * opencode's job table, claude's `stop_task` for a task or a subagent, pi's pid under its own
 * process. The pane's own guess about which kinds are stoppable is what left claude's subagents
 * with no control at all, though the CLI does stop them.
 */
export function jobCanCancel(job: PanelJob): boolean {
  return job.cancel !== null && job.cancel !== undefined;
}

export function jobOpens(tool: string, kind: string): boolean {
  const name = jobKind(kind);
  if (name === "agent") return true;
  if (name === "shell") return tool === "opencode" || tool === "claude";
  return false;
}

export function jobKind(kind: string): "shell" | "agent" | "other" {
  const name = kind.toLowerCase();
  if (name === "shell" || name === "bash") return "shell";
  if (name === "agent" || name === "subagent" || name === "task") return "agent";
  return "other";
}

function JobRow({ job, onCancel, onOpen }: { job: PanelJob; onCancel?: () => void; onOpen?: () => void }) {
  const t = useT();
  return (
    <li
      data-chat-job={job.kind}
      className="flex min-w-0 items-center gap-2 px-1 py-0.5 text-[11px] text-muted-foreground"
    >
      <span className="shrink-0 rounded bg-foreground/5 px-1 py-0.5 text-[10px] uppercase tracking-wide">
        {jobKindLabel(job.kind, t)}
      </span>
      {onOpen === undefined ? (
        <span className="min-w-0 flex-1 truncate font-mono" title={job.title}>
          {job.title || job.id}
        </span>
      ) : (
        // A subagent's own work is not in this transcript, so its row opens it rather than only
        // naming it.
        <button
          type="button"
          data-chat-job-open=""
          title={t("chat.jobOpen")}
          onClick={onOpen}
          className="min-w-0 flex-1 truncate text-left font-mono hover:text-foreground hover:underline"
        >
          {job.title || job.id}
        </button>
      )}
      {onCancel === undefined ? null : (
        <button
          type="button"
          data-chat-job-cancel=""
          // A row with no handle of its own is ended by stopping the turn, and the label says so.
          title={t("chat.jobCancel")}
          aria-label={t("chat.jobCancel")}
          onClick={onCancel}
          className="shrink-0 rounded px-1 text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          ×
        </button>
      )}
    </li>
  );
}

/**
 * The work a session left running, as counts beside the box the next message is written in.
 *
 * A background shell and a subagent outlive the message that started them, so the transcript
 * cannot show them - its last block already says `completed`. The counts sit at the box's top-left
 * because that is where the reader is: they belong to what is about to be sent, not to the
 * transcript above it. Clicking a count opens what is behind it, so the titles are not lost.
 */
export function JobsChips({ panel, tool, error, extraChip, extraList, onCancelJob, onOpenJob }: {
  panel: SessionPanel | null;
  /** Whose store the rows come from: it decides which of them has a record to open. */
  tool: string;
  /** Why the store could not be read, when it could not be: an empty strip is not the same thing. */
  error?: string | null;
  extraChip?: React.ReactNode;
  extraList?: React.ReactNode;
  /** Stop a job the session left running. Absent when the pane cannot reach the service. */
  onCancelJob?: (job: PanelJob) => void;
  /** Open what a background subagent did. Absent when the pane has nothing to read. */
  onOpenJob?: (job: PanelJob) => void;
}) {
  const t = useT();
  // One count at a time: a count is what the reader clicks, and the list under it is that count's
  // own rows. Two counts side by side are two lists, not one list of everything.
  const [openKind, setOpenKind] = useState<string | null>(null);
  const jobs = panel?.jobs ?? [];
  if (jobs.length === 0 && !extraChip && !error) return null;
  // Counted by what a job *is*, not by what its store calls it: opencode says `subagent` where a
  // transcript says `agent`, and those are one kind of work. The store's own word is kept for a
  // kind this build does not know, so the chip still reads as whatever that store called it.
  const counts = new Map<string, { count: number; raw: string }>();
  for (const job of jobs) {
    const kind = jobKind(job.kind);
    const entry = counts.get(kind);
    if (entry === undefined) counts.set(kind, { count: 1, raw: job.kind });
    else entry.count += 1;
  }
  const shown = rowsForKind(jobs, openKind);
  return (
    <div data-chat-jobs={jobs.length > 0 ? "" : undefined} className="mb-1 min-w-0 px-1">
      <div className="flex flex-wrap items-center gap-1">
        {[...counts].map(([kind, { count, raw }]) => (
          <button
            key={kind}
            type="button"
            data-chat-job={kind}
            title={jobs
              .filter((job) => jobKind(job.kind) === kind)
              .map((job) => job.title || job.id)
              .join("\n")}
            onClick={() => setOpenKind((current) => nextOpenKind(current, kind))}
            aria-expanded={openKind === kind}
            className={composerChipClass}
          >
            {t("chat.jobsCount", {
              count,
              kind: jobKindLabel(kind === "other" ? raw : kind, t, count),
            })}
          </button>
        ))}
        {extraChip}
        {error ? (
          <span
            data-chat-jobs-error=""
            className="min-w-0 flex-1 truncate text-[11px] text-destructive"
            title={error}
          >
            {t("chat.jobsUnreadable")}
          </span>
        ) : null}
      </div>
      {shown.length > 0 ? (
        <ul className={composerListClass}>
          {shown.map((job) => (
            <JobRow
              key={`${job.kind}:${job.id}`}
              job={job}
              // A row carries a handle exactly when its store can stop it: a job the service
              // owns, a claude task or subagent the CLI owns, a pid under pi's own process. The
              // pane draws the × from that and asks nothing further - its own guess about which
              // kinds are stoppable is what hid claude's subagents, which `stop_task` does stop.
              onCancel={
                onCancelJob === undefined || !jobCanCancel(job)
                  ? undefined
                  : () => onCancelJob(job)
              }
              // Only a row that has a record of its own: a subagent's conversation, a shell's
              // output where that store keeps one.
              onOpen={
                onOpenJob === undefined || !jobOpens(tool, job.kind)
                  ? undefined
                  : () => onOpenJob(job)
              }
            />
          ))}
        </ul>
      ) : null}
      {extraList}
    </div>
  );
}
