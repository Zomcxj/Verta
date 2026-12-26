import {
  AiBrain01Icon,
  AiMagicIcon,
  ArrowTurnBackwardIcon,
  BookOpen01Icon,
  ComputerTerminal01Icon,
  Copy01Icon,
  FilePenIcon,
  GlobeIcon,
  QuestionIcon,
  Search01Icon,
  Tick02Icon,
  Wrench01Icon,
} from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { cn } from "@/lib/utils";
import { copyToClipboard } from "@/lib/clipboard";
import { type ConversationBlock, native } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { MarkdownRender } from "@/modules/markdown/MarkdownRender";
import { memo, useEffect, useState } from "react";
import { chatBlockSummary, clampForDisplay, prettyJson } from "./lib/blocks";
import type { Density } from "./lib/density";

type Props = {
  /** Where the block came from, so a picture can be fetched when it is asked for. */
  source: { tool: string; sessionId: string };
  block: ConversationBlock;
  /** How much of a call's machinery is on screen. Collapsed, one grey line per call. */
  density?: Density;
  /** Whether the turn this block belongs to is still in flight. */
  running?: boolean;
  /** Take one of the reader's own messages back from this pane. */
  onRecall?: (block: ConversationBlock) => void;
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
export const BlockView = memo(function BlockView({
  source,
  block,
  density = "collapsed",
  running = false,
  onRecall,
}: Props) {
  // A reader who hides the machinery is reading the conversation, not the work: the thoughts and
  // the calls go entirely, while files and patches stay - those are what the answer is about.
  const showMachinery = density !== "hidden";
  switch (block.kind) {
    case "text":
      return <TextBlock block={block} onRecall={block.role === "user" ? onRecall : undefined} />;
    case "question-answer":
      return <QuestionAnswerBlock text={block.text} />;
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
      return (
        <FileBlock source={source} block={block} labelKey="chat.file" kind="file" />
      );
    case "patch":
      return <RowBlock block={block} labelKey="chat.patch" kind="patch" />;
    default:
      return <UnknownBlock block={block} />;
  }
});

function QuestionAnswerBlock({ text }: { text: string | null }) {
  const t = useT();
  return (
    <div data-chat-question-answer="" className="ml-auto w-fit max-w-[90%] space-y-1 rounded-lg border border-border bg-accent/50 px-3 py-2 text-xs">
      <div className="font-medium text-muted-foreground">{t("chat.questionSubmitted")}</div>
      {text ? <div className="whitespace-pre-wrap break-words">{text}</div> : null}
    </div>
  );
}

/**
 * A run of thoughts and calls, folded into one line.
 *
 * opencode's own transcript folds a turn's machinery the same way (`+ 27 commands, 17 thoughts`),
 * and for the same reason: hiding it entirely leaves an answer that came from nowhere. The line
 * is a button, and it is a button about *this* run only: opening it puts this run's calls back as
 * one grey line each, while the mode button in the pane's corner is the one that speaks for every
 * run at once. A reader who wanted the calls of one turn should not have to give up the folding
 * everywhere to see them.
 */
export function MachinerySummary({
  tools,
  thoughts,
  open,
  onToggle,
  children,
}: {
  tools: { name: string; count: number }[];
  thoughts: number;
  open: boolean;
  onToggle: () => void;
  /** The run's own blocks, drawn only while it is open. */
  children?: React.ReactNode;
}) {
  const t = useT();
  const parts: string[] = [];
  // Four kinds is what fits on one line; the rest are folded into a count rather than clipped
  // mid-word, which would read as a different number of calls.
  for (const tool of tools.slice(0, 4)) {
    parts.push(
      t("chat.machineryTool", {
        count: tool.count,
        name: tool.count === 1 ? tool.name : pluralName(tool.name),
      }),
    );
  }
  if (tools.length > 4) {
    parts.push(t("chat.machineryMore", { count: tools.length - 4 }));
  }
  if (thoughts > 0) {
    parts.push(
      t(
        thoughts === 1
          ? "chat.machineryThoughtOne"
          : "chat.machineryThoughtMany",
        { count: thoughts },
      ),
    );
  }
  if (parts.length === 0) return null;
  return (
    <div data-chat-machinery-run={open ? "open" : "closed"}>
      <button
        type="button"
        data-chat-machinery=""
        aria-expanded={open}
        title={t(open ? "chat.machineryCollapse" : "chat.machineryExpand")}
        onClick={onToggle}
        className="my-0.5 block w-full truncate px-1 text-left font-mono font-semibold text-[12px] text-muted-foreground hover:text-foreground"
      >
        {`${open ? "-" : "+"} ${parts.join(", ")}`}
      </button>
      {open ? <div className="pt-0.5">{children}</div> : null}
    </div>
  );
}

/**
 * A tool name for more than one call: `edit` becomes `edits`, `Bash` becomes `Bashes`.
 *
 * The names are the agents' own (`bash`, `edit`, `read`), so there is no table to consult; the
 * endings English actually pluralises with `es` get one, and a name that already ends in `s` is
 * left alone rather than given a second one.
 */
function pluralName(name: string): string {
  if (/s$/i.test(name)) return name;
  if (/(x|z|ch|sh)$/i.test(name)) return `${name}es`;
  return `${name}s`;
}

/**
 * The mark beside a tool call, by what the tool does rather than which agent named it.
 *
 * Every tool used to share one terminal glyph, so a turn of `read`, `edit` and `skill` calls read
 * as if it had only run shell commands. The name is still in the line; the mark is what makes the
 * kinds tell apart at a glance.
 */
function toolIcon(name: string) {
  const tool = name.toLowerCase();
  if (/skill|magic|spark/.test(tool)) return AiMagicIcon;
  if (/read|cat|open|book/.test(tool)) return BookOpen01Icon;
  if (/edit|write|patch|apply/.test(tool)) return FilePenIcon;
  if (/grep|glob|search|find/.test(tool)) return Search01Icon;
  if (/web|fetch|browser|http/.test(tool)) return GlobeIcon;
  if (/question|ask/.test(tool)) return QuestionIcon;
  if (/task|subagent|agent/.test(tool)) return Wrench01Icon;
  return ComputerTerminal01Icon;
}

/**
 * The body of the conversation: the user's words and the assistant's answer, as markdown.
 *
 * `path` is empty on purpose: a transcript is not a file, so relative images in it have
 * nothing to resolve against. Neither side is labelled - a bubble on the right and prose on the
 * left say who is speaking without a heading over every paragraph.
 */
function TextBlock({ block, onRecall }: { block: ConversationBlock; onRecall?: (block: ConversationBlock) => void }) {
  const t = useT();
  const text = block.text ?? "";
  const [copied, setCopied] = useState(false);

  const copy = () => {
    void copyToClipboard(text).then(
      () => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1500);
      },
      // A clipboard the webview refuses loses the copy, not the text.
      () => undefined,
    );
  };

  // The actions sit outside the bubble, under its right edge: inside it they took a line of the
  // reader's own message, and a message is the thing being read.
  const actions = (
    <div className="mt-0.5 flex justify-end gap-0.5 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
      <button
        type="button"
        data-chat-copy=""
        title={copied ? t("chat.copied") : t("chat.copy")}
        aria-label={copied ? t("chat.copied") : t("chat.copy")}
        onClick={copy}
        className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
      >
        <HugeiconsIcon
          icon={copied ? Tick02Icon : Copy01Icon}
          size={12}
          strokeWidth={1.75}
        />
      </button>
      {onRecall === undefined ? null : (
        <button
          type="button"
          data-chat-recall=""
          title={t("chat.recall")}
          aria-label={t("chat.recall")}
          onClick={() => onRecall(block)}
          className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          <HugeiconsIcon icon={ArrowTurnBackwardIcon} size={12} strokeWidth={1.75} />
        </button>
      )}
    </div>
  );

  if (block.role === "user") {
    return (
      <div data-chat-role="user" className="group pb-3">
        <div className="flex justify-end">
          <div className="max-w-[85%] rounded-2xl bg-accent/50 px-3 py-2">
            <MarkdownRender content={text} path="" />
          </div>
        </div>
        {/* The bubble's own right edge, not the column's centre: the actions belong under the
            message they act on, and a centred row put them in the middle of the pane. */}
        <div className="ml-auto w-fit max-w-[85%] pr-1">{actions}</div>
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
      icon={<HugeiconsIcon icon={AiBrain01Icon} size={12} strokeWidth={1.75} />}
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
      icon={<HugeiconsIcon icon={toolIcon(tool.name)} size={12} strokeWidth={1.75} />}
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
 * A file part: a label and one line naming what it is, and - once clicked - the picture itself.
 *
 * The bytes are fetched when the reader asks for them, not with the page: an attachment is a data
 * URL of unbounded size, and a transcript can hold dozens. A file that is not a picture has
 * nothing to open and stays a line.
 */
function FileBlock({
  source,
  block,
  labelKey,
  kind,
}: {
  source: { tool: string; sessionId: string };
  block: ConversationBlock;
  labelKey: "chat.file";
  kind: "file";
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [image, setImage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // Only a picture is worth offering to open: the label says what the file is.
  const maybeImage = /image\//i.test(block.text ?? "");

  const toggle = () => {
    if (open) {
      setOpen(false);
      return;
    }
    setOpen(true);
    if (image !== null || busy) return;
    setBusy(true);
    setError(null);
    void native
      .conversationImage(source.tool, source.sessionId, block.id)
      .then((url) => {
        setImage(url);
        if (url === null) setError(t("chat.imageMissing"));
      })
      .catch((failure: unknown) => setError(String(failure)))
      .finally(() => setBusy(false));
  };

  return (
    <div data-chat-row={kind} className="pb-1">
      {maybeImage ? (
        <button
          type="button"
          aria-expanded={open}
          onClick={toggle}
          className="flex min-w-0 max-w-full items-center gap-2 rounded-md px-1 py-0.5 text-[11px] text-muted-foreground hover:bg-accent/40"
        >
          <span className="shrink-0">{t(labelKey)}</span>
          <span className="truncate font-mono opacity-70">{block.text}</span>
          <span className="shrink-0 text-[10px] opacity-60">
            {open ? t("chat.imageHide") : t("chat.imageShow")}
          </span>
        </button>
      ) : (
        <div className="flex min-w-0 items-center gap-2 px-1 text-[11px] text-muted-foreground">
          <span className="shrink-0">{t(labelKey)}</span>
          <span className="truncate font-mono opacity-70">{block.text}</span>
        </div>
      )}
      {open ? (
        <div className="mt-1 min-w-0">
          {error !== null ? (
            <p className="text-[10px] text-muted-foreground">{error}</p>
          ) : image === null ? (
            <p className="text-[10px] text-muted-foreground">{t("chat.imageLoading")}</p>
          ) : (
            <img
              src={image}
              alt={block.text ?? ""}
              data-chat-image=""
              className="max-h-96 max-w-full rounded-md border border-border/60 object-contain"
            />
          )}
        </div>
      ) : null}
    </div>
  );
}

/**
 * The record of a file change: a label and one line naming what moved.
 *
 * A patch carries only file names and a hash - never a diff - so there is nothing to open.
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
  icon,
  children,
}: {
  label: string;
  summary: string;
  light: Light;
  defaultOpen?: boolean;
  /** Drawn in place of the label, so a process reads as a mark rather than a word. */
  icon?: React.ReactNode;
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
        title={label}
        onClick={() => setOpen((was) => !was)}
        className="flex w-full min-w-0 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[11px] text-muted-foreground hover:bg-accent/40"
      >
        <StatusLight light={light} />
        {icon === undefined ? (
          <span className="shrink-0">{label}</span>
        ) : (
          <span
            className={cn(
              "shrink-0",
              light === "error" ? "text-destructive" : "opacity-70",
            )}
            role="img"
            aria-label={label}
          >
            {icon}
          </span>
        )}
        {/* A failure says so in red, not just in the light: the line is read at a glance, and a
            shell that exited non-zero is the one thing here worth catching the eye. */}
        <span
          className={cn(
            "min-w-0 flex-1 truncate font-mono opacity-60",
            light === "error" && "text-destructive opacity-100",
          )}
        >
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
