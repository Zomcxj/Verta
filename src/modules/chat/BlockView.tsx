import { cn } from "@/lib/utils";
import type { ConversationBlock } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { MarkdownRender } from "@/modules/markdown/MarkdownRender";
import { useEffect, useState } from "react";
import { chatBlockSummary, clampForDisplay, prettyJson } from "./lib/blocks";
import type { Density } from "./lib/density";

type Props = {
  block: ConversationBlock;
  /** How much of a call's machinery is on screen. Collapsed, one grey line per call. */
  density?: Density;
  /** Whether the turn this block belongs to is still in flight. */
  running?: boolean;
};

/**
 * How a piece of machinery is doing, as the light beside it says.
 *
 * `running` is a tool or a thought that is happening now, `done` one that finished, `error` one
 * that failed. The light is the only thing that differs: the line itself stays one line of grey
 * monospace either way, because a turn can hold a dozen of these.
 */
type Light = "running" | "done" | "error";

/**
 * One piece of a transcript, drawn by what it is rather than by which store it came from.
 *
 * The transcript is read as a conversation, not as a log: what the reader said is a bubble on the
 * right, what came back is plain text at a reading width. Everything a tool carried - its
 * arguments and its answer - starts collapsed and sits one shade quieter than the prose, so a turn
 * with eight tool calls still reads as an answer. A tool part can hold a whole file, and a pane
 * that opens with all of it in the document is unreadable and slow.
 */
export function BlockView({ block, density = "collapsed", running = false }: Props) {
  // A reader who hides the machinery is reading the conversation, not the work: the thoughts and
  // the calls go entirely, while files and patches stay - those are what the answer is about.
  const showMachinery = density !== "hidden";
  switch (block.kind) {
    case "text":
      return <TextBlock block={block} />;
    case "reasoning":
      return showMachinery ? (
        <ReasoningBlock
          block={block}
          density={density}
          // A thought is settled once the turn that wrote it has ended. Only the blocks this turn
          // streamed (`live:` ids) can still be arriving; the rest are history.
          light={running && block.id.startsWith("live:") ? "running" : "done"}
        />
      ) : null;
    case "tool":
      return showMachinery ? (
        <ToolCallBlock block={block} density={density} />
      ) : null;
    case "file":
      return <RowBlock block={block} labelKey="chat.file" kind="file" />;
    case "patch":
      return <RowBlock block={block} labelKey="chat.patch" kind="patch" />;
    default:
      return <UnknownBlock block={block} />;
  }
}

/**
 * The body of the conversation: the user's words and the assistant's answer, as markdown.
 *
 * `path` is empty on purpose: a transcript is not a file, so relative images in it have
 * nothing to resolve against. Neither side is labelled - a bubble on the right and prose on the
 * left say who is speaking without a heading over every paragraph.
 */
function TextBlock({ block }: { block: ConversationBlock }) {
  const text = block.text ?? "";
  if (block.role === "user") {
    return (
      <div data-chat-role="user" className="flex justify-end pb-3">
        <div className="max-w-[85%] rounded-2xl bg-accent/50 px-3 py-2">
          <MarkdownRender content={text} path="" />
        </div>
      </div>
    );
  }
  return (
    <div data-chat-role={block.role} className="pb-2">
      <MarkdownRender content={text} path="" />
    </div>
  );
}

/** What the agent was thinking: a preview line, and the whole thought on request. */
function ReasoningBlock({
  block,
  density,
  light,
}: {
  block: ConversationBlock;
  density: Density;
  light: Light;
}) {
  const t = useT();
  const text = block.text ?? "";
  // A thought with no words in it is not a thought: drawing one leaves an empty control sitting
  // in the middle of the answer.
  if (text.trim() === "") return null;
  return (
    <Disclosure
      label={t("chat.reasoning")}
      summary={chatBlockSummary(block)}
      light={light}
      defaultOpen={density === "expanded"}
    >
      <pre className="whitespace-pre-wrap break-words text-[11px] text-muted-foreground">
        {text}
      </pre>
    </Disclosure>
  );
}

/**
 * A tool call: which tool, whether it finished, and - only once opened - what it was given
 * and what it answered.
 */
