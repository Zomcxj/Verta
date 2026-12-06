import type { PanelJob, SessionPanel } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { useState } from "react";

export const composerChipClass = "shrink-0 rounded bg-foreground/5 px-1.5 py-0.5 text-[11px] text-muted-foreground hover:bg-accent/50 hover:text-foreground";
export const composerChipClassLg = "shrink-0 rounded bg-foreground/5 px-1.5 py-0.5 text-[12px] text-muted-foreground hover:bg-accent/50 hover:text-foreground";
export const composerListClass = "mt-0.5 max-h-24 overflow-y-auto rounded border border-border/60";

/** What a job is, in the reader's language. */
function jobKindLabel(kind: string, t: ReturnType<typeof useT>, count = 1): string {
  if (kind === "shell") return t(count === 1 ? "chat.job.shell" : "chat.job.shellPlural");
  if (kind === "agent") return t(count === 1 ? "chat.job.agent" : "chat.job.agentPlural");
  return kind;
}

function JobRow({ job }: { job: PanelJob }) {
  const t = useT();
  return (
    <li
      data-chat-job={job.kind}
      className="flex min-w-0 items-center gap-2 px-1 py-0.5 text-[11px] text-muted-foreground"
    >
      <span className="shrink-0 rounded bg-foreground/5 px-1 py-0.5 text-[10px] uppercase tracking-wide">
        {jobKindLabel(job.kind, t)}
      </span>
      <span className="min-w-0 flex-1 truncate font-mono" title={job.title}>
        {job.title || job.id}
      </span>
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
export function JobsChips({ panel, extraChip, extraList }: {
  panel: SessionPanel | null;
  extraChip?: React.ReactNode;
  extraList?: React.ReactNode;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const jobs = panel?.jobs ?? [];
  if (jobs.length === 0 && !extraChip) return null;
  const counts = new Map<string, number>();
  for (const job of jobs) counts.set(job.kind, (counts.get(job.kind) ?? 0) + 1);
  return (
    <div data-chat-jobs={jobs.length > 0 ? "" : undefined} className="mb-1 min-w-0 px-1">
      <div className="flex flex-wrap items-center gap-1">
        {[...counts].map(([kind, count]) => (
          <button
            key={kind}
            type="button"
            data-chat-job={kind}
            title={jobs
              .filter((job) => job.kind === kind)
              .map((job) => job.title || job.id)
              .join("\n")}
            onClick={() => setOpen((current) => !current)}
            aria-expanded={open}
            className={composerChipClass}
          >
            {t("chat.jobsCount", { count, kind: jobKindLabel(kind, t, count) })}
          </button>
        ))}
        {extraChip}
      </div>
      {open && jobs.length > 0 ? (
        <ul className={composerListClass}>
          {jobs.map((job) => (
            <JobRow key={`${job.kind}:${job.id}`} job={job} />
          ))}
        </ul>
      ) : null}
      {extraList}
    </div>
  );
}
