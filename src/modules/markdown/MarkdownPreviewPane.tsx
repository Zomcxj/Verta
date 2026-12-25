import { cn } from "@/lib/utils";
import { useT } from "@/modules/i18n";
import { useCallback, useLayoutEffect, useRef } from "react";
import { MarkdownRender } from "./MarkdownRender";
import { MarkdownViewToggle } from "./MarkdownViewToggle";
import { useMarkdownDocument } from "./useMarkdownDocument";

type Props = {
  path: string;
  visible: boolean;
  onSetView: (mode: "rendered" | "raw") => void;
};

export function MarkdownPreviewPane({ path, visible, onSetView }: Props) {
  const t = useT();
  const status = useMarkdownDocument(path, visible);
  const scrollRef = useRef<HTMLDivElement>(null);
  const scrollTopRef = useRef(0);
  const content = status.kind === "ready" ? status.content : null;

  // A retargeted preview starts at the top, not at the old document's offset.
  // biome-ignore lint/correctness/useExhaustiveDependencies: path is the trigger.
  useLayoutEffect(() => {
    scrollTopRef.current = 0;
    if (scrollRef.current) scrollRef.current.scrollTop = 0;
  }, [path]);

  const onScroll = useCallback(() => {
    scrollTopRef.current = scrollRef.current?.scrollTop ?? 0;
  }, []);

  // New text replaces blocks in place; put the view back where the reader was
  // in case the swap collapsed the document for a frame.
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (el && content !== null && el.scrollTop !== scrollTopRef.current) {
      el.scrollTop = scrollTopRef.current;
    }
  }, [content]);

  return (
    <div
      className={cn(
        // Same as the editor: the pane behind this already paints the theme's
        // colour, and `bg-background` here would cover its glass tint.
        "relative flex h-full w-full flex-col overflow-hidden",
        // Hidden, not just inert: a pane left visible keeps painting its view
        // toggle over whatever is actually on screen.
        !visible && "invisible pointer-events-none",
      )}
      aria-hidden={!visible}
    >
      <MarkdownViewToggle mode="rendered" onChange={onSetView} />
      {/* The document's own scrollbar: what is below the fold should be visible from the bar, not
          only from trying to scroll (see `.verta-doc-scroll`). */}
      <div
        ref={scrollRef}
        onScroll={onScroll}
        className="verta-doc-scroll flex-1 overflow-auto"
      >
        <div className="markdown-doc px-8 py-6">
          {status.kind === "loading" && (
            <p className="text-[12px] text-muted-foreground">
              {t("markdown.loading")}
            </p>
          )}
          {status.kind === "error" && (
            <p className="text-[12px] text-destructive">
              {t("markdown.readFailed", { error: status.message })}
            </p>
          )}
          {status.kind === "binary" && (
            <p className="text-[12px] text-muted-foreground">
              {t("markdown.binary")}
            </p>
          )}
          {status.kind === "toolarge" && (
            <p className="text-[12px] text-muted-foreground">
              {t("markdown.tooLarge", {
                size: status.size,
                limit: status.limit,
              })}
            </p>
          )}
          {content !== null && <MarkdownRender content={content} path={path} />}
        </div>
      </div>
    </div>
  );
}
