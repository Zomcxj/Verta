import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { cn } from "@/lib/utils";
import { useT } from "@/modules/i18n";
import type { TranscriptQuestion } from "./lib/density";
import {
  RAIL_FADE_PX,
  RAIL_MAX_HEIGHT_PX,
  RAIL_PITCH_PX,
  dotScale,
} from "./lib/questionRail";

/** Up to five question dots at rest, with a floating directory on hover or focus. */
export const QuestionRail = memo(function QuestionRail({
  questions,
  activeLine,
  onJump,
  initialExpanded = false,
}: {
  questions: readonly TranscriptQuestion[];
  /** Index in `questions` the viewport is at, or -1 when nothing is loaded yet. */
  activeLine: number;
  onJump: (question: TranscriptQuestion) => void;
  /** Test-only initial state so SSR checks can verify the expanded directory markup. */
  initialExpanded?: boolean;
}) {
  const t = useT();
  const containerRef = useRef<HTMLElement | null>(null);
  const railScroller = useRef<HTMLDivElement | null>(null);
  const positionedRail = useRef<HTMLDivElement | null>(null);
  const tocScroller = useRef<HTMLDivElement | null>(null);
  const pointerInside = useRef(false);
  const suppressReopen = useRef(false);
  const [expanded, setExpanded] = useState(initialExpanded);
  const [hoveredLine, setHoveredLine] = useState<number | null>(null);
  const [fades, setFades] = useState({ top: false, bottom: false });

  /** Whether each end of the collapsed rail can still scroll. */
  const readFades = useCallback(() => {
    const el = railScroller.current;
    if (el === null) return;
    const top = el.scrollTop > 1;
    const bottom = el.scrollTop < el.scrollHeight - el.clientHeight - 1;
    setFades((current) =>
      current.top === top && current.bottom === bottom ? current : { top, bottom },
    );
  }, []);

  useEffect(() => {
    if (expanded || questions.length === 0) return;
    readFades();
  }, [expanded, readFades, questions.length]);

  // Place the active dot before painting a newly mounted rail.
  useLayoutEffect(() => {
    const el = railScroller.current;
    if (expanded || el === null || activeLine < 0 || activeLine >= questions.length) return;
    const firstPaint = positionedRail.current !== el;
    if (!firstPaint && pointerInside.current) return;
    const dot = el.querySelector<HTMLElement>("[data-chat-question-active]");
    if (dot === null) return;
    positionedRail.current = el;
    const railBox = el.getBoundingClientRect();
    const dotBox = dot.getBoundingClientRect();
    const center = dotBox.top + dotBox.height / 2 - railBox.top;
    if (center >= RAIL_FADE_PX && center <= railBox.height - RAIL_FADE_PX) return;
    const target = el.scrollTop + center - railBox.height / 2;
    const max = Math.max(0, el.scrollHeight - el.clientHeight);
    const smooth = !firstPaint && !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    el.scrollTo({ top: Math.max(0, Math.min(max, target)), behavior: smooth ? "smooth" : "auto" });
  }, [activeLine, expanded, questions.length]);

  // Center the active item once when the floating directory opens.
  useEffect(() => {
    if (!expanded) return;
    const list = tocScroller.current;
    if (list === null) return;
    const activeItem = list.querySelector<HTMLElement>("[data-chat-question-active]");
    activeItem?.scrollIntoView?.({ block: "center" });
  }, [expanded]);

  const peakLine = hoveredLine ?? activeLine;
  const displayLine = hoveredLine ?? (activeLine >= 0 ? activeLine : 0);
  const mask =
    fades.top && fades.bottom
      ? `linear-gradient(to bottom, transparent 0, black ${RAIL_FADE_PX}px, black calc(100% - ${RAIL_FADE_PX}px), transparent 100%)`
      : fades.top
        ? `linear-gradient(to bottom, transparent 0, black ${RAIL_FADE_PX}px)`
        : fades.bottom
          ? `linear-gradient(to bottom, black 0, black calc(100% - ${RAIL_FADE_PX}px), transparent 100%)`
          : undefined;

  const collapse = useCallback((suppress: boolean) => {
    if (suppress) suppressReopen.current = true;
    setExpanded(false);
    setHoveredLine(null);
  }, []);

  useEffect(() => {
    if (!expanded) return;
    const outside = (event: PointerEvent) => {
      const el = document.elementFromPoint(event.clientX, event.clientY);
      if (el !== null && containerRef.current?.contains(el)) return;
      collapse(false);
    };
    const hide = () => collapse(false);
    document.addEventListener("pointermove", outside);
    document.addEventListener("pointerleave", hide);
    window.addEventListener("blur", hide);
    return () => {
      document.removeEventListener("pointermove", outside);
      document.removeEventListener("pointerleave", hide);
      window.removeEventListener("blur", hide);
    };
  }, [expanded, collapse]);

  const selectQuestion = (
    question: TranscriptQuestion,
    button: HTMLButtonElement,
  ) => {
    button.blur();
    collapse(true);
    onJump(question);
  };

  return (
    <nav
      ref={containerRef}
      aria-label={t("chat.rail.title")}
      data-chat-question-rail={expanded ? "expanded" : "collapsed"}
      onPointerEnter={() => {
        pointerInside.current = true;
        if (!suppressReopen.current) setExpanded(true);
      }}
      onPointerLeave={() => {
        pointerInside.current = false;
        suppressReopen.current = false;
        collapse(false);
      }}
      onFocusCapture={() => {
        if (!suppressReopen.current) setExpanded(true);
      }}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
          collapse(false);
        }
      }}
      onKeyDown={(event) => {
        if (event.key !== "Escape") return;
        event.stopPropagation();
        if (containerRef.current?.contains(document.activeElement)) {
          (document.activeElement as HTMLElement).blur();
        }
        collapse(true);
      }}
      className="absolute top-1/2 left-1.5 z-20 max-h-[calc(100%-16px)] max-w-[calc(100%-16px)] -translate-y-1/2"
    >
      {expanded ? (
        <div
          data-chat-question-toc=""
          className="verta-float verta-float-mask flex max-h-[min(320px,calc(100vh-120px))] w-64 max-w-full flex-col rounded-xl border border-border/70 bg-popover p-1.5 text-popover-foreground shadow-lg"
        >
          <div className="mb-1 flex shrink-0 items-center justify-between gap-2 border-b border-border/50 px-2 py-1 text-[10.5px] text-muted-foreground">
            <span className="font-medium text-foreground/85">
              {t("chat.rail.title")}
            </span>
            <span data-chat-question-counter="" className="tabular-nums">
              {activeLine < 0 && hoveredLine === null
                ? t("chat.rail.totalOnly", { total: questions.length })
                : t("chat.rail.count", {
                    current: displayLine + 1,
                    total: questions.length,
                  })}
            </span>
          </div>
          <div
            ref={tocScroller}
            className="verta-doc-scroll min-h-0 flex-1 space-y-0.5 overflow-y-auto overscroll-contain pr-0.5"
          >
            {questions.map((question, line) => {
              const active = line === activeLine;
              const emphasized = line === peakLine;
              return (
                <button
                  key={question.key}
                  type="button"
                  data-chat-question=""
                  data-chat-question-active={active ? "" : undefined}
                  aria-current={active ? "true" : undefined}
                  title={question.text}
                  onPointerEnter={() => setHoveredLine(line)}
                  onFocus={() => setHoveredLine(line)}
                  onClick={(event) => selectQuestion(question, event.currentTarget)}
                  className={cn(
                    "group flex w-full items-start gap-1.5 rounded-lg px-1.5 py-1.5 text-left transition-colors duration-[var(--dur-fast)]",
                    active
                      ? "bg-accent/75 text-foreground"
                      : "text-muted-foreground hover:bg-accent/45 hover:text-foreground",
                  )}
                >
                  <span
                    aria-hidden="true"
                    className="mt-1 flex w-3.5 shrink-0 justify-center"
                  >
                    <span
                      style={{
                        transform: `scale(${dotScale(Math.abs(line - peakLine))})`,
                      }}
                      className={cn(
                        "size-2 rounded-full transition-[transform,background-color] duration-150 ease-out motion-reduce:transition-none",
                        emphasized
                          ? "bg-primary"
                          : "bg-foreground/45 group-hover:bg-foreground/70",
                      )}
                    />
                  </span>
                  <span className="mt-px w-5 shrink-0 text-right font-mono text-[10px] tabular-nums text-muted-foreground">
                    {line + 1}
                  </span>
                  <span
                    className={cn(
                      "min-w-0 flex-1 line-clamp-2 text-[11.5px] leading-snug",
                      active && "font-medium",
                    )}
                  >
                    {question.text}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      ) : (
        <div
          ref={railScroller}
          data-chat-questions=""
          style={{
            maskImage: mask,
            maxHeight: RAIL_MAX_HEIGHT_PX,
          }}
          onScroll={readFades}
          onWheel={(event) => {
            const el = event.currentTarget;
            if (el.scrollHeight <= el.clientHeight) return;
            el.scrollTop += event.deltaY;
          }}
          className="no-scrollbar relative w-5 overflow-y-auto overscroll-contain"
        >
          {questions.map((question, line) => {
            const active = line === activeLine;
            const emphasized = line === peakLine;
            const focusStop = line === (activeLine >= 0 ? activeLine : 0);
            return (
              <button
                key={question.key}
                type="button"
                tabIndex={focusStop ? 0 : -1}
                data-chat-question=""
                data-chat-question-active={active ? "" : undefined}
                title={question.text}
                aria-label={question.text}
                aria-current={active ? "true" : undefined}
                onClick={(event) => selectQuestion(question, event.currentTarget)}
                style={{ height: RAIL_PITCH_PX }}
                className="group grid w-full cursor-pointer place-items-center"
              >
                <span
                  aria-hidden="true"
                  style={{
                    transform: `scale(${dotScale(Math.abs(line - peakLine))})`,
                  }}
                  className={cn(
                    "size-2 rounded-full transition-[transform,background-color] duration-150 ease-out motion-reduce:transition-none",
                    emphasized
                      ? "bg-primary"
                      : "bg-foreground/45 group-hover:bg-foreground/70",
                  )}
                />
              </button>
            );
          })}
        </div>
      )}
    </nav>
  );
});
