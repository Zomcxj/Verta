import { useVirtualizer } from "@tanstack/react-virtual";
import { listen } from "@tauri-apps/api/event";
import { type Attachment, native } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { runningSessionIds } from "@/modules/launcher/lib/sessions";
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
import { PermissionCards } from "./PermissionCards";
import { SessionSettings } from "./SessionSettings";
import { applyClaudeLine, applyEvent, emptyLive, type LiveState } from "./lib/live";
import { useChatActivityStore } from "./lib/activity";
import { loadDensity, nextDensity, saveDensity, type Density } from "./lib/density";
import { optimisticUser } from "./lib/optimistic";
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
 * Four rules hold this together, and each one is here because breaking it is what a chat pane
 * does wrong:
 *
 * - **Only one page at a time.** A real session holds thousands of messages; the pane reads the
 *   newest page and asks for the one above when the reader scrolls to the top.
 * - **The reader's place is theirs.** A page put in front of them must not move what they are
 *   reading, and new content must not scroll them away from it.
 * - **The newest line is the home position.** Opening a session lands at the bottom, and so
 *   does anything arriving while the reader is already there.
 * - **The store is the truth.** A turn in flight is drawn from the service's events, and the
 *   moment it ends the newest page is read again, so what is on screen is what was written.
 */
