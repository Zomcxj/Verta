import { cn } from "@/lib/utils";
import type { ReactNode } from "react";

type Props = {
  title: ReactNode;
  description?: string;
  children: React.ReactNode;
  className?: string;
};

export function SettingRow({ title, description, children, className }: Props) {
  return (
    <div
      // The settings search jumps to a row by the text it searched for: the
      // title is interface text, and a string title is what that lookup
      // matches on.
      data-setting={typeof title === "string" ? title : undefined}
      className={cn(
        "flex justify-between gap-4 rounded-lg border border-border/60 bg-card/60 px-3 py-2.5",
        // A row with no second line has one line of text against a control that may be taller than
        // it: centred, rather than the title pinned to the top with a gap under it.
        description ? "items-start" : "items-center",
        className,
      )}
    >
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-[12.5px] font-medium">{title}</span>
        {description ? (
          <span className="text-[10.5px] leading-relaxed text-muted-foreground">
            {description}
          </span>
        ) : null}
      </div>
      <div className="flex shrink-0 items-center">{children}</div>
    </div>
  );
}
