"use client";

import { useT } from "@/modules/i18n";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { copyToClipboard } from "@/lib/clipboard";
import {
  ArrowRight01Icon,
  CheckmarkCircle01Icon,
  CopyIcon,
  TerminalIcon,
} from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import {
  createContext,
  memo,
  useContext,
  useEffect,
  useRef,
  useState,
} from "react";
import {
  type HighlightedNode,
  highlight,
  isHighlightable,
} from "./chat-code-lezer";
import { Shimmer } from "./shimmer";
import { MermaidDiagram, ZoomControls } from "./mermaid-diagram";

// True while the parent message is still streaming from the model. We hide
// fenced-code contents during this phase: parsing partial code is wasted
// work and a flashing skeleton is calmer UI than text that grows char-by-char.
const StreamingCtx = createContext(false);

/**
 * Runs a fenced command in whatever terminal the app considers active. Passed in
 * rather than imported so this renderer stays usable outside the chat surface
 * (the markdown preview uses it too) without reaching into chat state.
 */
const RunCommandCtx = createContext<((command: string) => boolean) | null>(
  null,
);
export const RunCommandProvider = RunCommandCtx.Provider;

const POSIX_SHELL = new Set([
  "bash",
  "sh",
  "zsh",
  "shell",
  "console",
  "shellscript",
]);
const WINDOWS_SHELL = new Set([
  "powershell",
  "pwsh",
  "ps1",
  "ps",
  "cmd",
  "bat",
  "batch",
]);
const SHELL_LANGS = new Set([...POSIX_SHELL, ...WINDOWS_SHELL]);

function shellPrompt(lang: string): string {
  if (WINDOWS_SHELL.has(lang))
    return lang === "cmd" || lang === "bat" || lang === "batch" ? ">" : "PS>";
  return "$";
}

function normalizeLangLabel(raw: string): string {
  const lower = raw.toLowerCase();
  if (POSIX_SHELL.has(lower)) return "bash";
  if (lower === "pwsh" || lower === "ps1" || lower === "ps")
    return "powershell";
  if (lower === "bat" || lower === "batch") return "cmd";
  return lower || "text";
}

export type ChatCodeBlockProps = {
  code: string;
  lang: string | null;
};

export function ChatCodeBlock({ code, lang }: ChatCodeBlockProps) {
  const streaming = useContext(StreamingCtx);
  const label = normalizeLangLabel(lang ?? "");

  if (streaming) {
    return <GeneratingPlaceholder label={label} />;
  }

  // A ```mermaid fence is a diagram, drawn in the space the code block would have taken. Its source
  // stays reachable through the block's own copy button, and a fence that does not parse falls back
  // to the source inside the same frame (see `MermaidDiagram`) rather than to nothing at all.
  if (label === "mermaid") {
    return <MermaidBlock code={code} />;
  }

  if (SHELL_LANGS.has(label)) {
    return <CommandCard code={code} lang={label} />;
  }

  return <FinalizedCodeBlock code={code} lang={label} />;
}

/**
 * A ```mermaid fence: the diagram, with its own magnification.
 *
 * The zoom lives here rather than in `ChatCodeBlock` because it belongs to this drawing: a message
 * with two diagrams can be zoomed in one of them, and a re-render of the message must not take the
 * magnification away.
 */
function MermaidBlock({ code }: { code: string }) {
  const [zoom, setZoom] = useState(1);
  return (
    <BlockChrome
      label="mermaid"
      code={code}
      actions={<ZoomControls zoom={zoom} onChange={setZoom} />}
    >
      <MermaidDiagram
        code={code}
        zoom={zoom}
        onZoomChange={setZoom}
        className="p-3"
      />
    </BlockChrome>
  );
}

function GeneratingPlaceholder({ label }: { label: string }) {
  const t = useT();
  return (
    <div className="not-prose my-2 flex items-center gap-2 rounded-lg border border-border/50 bg-muted/30 px-3 py-2 text-[11px] text-muted-foreground">
      <span className="inline-block size-1.5 animate-pulse rounded-full bg-muted-foreground/60" />
      <Shimmer duration={1.2}>
        {label === "text"
          ? t("chat.generatingCode")
          : t("chat.generatingLang", { lang: label })}
      </Shimmer>
    </div>
  );
}

function BlockChrome({
  label,
  code,
  children,
  actions,
}: {
  label: string;
  code: string;
  children: React.ReactNode;
  /** Controls that belong to what the block drew - the diagram's zoom, for one. */
  actions?: React.ReactNode;
}) {
  return (
    <div className="not-prose my-2 overflow-hidden rounded-lg border border-border/50 bg-muted/30">
      <div className="flex items-center justify-between gap-2 border-b border-border/40 bg-muted/20 px-3 py-1">
        <span className="font-mono text-[10px] uppercase tracking-wide text-muted-foreground">
          {label}
        </span>
        <span className="flex items-center gap-1.5">
          {actions}
          <CopyButton text={code} />
        </span>
      </div>
      {/* A block can be a whole tree dump; past a screenful it scrolls rather than pushing the
          rest of the answer off the page. */}
      <div className="max-h-[24rem] overflow-auto">{children}</div>
    </div>
  );
}

function FinalizedCodeBlock({ code, lang }: { code: string; lang: string }) {
  // A fence with no language is usually a diagram or a report drawn in ASCII. The header bar and
  // the second border around it only add noise to the border it already draws itself, so it is
  // shown as a quiet panel with the copy button on hover.
  if (lang === "text") {
    return <PlainCodeBlock code={code} />;
  }
  if (!isHighlightable(lang)) {
    return (
      <BlockChrome label={lang} code={code}>
        <pre className="m-0 px-3 py-2.5 font-mono text-[11.5px] leading-relaxed text-foreground">
          {code}
        </pre>
      </BlockChrome>
    );
  }
  return (
    <BlockChrome label={lang} code={code}>
      <HighlightedPre code={code} lang={lang} />
    </BlockChrome>
  );
}