export function ChatPane({ tab, visible }: Props) {
  const t = useT();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [live, setLive] = useState<LiveState>(() => emptyLive([]));
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reading, setReading] = useState(true);
  /** What claude_state said on open: whether it is installed, and whether someone else has it. */
  const [claude, setClaude] = useState<{
    installed: boolean;
    busy: boolean;
  } | null>(null);
  /** A stop the reader asked for. The transcript has no such marker, so this screen owns it. */
  const [stopped, setStopped] = useState(false);
  /** Whether thoughts and tool calls are one grey line, gone, or opened. */
  const [density, setDensity] = useState<Density>(loadDensity);
  /**
   * Tell the tab strip whether this session is working.
   *
   * A chat tab has no pty, so the activity store the strip reads for terminals has nothing to say
   * about it; without this a chat tab never shows the marker that a terminal tab for the same agent
   * does.
   */
  const setRunning = useChatActivityStore((state) => state.setRunning);
  const forgetRunning = useChatActivityStore((state) => state.forget);
  useEffect(() => {
    setRunning(tab.sessionId, live.running);
  }, [live.running, setRunning, tab.sessionId]);
  // A closed pane has no state to report: leaving its entry behind would keep a marker on a tab
  // that no longer exists, and the map would grow with every session ever opened.
  useEffect(() => () => forgetRunning(tab.sessionId), [forgetRunning, tab.sessionId]);

  /** One read at a time: a scroll gesture is one request, not one per frame. */
  const inFlight = useRef(false);
  /** Whether the reader was at the bottom before the last update. */
  const stick = useRef(true);
  /** The block the reader was looking at, and how far into it they were. */
  const anchor = useRef<{ id: string; within: number } | null>(null);
  /** Whether the first page has been put at the bottom yet. */
  const landed = useRef(false);
  /** The turn that was running a moment ago, so its end is what asks for the store again. */
  const wasRunning = useRef(false);
  const wasVisible = useRef(visible);
  const blocks = live.blocks;

  const virtualizer = useVirtualizer({
    count: blocks.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ESTIMATED_BLOCK_PX,
    overscan: OVERSCAN,
    getItemKey: (index) => blocks[index]?.id ?? index,
  });

  /**
   * Read the newest page again and put it on screen.
   *
   * Only while the reader is at the bottom: a turn ending is not a reason to throw away the
   * pages they scrolled up to read. When they come back down, the tail settles anyway.
   */
  const resync = useCallback(() => {
    if (!stick.current) return;
    void native
      .agentConversation(tab.tool, tab.sessionId, null, PAGE)
      .then((page) => {
        setLive((current) => ({ ...current, blocks: page.blocks }));
        setHasMore(page.hasMore);
        setNextCursor(page.nextCursor);
      })
      .catch(() => {
        // A failed re-read leaves what is on screen alone; the next turn or a scroll retries.
      });
  }, [tab.tool, tab.sessionId]);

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
        setLive((current) => ({ ...current, blocks: page.blocks }));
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

  /**
   * Whether this session is already working, asked once when the pane opens.
   *
   * Events alone cannot answer it: a session opened mid-turn never sends the `started` event this
   * pane would have seen, and a stop button that is missing while the agent works is the one
   * control the reader needs.
   */
  useEffect(() => {
    if (tab.tool !== "opencode") return;
    let cancelled = false;
    void runningSessionIds(null).then((running) => {
      if (cancelled || running === null) return;
      if (!(running.opencode ?? []).includes(tab.sessionId)) return;
      setLive((current) => (current.running ? current : { ...current, running: true }));
    });
    return () => {
      cancelled = true;
    };
  }, [tab.tool, tab.sessionId]);

  /**
   * The same question for claude, asked of a different place.
   *
   * claude has no service: the only thing that knows whether a turn is in flight, or whether the
   * CLI is blocked on a tool request the pane never drew, is this app's own process registry.
   */
  useEffect(() => {
    if (tab.tool !== "claude" || !visible) return;
    let cancelled = false;
    void native
      .claudeState(tab.sessionId)
      .then((state) => {
        if (cancelled) return;
        setClaude({ installed: state.installed, busy: state.busy });
        setLive((current) => ({
          ...current,
          running: state.running,
          permissions: state.pending,
        }));
      })
      .catch(() => {
        // No claude on this machine is a state the composer explains; the transcript still reads.
      });
    return () => {
      cancelled = true;
    };
  }, [visible, tab.tool, tab.sessionId]);

  // The stream: one subscription per session, held while this pane exists.
  useEffect(() => {
    let disposed = false;
    const unlisten: Array<() => void> = [];
    const keep = (promise: Promise<() => void>) => {
      void promise.then((off) => {
        if (disposed) off();
        else unlisten.push(off);
      });
    };
    if (tab.tool === "claude") {
      // claude's lines are its own protocol, not a service's event names.
      keep(
        listen<{ sessionId: string; line: string }>("claude://event", (event) => {
          if (disposed) return;
          if (event.payload?.sessionId !== tab.sessionId) return;
          setLive((current) => applyClaudeLine(current, event.payload.line));
        }),
      );
      keep(
        listen<{ sessionId: string }>("claude://exit", (event) => {
          if (disposed) return;
          if (event.payload?.sessionId !== tab.sessionId) return;
          // The process is gone; whatever it managed to write is in the transcript now.
          setLive((current) =>
            current.running ? { ...current, running: false } : current,
          );
          resync();
        }),
      );
      return () => {
        disposed = true;
        for (const off of unlisten) off();
        // Closing the pane closes the turn: a claude process left behind keeps spending quota.
        void native.claudeClose(tab.sessionId).catch(() => undefined);
      };
    }
    keep(
      listen<string>("chat://event", (event) => {
        if (disposed) return;
        setLive((current) => applyEvent(current, event.payload));
      }),
    );
    keep(
      listen<{ sessionId: string; state: string }>("chat://watch", (event) => {
        if (disposed) return;
        if (event.payload?.sessionId !== tab.sessionId) return;
        // A stream that just (re)opened may have missed events while it was down.
        if (event.payload.state === "connected") resync();
      }),
    );
    void native.chatWatch(tab.sessionId).catch(() => {
      // No service is a state the composer explains; the transcript is still readable.
    });
    return () => {
      disposed = true;
      for (const off of unlisten) off();
      void native.chatUnwatch(tab.sessionId).catch(() => undefined);
    };
  }, [tab.tool, tab.sessionId, resync]);

  // A turn that has just ended: whatever it wrote is in the store now.
  useEffect(() => {
    if (wasRunning.current && !live.running) resync();
    wasRunning.current = live.running;
  }, [live.running, resync]);

  // Coming back to a pane that was hidden: events may have been missed while it was away.
  useEffect(() => {
    if (visible && !wasVisible.current) resync();
    wasVisible.current = visible;
  }, [visible, resync]);

  /**
   * Send one message into the session.
   *
   * The block for it is added only after the service has accepted it, so a send that failed leaves
   * the transcript alone; the store's own copy replaces it on the next read.
   */
  const send = useCallback(
    async (text: string, attachments: Attachment[]) => {
      if (tab.tool === "claude") {
        if (tab.cwd === undefined) throw new Error(t("chat.cwdUnknown"));
        await native.claudeSend(tab.sessionId, tab.cwd, text, attachments);
        setStopped(false);
        // claude announces a process, not a turn: the second message into the same process gets
        // no `init` line, so the turn is marked running here rather than waited for.
        setLive((current) => ({
          ...current,
          running: true,
          blocks: [...current.blocks, optimisticUser(text, Date.now())],
        }));
        return;
      }
      await native.chatSend(tab.sessionId, text, attachments);
      setLive((current) => ({
        ...current,
        blocks: [...current.blocks, optimisticUser(text, Date.now())],
      }));
    },
    [tab.cwd, tab.sessionId, tab.tool, t],
  );

  const stop = useCallback(async () => {
    // claude's stop is a process kill; the session stays resumable, so nothing is lost.
    if (tab.tool === "claude") {
      await native.claudeStop(tab.sessionId);
      setStopped(true);
    } else {
      await native.chatInterrupt(tab.sessionId);
    }
  }, [tab.tool, tab.sessionId]);

  const replyPermission = useCallback(
    async (
      requestId: string,
      decision: "once" | "always" | "reject" | "allow" | "deny",
    ) => {
      if (tab.tool === "claude") {
        if (decision !== "allow" && decision !== "deny") return;
        // The allow has to hand the tool's own arguments back; the card is the last place they
        // are still around.
        const asked = live.permissions.find((item) => item.id === requestId);
        await native.claudePermissionReply(
          tab.sessionId,
          requestId,
          decision,
          asked?.input ?? null,
        );
        // claude's stream has no "replied" line, so the card is taken down here.
        setLive((current) => ({
          ...current,
          permissions: current.permissions.filter((item) => item.id !== requestId),
        }));
        return;
      }
      if (decision === "allow" || decision === "deny") return;
      await native.chatPermissionReply(tab.sessionId, requestId, decision);
    },
    [live.permissions, tab.sessionId, tab.tool],
  );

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
        setLive((current) => ({
          ...current,
          blocks: mergeOlder(current.blocks, page.blocks),
        }));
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

  /**
   * Why a claude send is not offered, if it is not.
   *
   * A tab restored from before the directory was stored cannot be resumed at all - and guessing a
   * directory would run the agent in the wrong repository, which is the most expensive mistake
   * this pane can make. `busy` is someone else's turn: two processes on one transcript overwrite
   * each other's work.
   */
  const claudeUnavailable =
    tab.tool !== "claude"
      ? null
      : tab.cwd === undefined
        ? t("chat.cwdUnknown")
        : claude?.installed === false
          ? t("chat.claudeMissing")
          : claude?.busy === true && !live.running
            ? t("chat.claudeBusy")
            : null;

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b border-border/60 px-3 py-1.5 text-xs text-muted-foreground">
        <span className="min-w-0 flex-1 truncate">{tab.title}</span>
        <button
          type="button"
          data-chat-density={density}
          title={t("chat.densityHint")}
          onClick={() => {
            const next = nextDensity(density);
            setDensity(next);
            saveDensity(next);
          }}
          className="shrink-0 rounded border border-border/60 px-1.5 py-0.5 text-[10px] hover:bg-accent/40"
        >
          {t(`chat.density.${density}`)}
        </button>
      </div>
      <div
        ref={scrollRef}
        onScroll={onScroll}
        data-chat-transcript=""
        className="min-h-0 flex-1 overflow-y-auto px-4 py-3"
      >
        {/* One reading column, whatever the pane is wide: a transcript stretched across a wide
            window is a wall of text, and a bubble on the far right loses the turn it answers.
            The size is the editor's own (13px), not the browser's 16: this is a panel beside the
            code that produced it, and prose that outsizes the code reads as a different app. */}
        <div className="mx-auto w-full max-w-3xl text-[13px] leading-relaxed [&_h1]:text-[15px] [&_h2]:text-[14px] [&_h3]:text-[13px] [&_pre]:text-[12px] [&_code]:text-[12px] [&_table]:text-[12px]">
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
                  className="absolute inset-x-0 top-0"
                  style={{ transform: `translateY(${item.start}px)` }}
                >
                  <BlockView
                    source={{ tool: tab.tool, sessionId: tab.sessionId }}
                    block={block}
                    density={density}
                    running={live.running}
                  />
                </div>
              );
            })}
          </div>
        )}
        {stopped ? (
          <p data-chat-stopped="" className="pt-1 pb-2 text-[10px] text-muted-foreground">
            {t("chat.stopped")}
          </p>
        ) : null}
        <PermissionCards
          requests={live.permissions}
          answers={tab.tool === "claude" ? "two" : "three"}
          onReply={replyPermission}
        />
        </div>
      </div>
      <Composer
        tool={tab.tool}
        sessionId={tab.sessionId}
        onSend={claudeUnavailable === null ? send : undefined}
        onStop={live.running ? stop : undefined}
        unavailable={claudeUnavailable}
        // Inside the box, on its own row: what the next turn runs with belongs with the message
        // about to be sent, not in the header above the transcript.
        settings={
          tab.tool === "claude" || tab.tool === "opencode" ? (
            <SessionSettings
              tool={tab.tool}
              sessionId={tab.sessionId}
              cwd={tab.cwd}
              reported={live.model}
              running={live.running}
            />
          ) : undefined
        }
      />
    </div>
  );
}