function ToolCallBlock({
  block,
  density,
}: {
  block: ConversationBlock;
  density: Density;
}) {
  const t = useT();
  const tool = block.tool;
  if (!tool) return null;
  const input = clampForDisplay(prettyJson(tool.input) ?? "");
  const output = clampForDisplay(tool.output ?? "");
  return (
    <Disclosure
      label={t("chat.tool")}
      summary={chatBlockSummary(block)}
      light={
        tool.status === "error"
          ? "error"
          : tool.status === "running"
            ? "running"
            : "done"
      }
      defaultOpen={density === "expanded"}
    >
      <div className="flex flex-col gap-2">
        {input.text ? (
          <LabelledText label={t("chat.toolInput")} text={input.text} truncated={input.truncated} />
        ) : null}
        {output.text ? (
          <LabelledText
            label={t("chat.toolOutput")}
            text={output.text}
            truncated={output.truncated}
          />
        ) : null}
      </div>
    </Disclosure>
  );
}

/**
 * A file part or the record of a file change: a label and one line naming what it is.
 *
 * An attachment carries its bytes as a data URL of unbounded size, and a patch carries only
 * file names - so neither puts a payload in the document. A screenshot is named, not inlined.
 */
function RowBlock({
  block,
  labelKey,
  kind,
}: {
  block: ConversationBlock;
  labelKey: "chat.file" | "chat.patch";
  kind: "file" | "patch";
}) {
  const t = useT();
  return (
    <div
      data-chat-row={kind}
      className="flex min-w-0 items-center gap-2 pb-1 text-[11px] text-muted-foreground"
    >
      <span className="shrink-0">{t(labelKey)}</span>
      <span className="truncate font-mono opacity-70">{block.text}</span>
    </div>
  );
}

/**
 * A part this build does not know. Shown as the JSON it is, so a store that grew a new kind
 * says so instead of leaving a hole in the conversation.
 */
function UnknownBlock({ block }: { block: ConversationBlock }) {
  const t = useT();
  return (
    <Disclosure
      label={t("chat.unknownPart")}
      summary={chatBlockSummary(block)}
      light="done"
    >
      <pre className="whitespace-pre-wrap break-words text-[11px] text-muted-foreground">
        {block.raw}
      </pre>
    </Disclosure>
  );
}

/**
 * A collapsed block: one quiet line that names it, and its body only when asked for.
 *
 * Closed, it is a dot and a line of grey text with no box at all - a turn can hold a dozen of
 * these, and a dozen boxes would read louder than the answer they belong to.
 */
function Disclosure({
  label,
  summary,
  light,
  defaultOpen = false,
  children,
}: {
  label: string;
  summary: string;
  light: Light;
  defaultOpen?: boolean;
  children: React.ReactNode;
}) {
  const [open, setOpen] = useState(defaultOpen);
  // Switching density is a new decision about this block, so it replaces the old one.
  useEffect(() => {
    setOpen(defaultOpen);
  }, [defaultOpen]);
  return (
    <div
      data-chat-disclosure=""
      className={cn(
        "min-w-0 pb-0.5",
        open && "mb-1 rounded-md border bg-card/40",
        open && (light === "error" ? "border-destructive/50" : "border-border/50"),
      )}
    >
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((was) => !was)}
        className="flex w-full min-w-0 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[11px] text-muted-foreground hover:bg-accent/40"
      >
        <StatusLight light={light} />
        <span className="shrink-0">{label}</span>
        <span className="min-w-0 flex-1 truncate font-mono opacity-60">
          {summary}
        </span>
      </button>
      {open ? (
        <div className="min-w-0 border-t border-border/50 px-2 py-1.5">
          {children}
        </div>
      ) : null}
    </div>
  );
}

/**
 * The light beside a tool or a thought.
 *
 * It breathes while the work is happening and holds steady once it is over: green for a call that
 * finished, red for one that failed. The animation is the tab strip's own (`verta-state-breathe`),
 * so a window nobody is looking at stops it with everything else.
 */
function StatusLight({ light }: { light: Light }) {
  const t = useT();
  return (
    // biome-ignore lint/a11y/useAriaPropsSupportedByRole: the light repeats what the line's own summary says; an image role would announce it twice
    <span
      aria-label={t(`chat.light.${light}`)}
      data-chat-light={light}
      className={cn(
        "size-1.5 shrink-0 rounded-full",
        light === "running" && "bg-orange-500 verta-state-breathe verta-state-indicator",
        light === "done" && "bg-emerald-500",
        light === "error" && "bg-destructive",
      )}
    />
  );
}

/** A named block of preformatted text, saying so when it was cut. */
function LabelledText({
  label,
  text,
  truncated,
}: {
  label: string;
  text: string;
  truncated: boolean;
}) {
  const t = useT();
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <span className="text-[10px] text-muted-foreground">
        {truncated ? t("chat.truncatedLabel", { label }) : label}
      </span>
      <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-words rounded bg-muted/40 p-1.5 font-mono text-[11px]">
        {text}
      </pre>
    </div>
  );
}