/** A plain fence: the content, a faint panel, and the copy button only while it is hovered. */
function PlainCodeBlock({ code }: { code: string }) {
  return (
    <div className="not-prose group relative my-2 overflow-hidden rounded-md bg-muted/25">
      <div className="absolute right-1.5 top-1.5 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
        <CopyButton text={code} />
      </div>
      <pre className="m-0 max-h-[24rem] overflow-auto px-3 py-2 font-mono text-[11.5px] leading-relaxed text-foreground">
        {code}
      </pre>
    </div>
  );
}

const HighlightedPre = memo(function HighlightedPre({
  code,
  lang,
}: {
  code: string;
  lang: string;
}) {
  const [nodes, setNodes] = useState<HighlightedNode[] | null>(null);
  const cancelRef = useRef(false);

  useEffect(() => {
    cancelRef.current = false;
    let cancelled = false;
    highlight(code, lang)
      .then((result) => {
        if (cancelled || cancelRef.current) return;
        setNodes(result);
      })
      .catch(() => {
        if (cancelled) return;
        setNodes(null);
      });
    return () => {
      cancelled = true;
      cancelRef.current = true;
    };
  }, [code, lang]);

  if (!nodes) {
    return (
      <pre className="m-0 px-3 py-2.5 font-mono text-[11.5px] leading-relaxed text-foreground">
        {code}
      </pre>
    );
  }

  return (
    <pre className="m-0 px-3 py-2.5 font-mono text-[11.5px] leading-relaxed text-foreground">
      {nodes.map((node, i) =>
        node.kind === "break" ? (
          // eslint-disable-next-line react/no-array-index-key
          // biome-ignore lint/suspicious/noArrayIndexKey: highlighted break markers carry no id of their own and are never reordered
          <span key={i}>{"\n"}</span>
        ) : (
          // eslint-disable-next-line react/no-array-index-key
          // biome-ignore lint/suspicious/noArrayIndexKey: highlighted text spans have no id of their own and the list is never reordered
          <span key={i} className={node.cls || undefined}>
            {node.value}
          </span>
        ),
      )}
    </pre>
  );
});

function CommandCard({ code, lang }: { code: string; lang: string }) {
  const isMultiline = code.includes("\n");
  const prompt = shellPrompt(lang);
  return (
    <div className="not-prose my-2 overflow-hidden rounded-lg border border-border/50 bg-muted/40">
      <div className="flex items-center justify-between gap-2 px-3 py-1.5">
        <span className="font-mono text-[10px] uppercase tracking-wide text-muted-foreground">
          {normalizeLangLabel(lang)}
        </span>
        <div className="flex items-center gap-1">
          <RunInTerminalButton command={code} />
          <CopyButton text={code} />
        </div>
      </div>
      <div className="border-t border-border/40 bg-background/40">
        <pre
          className={cn(
            "m-0 overflow-x-auto px-3 py-2 font-mono text-[12px] leading-relaxed text-foreground",
            isMultiline ? "whitespace-pre" : "whitespace-pre-wrap",
          )}
        >
          {code.split("\n").map((line, i) => (
            // eslint-disable-next-line react/no-array-index-key
            // biome-ignore lint/suspicious/noArrayIndexKey: the lines are a static render with no id and no reordering
            <span key={i} className="flex">
              <span className="mr-2 select-none text-muted-foreground/70">
                {prompt}
              </span>
              <span>{line}</span>
            </span>
          ))}
        </pre>
      </div>
    </div>
  );
}

function RunInTerminalButton({ command }: { command: string }) {
  const t = useT();
  const [sent, setSent] = useState(false);
  const tRef = useRef<number>(0);
  const runCommand = useContext(RunCommandCtx);
  useEffect(() => () => window.clearTimeout(tRef.current), []);
  // Without a handler there is no active terminal to send to, so the button
  // would lie about having done something.
  if (!runCommand) return null;
  const onRun = () => {
    const ok = runCommand(command);
    if (!ok) return;
    setSent(true);
    tRef.current = window.setTimeout(() => setSent(false), 1500);
  };
  return (
    <Button
      type="button"
      size="sm"
      variant="ghost"
      onClick={onRun}
      className="h-5 gap-1 px-1.5 text-[10px] font-medium text-muted-foreground hover:text-foreground"
      aria-label={t("term.runInTerminal")}
      title={t("term.runInTerminal")}
    >
      <HugeiconsIcon
        icon={sent ? TerminalIcon : ArrowRight01Icon}
        size={11}
        strokeWidth={1.75}
      />
      <span>{sent ? t("chat.sent") : t("chat.run")}</span>
    </Button>
  );
}

function CopyButton({ text }: { text: string }) {
  const t = useT();
  const [copied, setCopied] = useState(false);
  const tRef = useRef<number>(0);

  useEffect(() => () => window.clearTimeout(tRef.current), []);

  const onCopy = async () => {
    try {
      await copyToClipboard(text);
      setCopied(true);
      tRef.current = window.setTimeout(() => setCopied(false), 1500);
    } catch {
      /* swallow */
    }
  };

  return (
    <Button
      type="button"
      size="icon"
      variant="ghost"
      onClick={onCopy}
      className="size-5 shrink-0 text-muted-foreground hover:text-foreground"
      aria-label={t("common.copyCode")}
    >
      <HugeiconsIcon
        icon={copied ? CheckmarkCircle01Icon : CopyIcon}
        size={11}
        strokeWidth={1.75}
      />
    </Button>
  );
}
