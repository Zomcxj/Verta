import { useVirtualizer } from "@tanstack/react-virtual";
import { native, type ConversationBlock } from "@/lib/native";
import { useT } from "@/modules/i18n";
import type { ChatTab } from "@/modules/tabs";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { BlockView } from "./BlockView";
import { Composer } from "./Composer";
import { mergeOlder, shouldStickToBottom } from "./lib/paging";

/** How many messages one read brings back. A message expands fully, so the blocks can outnumber it. */
const PAGE = 60;
/** How close to the top counts as asking for the page above. */
const LOAD_MORE_PX = 64;
/** A first guess per block, replaced by the real height as soon as it is drawn. */
const ESTIMATED_BLOCK_PX = 96;
const OVERSCAN = 6;

type Props = {
  tab: ChatTab;
  /** False when another tab is on screen; the pane stays mounted so its place survives. */
  visible: boolean;
};

/**
 * One stored session as a transcript, newest at the bottom.
 *
 * Three rules hold this together, and each one is here because breaking it is what a chat pane
 * does wrong:
 *
 * - **Only one page at a time.** A real session holds thousands of parts; the pane reads the
 *   newest page and asks for the one above when the reader scrolls to the top.
 * - **The reader's place is theirs.** A page put in front of them must not move what they are
 *   reading, and new content must not scroll them away from it.
 * - **The newest line is the home position.** Opening a session lands at the bottom, and so
 *   does anything arriving while the reader is already there.
 */
export function ChatPane({ tab, visible }: Props) {
  const t = useT();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [blocks, setBlocks] = useState<ConversationBlock[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reading, setReading] = useState(true);
  /** One read at a time: a scroll gesture is one request, not one per frame. */
  const inFlight = useRef(false);
  /** Whether the reader was at the bottom before the last update. */
  const stick = useRef(true);
  /** The block the reader was looking at, and how far into it they were. */
  const anchor = useRef<{ id: string; within: number } | null>(null);
  /** Whether the first page has been put at the bottom yet. */
  const landed = useRef(false);

  const virtualizer = useVirtualizer({
    count: blocks.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ESTIMATED_BLOCK_PX,
    overscan: OVERSCAN,
    getItemKey: (index) => blocks[index]?.id ?? index,
  });

  // The first page. Deferred until the pane is shown: a chat tab restored at launch is not
  // worth a query on a store nobody has asked to see yet.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    inFlight.current = true;
    setReading(true);
    native
      .agentConversation(tab.tool, tab.sessionId, null, PAGE)
      .then((page) => {
        if (cancelled) return;
        setBlocks(page.blocks);
        setHasMore(page.hasMore);
        setNextCursor(page.nextCursor);
        setError(null);
      })
      .catch((failure: unknown) => {
        if (cancelled) return;
        setError(String(failure));
      })
      .finally(() => {
        if (cancelled) return;
        inFlight.current = false;
        setReading(false);
      });
    return () => {
      cancelled = true;
      inFlight.current = false;
    };
  }, [visible, tab.tool, tab.sessionId]);

  const loadOlder = useCallback(() => {
    if (inFlight.current || !hasMore || nextCursor === null) return;
    const el = scrollRef.current;
    const first = virtualizer.getVirtualItems()[0];
    anchor.current =
      el && first
        ? {
            id: blocks[first.index]?.id ?? "",
            within: Math.max(0, el.scrollTop - first.start),
          }
        : null;
    inFlight.current = true;
    void native
      .agentConversation(tab.tool, tab.sessionId, nextCursor, PAGE)
      .then((page) => {
        setBlocks((current) => mergeOlder(current, page.blocks));
        setHasMore(page.hasMore);
        setNextCursor(page.nextCursor);
      })
      .catch(() => {
        // A page that could not be read leaves what is on screen alone; the reader is still
        // where they were, and scrolling up asks again.
        anchor.current = null;
      })
      .finally(() => {
        inFlight.current = false;
      });
  }, [blocks, hasMore, nextCursor, tab.tool, tab.sessionId, virtualizer]);

  const onScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    stick.current = shouldStickToBottom(
      el.scrollTop,
      el.scrollHeight,
      el.clientHeight,
    );
    if (el.scrollTop < LOAD_MORE_PX) loadOlder();
  }, [loadOlder]);

  useLayoutEffect(() => {
    if (blocks.length === 0) return;
    const last = blocks.length - 1;
    if (!landed.current) {
      landed.current = true;
      virtualizer.scrollToIndex(last, { align: "end" });
      // Heights are estimates until the blocks are drawn, so the first landing is repeated
      // once they are: opening a session must show its newest line, not an estimate of it.
      const el = scrollRef.current;
      if (el) {
        requestAnimationFrame(() => {
          el.scrollTop = el.scrollHeight;
        });
      }
      return;
    }
    const held = anchor.current;
    if (held) {
      anchor.current = null;
      const index = blocks.findIndex((block) => block.id === held.id);
      if (index >= 0) {
        const offset = virtualizer.getOffsetForIndex(index, "start");
        if (offset) {
          virtualizer.scrollToOffset(Math.max(0, offset[0] + held.within), {
            align: "start",
          });
        }
        return;
      }
    }
    if (stick.current) virtualizer.scrollToIndex(last, { align: "end" });
  }, [blocks, virtualizer]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="shrink-0 truncate border-b border-border/60 px-3 py-1.5 text-xs text-muted-foreground">
        {tab.title}
      </div>
      <div
        ref={scrollRef}
        onScroll={onScroll}
        data-chat-transcript=""
        className="min-h-0 flex-1 overflow-y-auto px-3 py-2"
      >
        {error ? (
          <p className="text-xs text-destructive">
            {t("chat.loadFailed", { error })}
          </p>
        ) : blocks.length === 0 ? (
          <p className="text-xs text-muted-foreground">
            {reading ? t("chat.opening") : t("chat.empty")}
          </p>
        ) : (
          <div
            className="relative w-full"
            style={{ height: virtualizer.getTotalSize() }}
          >
            {virtualizer.getVirtualItems().map((item) => {
              const block = blocks[item.index];
              if (!block) return null;
              return (
                <div
                  key={item.key}
                  data-index={item.index}
                  ref={virtualizer.measureElement}
                  className="absolute inset-x-0 top-0 pb-2"
                  style={{ transform: `translateY(${item.start}px)` }}
                >
                  <BlockView block={block} />
                </div>
              );
            })}
          </div>
        )}
      </div>
      <Composer tool={tab.tool} sessionId={tab.sessionId} />
    </div>
  );
}
