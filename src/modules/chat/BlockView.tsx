import { cn } from "@/lib/utils";
import type { ConversationBlock } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { MarkdownRender } from "@/modules/markdown/MarkdownRender";
import { useState } from "react";
import { chatBlockSummary, clampForDisplay, prettyJson } from "./lib/blocks";

type Props = {
  block: ConversationBlock;
};

/**
 * One piece of a transcript, drawn by what it is rather than by which store it came from.
 *
 * Everything a tool carried - its arguments and its answer - starts collapsed: a tool part can
 * hold a whole file, and a pane that opens with it all in the document is unreadable and slow.
 * What is always on screen is the one line that says which call it was.
 */
export function BlockView({ block }: Props) {
  switch (block.kind) {
    case "text":
      return <TextBlock block={block} />;
    case "reasoning":
      return <ReasoningBlock block={block} />;
    case "tool":
      return <ToolCallBlock block={block} />;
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
 * nothing to resolve against.
 */
function TextBlock({ block }: { block: ConversationBlock }) {
  const t = useT();
  const role =
    block.role === "user" ? t("chat.roleUser") : t("chat.roleAssistant");
  return (
    <div
      data-chat-role={block.role}
      className={cn(
        "flex flex-col gap-1",
        block.role === "user" && "rounded-md bg-accent/40 px-3 py-2",
      )}
    >
      <span className="text-[10px] font-medium text-muted-foreground">
        {role}
      </span>
      <MarkdownRender content={block.text ?? ""} path="" />
    </div>
  );
}

/** What the agent was thinking: a preview line, and the whole thought on request. */
function ReasoningBlock({ block }: { block: ConversationBlock }) {
  const t = useT();
  return (
    <Disclosure label={t("chat.reasoning")} summary={chatBlockSummary(block)}>
      <pre className="whitespace-pre-wrap break-words text-[11px] text-muted-foreground">
        {block.text}
      </pre>
    </Disclosure>
  );
}

/**
 * A tool call: which tool, whether it finished, and - only once opened - what it was given
 * and what it answered.
 */
function ToolCallBlock({ block }: { block: ConversationBlock }) {
  const t = useT();
  const tool = block.tool;
  if (!tool) return null;
  const input = clampForDisplay(prettyJson(tool.input) ?? "");
  const output = clampForDisplay(tool.output ?? "");
  return (
    <Disclosure
      label={t("chat.tool")}
      summary={chatBlockSummary(block)}
      tone={tool.status === "error" ? "error" : "plain"}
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
      className="flex min-w-0 items-center gap-2 rounded-md border border-border/50 px-2 py-1 text-[11px]"
    >
      <span className="shrink-0 text-muted-foreground">{t(labelKey)}</span>
      <span className="truncate">{block.text}</span>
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
    <Disclosure label={t("chat.unknownPart")} summary={chatBlockSummary(block)}>
      <pre className="whitespace-pre-wrap break-words text-[11px] text-muted-foreground">
        {block.raw}
      </pre>
    </Disclosure>
  );
}

/** A collapsed block: one line that names it, and its body only when asked for. */
function Disclosure({
  label,
  summary,
  tone = "plain",
  children,
}: {
  label: string;
  summary: string;
  tone?: "plain" | "error";
  children: React.ReactNode;
}) {
  const [open, setOpen] = useState(false);
  return (
    <div
      data-chat-disclosure=""
      className={cn(
        "min-w-0 rounded-md border bg-card/40",
        tone === "error" ? "border-destructive/50" : "border-border/50",
      )}
    >
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((was) => !was)}
        className="flex w-full min-w-0 items-center gap-2 px-2 py-1 text-left text-[11px] hover:bg-accent/40"
      >
        <span className="shrink-0 text-muted-foreground">{label}</span>
        <span className="min-w-0 flex-1 truncate font-mono">{summary}</span>
      </button>
      {open ? (
        <div className="min-w-0 border-t border-border/50 px-2 py-1.5">
          {children}
        </div>
      ) : null}
    </div>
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
