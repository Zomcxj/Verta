import { useVirtualizer } from "@tanstack/react-virtual";
import { ArrowDown01Icon, Copy01Icon, Tick02Icon } from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { listen } from "@tauri-apps/api/event";
import { type Attachment, type ConversationBlock, type ConversationPage, type DshEvent, type DshExit, native, type QuestionAnswer, type SessionForm, type SessionPanel, type TurnStat, type ZcodeEvent, type ZcodeExit } from "@/lib/native";
import { cn } from "@/lib/utils";
import { copyToClipboard } from "@/lib/clipboard";
import { useT } from "@/modules/i18n";
import { runningSessionIds } from "@/modules/launcher/lib/sessions";
import { useTerminalFont } from "@/modules/terminal/lib/useTerminalFont";
import type { ChatTab } from "@/modules/tabs";
import {
  type CSSProperties,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import { BlockView, MachinerySummary } from "./BlockView";
import { Composer } from "./Composer";
import { QuestionCard } from "./QuestionCard";
import { QuestionRail } from "./QuestionRail";
import { PermissionCards } from "./PermissionCards";
import { SessionSettings } from "./SessionSettings";
import { BREWING, TurnClock } from "./TurnClock";
import { applyClaudeLine, applyEvent, applyPiRecord, emptyLive, type LiveState, readChatEvent } from "./lib/live";
import { applyCodexRecord, codexQuestionForm } from "./lib/codexLive";
import { mountCodexPanel } from "./lib/codexWriter";
import { useChatActivityStore } from "./lib/activity";
import { panelKey, useChatPanelSession, useChatPanelStore } from "./lib/panelStore";
import { transcriptItems, type TranscriptQuestion, useDensity, userQuestions } from "./lib/density";
import { optimisticUser } from "./lib/optimistic";
import { mergeOlder, readRecentHistory, shouldStickToBottom } from "./lib/paging";
import { resolveActiveQuestionLine } from "./lib/questionRail";
import { isRecalled, loadRecalled, recallTurn, rememberRecalled, type Recall } from "./lib/recall";
import { loadLastTurn, pairTurns, rememberLastTurn, rememberedMatches, turnEnds, type TurnRecord } from "./lib/turnLog";
import { clearTurnStatsAfterRecall } from "./lib/turnCache";
import { elapsedLabel, turnRate } from "./lib/turnTime";
import { borrowable, loadWatched, rememberWatched, sameTurn, watchRecord } from "./lib/turnWatch";
import { CLAUDE_QUESTION_TOOL, claudeFields, dshQuestionFields, mergeReceipts, piQuestionForm, questionReceipt } from "./lib/questions";
import { retainAsyncSubscription } from "./lib/serviceWatch";
import { canRecall } from "./lib/tools";

/** No run is open, which is the state of every transcript at first. */
const NO_RUNS: ReadonlySet<string> = new Set();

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
  /** True while a reply streams; the terminal view must not be opened over it. */
  streaming: boolean;
  /**
   * Reports the same streaming turn upward.
   *
   * The switch lives outside this pane, and it has to refuse while a reply is in flight: the
   * transcript is being written, and the terminal layer would cover the one thing that moves.
   */
  onStreamingChange: (streaming: boolean) => void;
  /**
   * Reports that this pane changed the session's own store.
   *
   * The terminal view of a chat tab runs its own process on the same session, and a resumed agent
   * reads its session once, when it starts: a turn written here - or one taken back - leaves that
   * process showing a conversation the store no longer has. Telling the outside is what lets it be
   * started again behind the transcript, where nobody is watching the restart.
   */
  onStoreMoved: () => void;
};

/**
 * One stored session as a transcript, newest at the bottom.
 *
 * Four rules hold this together, and each one is here because breaking it is what a chat pane
 * does wrong:
 *
 * - **Only one page at a time.** A real session holds thousands of messages; the pane reads the
 *   newest page and fills missing navigation before leaving older history to the reader.
 * - **The reader's place is theirs.** A page put in front of them must not move what they are
 *   reading, and new content must not scroll them away from it.
 * - **The newest line is the home position.** Opening a session lands at the bottom, and so
 *   does anything arriving while the reader is already there.
 * - **The store is the truth.** A turn in flight is drawn from the service's events, and the
 *   moment it ends the newest page is read again, so what is on screen is what was written.
 */
export function ChatPane({
  tab,
  visible,
  onStreamingChange,
  onStoreMoved,
}: Props) {
  const t = useT();
  const terminalFont = useTerminalFont();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [live, setLive] = useState<LiveState>(() => emptyLive([]));
  const codexEventVersion = useRef(0);
  const [forms, setForms] = useState<SessionForm[]>([]);
  const [piSettings, setPiSettings] = useState<ConversationPage["piSettings"]>();
  const [piStateVersion, setPiStateVersion] = useState(0);
  const [codexStateVersion, setCodexStateVersion] = useState(0);
  const codexStateVersionRef = useRef(codexStateVersion);
  codexStateVersionRef.current = codexStateVersion;
  const [receipts, setReceipts] = useState<ConversationBlock[]>([]);
  const [recalled, setRecalled] = useState<Recall[]>(() => loadRecalled(tab.tool, tab.sessionId));
  const formRead = useRef(0);
  const formRetry = useRef<number | undefined>(undefined);
  const permissionsRef = useRef(live.permissions);
  permissionsRef.current = live.permissions;
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reading, setReading] = useState(true);
  /** What claude_state said on open: whether it is installed, and whether someone else has it. */
  const [claude, setClaude] = useState<{
    installed: boolean;
    busy: boolean;
  } | null>(null);
  /** Why this zcode session cannot be sent to (a subagent, a live owner), from zcode_state. */
  const [zcodeRefusal, setZcodeRefusal] = useState<string | null>(null);
  /** A stop the reader asked for. The transcript has no such marker, so this screen owns it. */
  const [stopped, setStopped] = useState(false);
  /** Whether thoughts and tool calls are one grey line, gone, or opened. */
  // The tab menu and transcript follow the same persisted density and change event.
  const density = useDensity();
  /**
   * The machinery runs the reader opened by hand, by key.
   *
   * `hidden` folds each run of calls into one line; that line is about one run, so opening it must
   * not change the mode for the rest. The corner button is what speaks for every run - a reader who
   * asked for "all folded" gets all folded, which is why the mode and the session are part of this
   * state's key rather than something an effect has to come along and clear.
   */
  const [openRuns, setOpenRuns] = useState<{
    scope: string;
    keys: ReadonlySet<string>;
  }>(() => ({ scope: "", keys: NO_RUNS }));
  const runScope = `${density}:${tab.sessionId}`;
  const openKeys = openRuns.scope === runScope ? openRuns.keys : NO_RUNS;
  /** Whether the newest line is off screen, so the jump-to-latest button is offered. */
  const [away, setAway] = useState(false);
  /** Which question in the rail matches the reader's current viewport position. */
  const [activeLine, setActiveLine] = useState(-1);
  /** Holds a clicked question active across virtualizer layout settles until manual scroll. */
  const pinnedQuestionRef = useRef<string | null>(null);
  /**
   * The model this session is set to, and the work it left running.
   *
   * Read from the tool's own store, so it is right with the service stopped as well; refreshed on a
   * timer because a background shell finishes without saying anything on the transcript's stream.
   */
  const key = panelKey(tab.tool, tab.sessionId);
  const {
    panel,
    error: panelError,
    stopped: stoppedTasks,
    job: jobView,
  } = useChatPanelSession(tab.tool, tab.sessionId);
  const setSessionPanel = useChatPanelStore((state) => state.setPanel);
  const setSessionError = useChatPanelStore((state) => state.setError);
  const stopSessionTask = useChatPanelStore((state) => state.stopTask);
  const openSessionJob = useChatPanelStore((state) => state.openJob);
  const commitSessionJob = useChatPanelStore((state) => state.commitJob);
  const refreshSessionJob = useChatPanelStore((state) => state.refreshJob);
  const closeSessionJob = useChatPanelStore((state) => state.closeJob);
  const closeUnseenSessionJob = useChatPanelStore((state) => state.closeJobIfUnseen);
  const enterSession = useChatPanelStore((state) => state.enter);
  const leaveSession = useChatPanelStore((state) => state.leave);
  useEffect(() => {
    if (!visible) return;
    enterSession(key);
    return () => leaveSession(key);
  }, [enterSession, key, leaveSession, visible]);
  useEffect(() => {
    if (visible) return;
    // A tab switching to another tab of the same session hides this pane and shows the next one.
    // Wait a turn before closing, so that hand-off is not mistaken for "the session left".
    const timer = window.setTimeout(() => closeUnseenSessionJob(key), 0);
    return () => window.clearTimeout(timer);
  }, [closeUnseenSessionJob, key, visible]);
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
    setRecalled(loadRecalled(tab.tool, tab.sessionId));
  }, [tab.tool, tab.sessionId]);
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
  /**
   * Reports that this pane changed the session's own store, so the terminal behind it reads the
   * session again. Reached through a ref because the effects that report it depend on the turn,
   * not on this callback: a new closure each render must not make them fire again.
   */
  const storeMovedRef = useRef(onStoreMoved);
  storeMovedRef.current = onStoreMoved;
  /**
   * When the turn on screen started.
   *
   * A turn is measured from the moment the reply starts to the moment it ends, so the reader sees
   * how long a slow answer is taking instead of watching a spinner with no scale.
   */
  const turnStart = useRef<number | null>(null);
  /**
   * When this turn's first and last words arrived.
   *
   * The stores record when a message finished, not how long it streamed, so a rate taken from them
   * divides by the whole turn - the queue and the thinking included - and reads as a fraction of
   * what the model did (measured: 3 tok/s for a turn that wrote at about 140). The pane sees every
   * delta, so it times the window itself and puts it on the store's own token count.
   */
  const streamWindow = useRef({ first: 0, textFirst: 0, last: 0 });
  /** How much of each streamed block has been seen, so a re-render is not read as new words. */
  const streamedSizes = useRef(new Map<string, number>());
  /**
   * What each turn of the session came to, read from the store.
   *
   * The store records the words and the usage of every turn, so every answer can say what it cost
   * instead of only the last one - and it survives a restart, which a measurement in the pane does
   * not.
   */
  const [turnStats, setTurnStats] = useState<TurnStat[]>([]);
  const turnsRead = useRef(0);
  const turnIdentity = `${tab.tool}:${tab.sessionId}`;
  const turnIdentityRef = useRef(turnIdentity);
  turnIdentityRef.current = turnIdentity;
  /**
   * The newest turn this pane did not watch, read from what the last visit measured.
   *
   * The store is the first source, but it can be unreadable (the service down, the file moved); a
   * transcript opened then still says what its last answer came to.
   */
  const [remembered, setRemembered] = useState<TurnRecord | null>(() =>
    loadLastTurn(tab.tool, tab.sessionId),
  );
  useEffect(() => {
    setRemembered(loadLastTurn(tab.tool, tab.sessionId));
  }, [tab.sessionId, tab.tool]);
  /**
   * Read every turn's cost again.
   *
   * Called when the pane opens and when a turn ends - the only two moments the store's turn list
   * changes. The newest turn is also written to the browser, so a later open with the service down
   * still has its last answer's numbers.
   */
  const reloadTurns = useCallback(
    (measured?: number | null, basis: "text" | "reasoning" = "text") => {
      const request = ++turnsRead.current;
      const identity = turnIdentity;
      void native
        .chatTurns(tab.tool, tab.sessionId)
        .then((stats) => {
          if (request !== turnsRead.current || identity !== turnIdentityRef.current) return;
          const newest = stats[stats.length - 1];
          if (newest === undefined) {
            setTurnStats(stats);
            return;
          }
          // The pane timed this turn's own writing, and that is the only figure for a store that
          // records none (claude). A store that does record one - pi's `durationMs`, OpenCode's
          // stream window - is the model call's own time, while the pane sees only the reply's
          // text: for a model that thinks a lot the pane's span is far shorter than the call, and
          // dividing the call's tokens by it read three times too fast. So the store's window wins.
          const measuredMs = measured ?? 0;
          const timed = stats;
          // The measurement is kept with this turn's own clock, so a later re-read can tell whether
          // the newest turn is still the one that was watched. Without the clock it is only kept
          // when it can never be borrowed - a store that records its own window.
          const record = watchRecord(
            (newest.activeMs ?? 0) > 0 ? newest.ms : null,
            basis,
            (newest.activeMs ?? 0) > 0 ? (newest.activeMs as number) : measuredMs,
          );
          if (record !== null && ((newest.activeMs ?? 0) > 0 || measuredMs > 0)) {
            rememberWatched(tab.tool, tab.sessionId, record);
          }
          // A turn this pane did not watch has no measurement of its own: what an earlier visit
          // timed is borrowed only when the store's clock says it is the same turn.
          const watched = loadWatched(tab.tool, tab.sessionId);
          const carried = sameTurn(watched, newest.ms)
            ? watched
            : null;
          const borrowed = measuredMs > 0 ? null : carried;
          const patched =
            borrowed !== null &&
            !((newest.activeMs ?? 0) > 0) &&
            borrowable(tab.tool, newest.ms, newest.activeMs ?? 0)
              ? timed.map((stat, index) =>
                  index === timed.length - 1 ? { ...stat, activeMs: borrowed.activeMs } : stat,
                )
              : timed;
          setTurnStats(patched);
          const last = patched[patched.length - 1];
          if (last === undefined) return;
          const kept: TurnRecord = {
            ms: last.ms,
            activeMs: (last.activeMs ?? 0) > 0 ? (last.activeMs as number) : 0,
            tokens: last.tokens > 0 ? last.tokens : null,
            model: last.model,
            atMs: last.atMs,
            turnId: last.turnId,
          };
          setRemembered(kept);
          rememberLastTurn(tab.tool, tab.sessionId, kept);
        })
        .catch(() => undefined);
    },
    [tab.tool, tab.sessionId, turnIdentity],
  );
  useEffect(() => {
    setTurnStats([]);
    reloadTurns();
  }, [reloadTurns]);
  /** Which phrase this turn starts on. */
  const brewing = useRef(0);
  // Keep receipts through history resyncs without changing the order of the agent's transcript.
  const blocks = useMemo(() => {
    const visible = live.blocks.filter((block) => !isRecalled(recalled, block));
    if (receipts.length === 0) return visible;
    const merged = [...visible];
    for (const receipt of receipts) {
      if (isRecalled(recalled, receipt)) continue;
      let index = merged.length;
      while (index > 0 && merged[index - 1].atMs > receipt.atMs) index -= 1;
      merged.splice(index, 0, receipt);
    }
    // Pi answers one dialog at a time but its tool call answers them together; folding the run
    // is what makes the receipt read like claude's, which asks them in one card.
    return tab.tool === "pi" ? mergeReceipts(merged) : merged;
  }, [live.blocks, receipts, recalled, tab.tool]);
  /** Where each block came from, one object for every row: a fresh one per render would defeat
   *  the memo on every `BlockView` on each keystroke of a streaming answer. */
  const blockSource = useMemo(
    () => ({ tool: tab.tool, sessionId: tab.sessionId }),
    [tab.tool, tab.sessionId],
  );
  /** The blocks as they are now, for the recall callback below: read through a ref so the
   *  callback keeps one identity and the memo on every `BlockView` is not defeated per delta. */
  const blocksRef = useRef(blocks);
  blocksRef.current = blocks;
  /**
   * What the transcript draws, which is not one item per block in `hidden` mode: a run of
   * thoughts and calls is folded into one line, so the reader still sees that work happened.
   */
  const items = useMemo(
    () => transcriptItems(blocks, density),
    [blocks, density],
  );
  /** Where the reader's own questions are, for the rail on the left. */
  const questions = useMemo(() => userQuestions(items), [items]);
  const hasQuestions = questions.length > 0;
  /**
   * The cost line under each answer, matched to the transcript row it belongs under.
   *
   * A turn runs from the reader's message that opened it to its own last row, and the store's stat
   * is stamped inside that span; `turnEnds` finds the spans and `pairTurns` is what turns the two
   * into pairs. A turn still running has no last row yet, so its stat waits until it ends - the
   * clock under the transcript covers it meanwhile.
   */
  type TurnLine = { turn: TurnRecord; answer: string };
  const turnLines = useMemo(() => {
    const lines = new Map<number, TurnLine>();
    const ends = turnEnds(items, live.running);
    if (turnStats.length === 0) {
      const newest = ends[ends.length - 1];
      const newestFromMs = newest?.fromMs;
      if (
        remembered !== null &&
        newest !== undefined &&
        newestFromMs != null &&
        rememberedMatches(remembered, newest, ends) &&
        !loadRecalled(tab.tool, tab.sessionId).some((entry) => entry.atMs >= newestFromMs)
      ) {
        lines.set(newest.index, { turn: remembered, answer: newest.answer });
      }
      return lines;
    }
    // The stat that belongs to each turn, matched by the turn's own interval: see `pairTurns` for
    // why neither position nor the nearest stamp is ownership.
    for (const [index, best] of pairTurns(ends, turnStats)) {
      const end = ends.find((item) => item.index === index);
      if (end === undefined) continue;
      lines.set(index, {
        turn: {
          ms: best.ms,
          activeMs: best.activeMs ?? 0,
          tokens: best.tokens > 0 ? best.tokens : null,
          model: best.model,
        },
        answer: end.answer,
      });
    }
    return lines;
  }, [items, live.running, turnStats, remembered, tab.tool, tab.sessionId]);
  /** The line under an answer: what wrote it, how long it took, and how fast it wrote. */
  const turnLineText = useCallback(
    (turn: TurnRecord) => {
      // The rate divides by the stretch the model spent writing, and only by that: a store that
      // records no window (pi keeps none) leaves the speed out rather than dividing by the whole
      // turn, which read as a fraction of the truth.
      const rate = turn.tokens === null ? null : turnRate(turn.tokens, turn.activeMs);
      return [turn.model, elapsedLabel(turn.ms), rate === null ? null : t("chat.turnRate", { rate })]
        .filter(Boolean)
        .join(" · ");
    },
    [t],
  );
  /** Opening a run is a decision about that run, so the mode buttons do not need to be touched. */
  const toggleRun = useCallback(
    (key: string) => {
      setOpenRuns((current) => {
        const next = new Set(current.scope === runScope ? current.keys : NO_RUNS);
        if (!next.delete(key)) next.add(key);
        return { scope: runScope, keys: next };
      });
    },
    [runScope],
  );

  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ESTIMATED_BLOCK_PX,
    overscan: OVERSCAN,
    getItemKey: (index) => items[index]?.key ?? index,
  });

  const syncActiveQuestion = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const next = resolveActiveQuestionLine({
      questions,
      items: virtualizer.getVirtualItems(),
      scrollTop: el.scrollTop,
      clientHeight: el.clientHeight,
      scrollHeight: el.scrollHeight,
      pinnedKey: pinnedQuestionRef.current,
    });
    setActiveLine((current) => (current === next ? current : next));
  }, [questions, virtualizer]);

  /**
   * Jump to one of the reader's own messages, from the rail.
   *
   * One callback for the pane's life: the rail is memoised, and a fresh arrow per render would
   * re-render its dots on every streaming delta.
   */
  const jumpToQuestion = useCallback(
    (question: TranscriptQuestion) => {
      pinnedQuestionRef.current = question.key;
      stick.current = false;
      setAway(true);
      const clickedLine = questions.findIndex((entry) => entry.key === question.key);
      if (clickedLine >= 0) setActiveLine(clickedLine);
      virtualizer.scrollToIndex(question.index, { align: "start" });
    },
    [questions, virtualizer],
  );

  useLayoutEffect(() => {
    syncActiveQuestion();
  }, [syncActiveQuestion]);

  // Release a clicked rail jump once the user scrolls the transcript manually.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const clearPin = () => {
      pinnedQuestionRef.current = null;
    };
    const clearOnScrollbar = (event: PointerEvent) => {
      if (event.clientX >= el.getBoundingClientRect().left + el.clientWidth) {
        clearPin();
      }
    };
    const clearOnKey = (event: KeyboardEvent) => {
      if (
        event.key === "ArrowUp" ||
        event.key === "ArrowDown" ||
        event.key === "PageUp" ||
        event.key === "PageDown" ||
        event.key === "Home" ||
        event.key === "End" ||
        event.key === " "
      ) {
        clearPin();
      }
    };
    el.addEventListener("wheel", clearPin, { passive: true });
    el.addEventListener("touchstart", clearPin, { passive: true });
    el.addEventListener("pointerdown", clearOnScrollbar);
    el.addEventListener("keydown", clearOnKey);
    return () => {
      el.removeEventListener("wheel", clearPin);
      el.removeEventListener("touchstart", clearPin);
      el.removeEventListener("pointerdown", clearOnScrollbar);
      el.removeEventListener("keydown", clearOnKey);
    };
  }, []);

  const readPage = useCallback(
    async (cursor: string | null) => {
      const page = await native.agentConversation(tab.tool, tab.sessionId, cursor, PAGE);
      if (cursor === null && tab.tool === "pi") setPiSettings(page.piSettings);
      return page;
    },
    [tab.tool, tab.sessionId],
  );

  const refreshForms = useCallback(() => {
    if (tab.tool !== "opencode") return;
    window.clearTimeout(formRetry.current);
    const read = ++formRead.current;
    const load = (delay: number) => {
      void native.chatForms(tab.sessionId).then((pending) => {
        if (read === formRead.current) setForms(pending);
      }).catch(() => {
        if (read !== formRead.current || delay > 8_000) return;
        formRetry.current = window.setTimeout(() => load(delay * 2), delay);
      });
    };
    load(500);
  }, [tab.sessionId, tab.tool]);

  /**
   * Read the newest history again and put it on screen.
   *
   * Only while the reader is at the bottom: a turn ending is not a reason to throw away the
   * pages they scrolled up to read. When they come back down, the tail settles anyway.
   */
  const resync = useCallback(() => {
    if (!stick.current || inFlight.current) return;
    void readRecentHistory(readPage, () => !stick.current)
      .then((page) => {
        if (!stick.current) return;
        setLive((current) => ({ ...current, blocks: page.blocks }));
        setHasMore(page.hasMore);
        setNextCursor(page.nextCursor);
      })
      .catch(() => {
        // A failed re-read leaves what is on screen alone; the next turn or a scroll retries.
      });
  }, [readPage]);

  /** One recall at a time: a second click while the store is moving must not repeat it. */
  const recallBusy = useRef(false);

  /**
   * A recall is one transaction: the store moves first, and the pane hides the turn, restores the
   * words and stops the turn only once that removal is durable. A failed recall, or one the store
   * says removed nothing, leaves the transcript, the running turn and the draft exactly as they
   * were and shows the failure instead of drawing a recall that did not happen.
   */
  const recall = useCallback((block: ConversationBlock) => {
    if (recallBusy.current) return;
    recallBusy.current = true;
    // A recall that stops a turn in flight is a turn ending too, and the effect below restarts the
    // terminal for it: asking here as well would start it twice.
    const streaming = wasRunning.current;
    // The store is rewritten, not just hidden here: a terminal view on the same session reads that
    // store once, and a recall it still shows as an interrupted turn is not a recall. Each backend
    // owns its rewind and process lifecycle; Pi preserves background work, while Claude still closes
    // its process tree.
    void recallTurn(block, blocksRef.current, {
      readLatest: () => readPage(null).then((page) => page.blocks),
      remove: (ids) => native.chatRecall(tab.tool, tab.sessionId, [...ids]),
    })
      .then((attempt) => {
        if (!attempt.ok) {
          setError(attempt.reason);
          return;
        }
        setError(null);
        setRecalled(rememberRecalled(tab.tool, tab.sessionId, attempt.turn));
        clearTurnStatsAfterRecall(true, tab.tool, tab.sessionId, () => {
          setTurnStats([]);
          setRemembered(null);
        }, () => reloadTurns());
        // The words come back to the box they were written in, so a recall ends with the message
        // ready to be sent differently rather than retyped.
        const words = block.role === "user" ? (block.text ?? "").trim() : "";
        if (words !== "") setRestore({ text: words, at: Date.now() });
        setLive((current) => ({ ...current, running: false }));
        if (tab.tool === "pi") setPiStateVersion((version) => version + 1);
        if (tab.tool === "codex") setCodexStateVersion((version) => version + 1);
        resync();
        // The store lost a turn, and the terminal view's own process still holds it in memory: it
        // reads the session once, when it starts. OpenCode's terminal is a second process on the
        // same session and reads it the same way, so it is restarted for every tool.
        if (tab.tool === "opencode" || !streaming) storeMovedRef.current();
      })
      .catch((failure: unknown) => setError(String(failure)))
      .finally(() => {
        recallBusy.current = false;
      });
  }, [readPage, reloadTurns, resync, tab.sessionId, tab.tool]);

  // Coming back to a pane is not the same as never having left it: the session's store may have
  // moved - another view typed into it, another process wrote to it, an agent recorded a message
  // late - so the newest page is read again when the pane is shown.
  useEffect(() => {
    if (!visible) return;
    resync();
  }, [visible, resync]);

  // The first page. Deferred until the pane is shown: a chat tab restored at launch is not
  // worth a query on a store nobody has asked to see yet.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    // A question can already be waiting when the pane opens - the agent asked it while another
    // tab was on screen, or before this pane was ever mounted. Events only announce new ones, so
    // the pane asks once for what is already there.
    refreshForms();
    inFlight.current = true;
    setReading(true);
    void readRecentHistory(readPage, () => cancelled)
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
  }, [visible, readPage, refreshForms]);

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
    const before = permissionsRef.current;
    void native
      .claudeState(tab.sessionId)
      .then((state) => {
        if (cancelled) return;
        setClaude({ installed: state.installed, busy: state.busy });
        setLive((current) => ({
          ...current,
          running: state.running,
          permissions: current.permissions === before ? state.pending : current.permissions,
        }));
      })
      .catch(() => {
        // No claude on this machine is a state the composer explains; the transcript still reads.
      });
    return () => {
      cancelled = true;
    };
  }, [visible, tab.tool, tab.sessionId]);

  /**
   * The stream for the two agents this app runs itself.
   *
   * Kept apart from the service stream below for one reason: switching tabs must not end a turn.
   * A claude process blocked on a tool request, or a pi dialog waiting for an answer, has to keep
   * its subscription while another tab is on screen - the card is what the reader comes back for.
   * Only the pane going away closes the process.
   */
  useEffect(() => {
    if (tab.tool !== "claude" && tab.tool !== "pi" && tab.tool !== "dsh") return;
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
            current.running || current.permissions.length > 0
              ? { ...current, running: false, permissions: [] }
              : current,
          );
          resync();
        }),
      );
    } else if (tab.tool === "pi") {
      keep(listen<{ sessionId: string; record: unknown }>("pi://event", (event) => {
        if (disposed || event.payload?.sessionId !== tab.sessionId) return;
        setLive((current) => applyPiRecord(current, event.payload.record));
      }));
      keep(listen<{ sessionId: string }>("pi://exit", (event) => {
        if (disposed || event.payload?.sessionId !== tab.sessionId) return;
        setLive((current) => ({ ...current, running: false, permissions: [] }));
        resync();
      }));
    }
    return () => {
      disposed = true;
      for (const off of unlisten) off();
      // Closing the pane closes the turn: a process left behind keeps spending quota.
      if (tab.tool === "claude") void native.claudeClose(tab.sessionId).catch(() => undefined);
      else if (tab.tool === "dsh") void native.dshClose(tab.sessionId).catch(() => undefined);
      else if (tab.tool === "zcode") void native.zcodeClose(tab.sessionId).catch(() => undefined);
      else void native.piClose(tab.sessionId).catch((failure: unknown) => toast.error(String(failure)));
    };
  }, [tab.tool, tab.sessionId, resync]);

  // Settings effects run before the pane's passive effects. Admit their first state read
  // at layout, but revoke the panel even when switching views keeps the component mounted.
  useLayoutEffect(() => {
    if (tab.tool !== "codex" || tab.view === "terminal") return;
    return mountCodexPanel(tab.sessionId, () => native.codexClose(tab.sessionId)
      .catch((failure: unknown) => { toast.error(String(failure)); }));
  }, [tab.tool, tab.sessionId, tab.view]);

  useEffect(() => {
    if (tab.tool !== "codex") return;
    let disposed = false;
    const subscriptions = [
      listen<{ sessionId: string; record: unknown }>("codex://event", (event) => {
        if (disposed || event.payload.sessionId !== tab.sessionId) return;
        codexEventVersion.current += 1;
        setLive((current) => applyCodexRecord(current, event.payload.record));
      }),
      listen<{ sessionId: string }>("codex://exit", (event) => {
        if (disposed || event.payload.sessionId !== tab.sessionId) return;
        setLive((current) => ({ ...current, running: false, permissions: [] }));
        resync();
      }),
    ];
    return () => {
      disposed = true;
      for (const subscription of subscriptions) void subscription.then((off) => off());
    };
  }, [resync, tab.sessionId, tab.tool]);

  // dsh's runtime: durable records only, so a block appears when it is committed.
  useEffect(() => {
    if (tab.tool !== "dsh") return;
    let disposed = false;
    const subscriptions = [
      listen<DshEvent>("dsh://event", (event) => {
        if (disposed || event.payload.sessionId !== tab.sessionId) return;
        const payload = event.payload;
        setLive((current) => {
          let blocks = current.blocks;
          for (const block of payload.blocks) {
            const at = blocks.findIndex((item) => item.id === block.id);
            blocks = at < 0 ? [...blocks, block] : blocks.map((item, index) => (index === at ? block : item));
          }
          let permissions = current.permissions;
          if (payload.card !== null) {
            permissions = permissions.some((item) => item.id === payload.card?.id)
              ? permissions
              : [...permissions, payload.card];
          }
          if (payload.withdrawn !== null) {
            permissions = permissions.filter((item) => item.id !== payload.withdrawn);
          }
          return {
            ...current,
            blocks,
            permissions,
            running: payload.running ?? current.running,
          };
        });
      }),
      listen<DshExit>("dsh://exit", (event) => {
        if (disposed || event.payload.sessionId !== tab.sessionId) return;
        setLive((current) => ({ ...current, running: false, permissions: [] }));
        if (!event.payload.expected) {
          const tail = event.payload.stderrTail.join("\n");
          setError(tail === "" ? t("chat.dshExited") : `${t("chat.dshExited")}\n${tail}`);
        }
        resync();
      }),
    ];
    return () => {
      disposed = true;
      for (const subscription of subscriptions) void subscription.then((off) => off());
    };
  }, [resync, tab.sessionId, tab.tool, t]);

  // zcode's runtime: blocks arrive as its conversation topic is applied, and a card appears when
  // the snapshot or a state patch names an interaction this tab has not been shown yet.
  useEffect(() => {
    if (tab.tool !== "zcode") return;
    let disposed = false;
    const subscriptions = [
      listen<ZcodeEvent>("zcode://event", (event) => {
        if (disposed || event.payload.sessionId !== tab.sessionId) return;
        const payload = event.payload;
        setLive((current) => {
          let blocks = current.blocks;
          for (const block of payload.blocks) {
            const at = blocks.findIndex((item) => item.id === block.id);
            blocks = at < 0 ? [...blocks, block] : blocks.map((item, index) => (index === at ? block : item));
          }
          let permissions = current.permissions;
          if (payload.card !== null) {
            permissions = permissions.some((item) => item.id === payload.card?.id)
              ? permissions
              : [...permissions, payload.card];
          }
          if (payload.withdrawn !== null) {
            permissions = permissions.filter((item) => item.id !== payload.withdrawn);
          }
          return {
            ...current,
            blocks,
            permissions,
            running: payload.running ?? current.running,
          };
        });
      }),
      listen<ZcodeExit>("zcode://exit", (event) => {
        if (disposed || event.payload.sessionId !== tab.sessionId) return;
        setLive((current) => ({ ...current, running: false, permissions: [] }));
        if (!event.payload.expected) {
          const tail = event.payload.stderrTail.join("\n");
          setError(tail === "" ? t("chat.zcodeExited") : `${t("chat.zcodeExited")}\n${tail}`);
        }
        resync();
      }),
    ];
    return () => {
      disposed = true;
      for (const subscription of subscriptions) void subscription.then((off) => off());
    };
  }, [resync, tab.sessionId, tab.tool, t]);

  useEffect(() => {
    if (tab.tool !== "codex" || !visible || !tab.cwd) return;
    let cancelled = false;
    const before = codexEventVersion.current;
    const refreshVersion = codexStateVersion;
    void native.codexState(tab.sessionId, tab.cwd).then((state) => {
      if (cancelled) return;
      if (refreshVersion !== codexStateVersionRef.current) return;
      if (before === codexEventVersion.current) setLive((current) => state.pending.reduce<LiveState>((next, record) => applyCodexRecord(next, record), { ...current, running: state.running }));
    }).catch((failure: unknown) => { if (!cancelled) setError(String(failure)); });
    return () => { cancelled = true; };
  }, [codexStateVersion, tab.cwd, tab.sessionId, tab.tool, visible]);

  useEffect(() => {
    if (tab.tool !== "dsh" || !visible) return;
    let cancelled = false;
    const before = permissionsRef.current;
    void native
      .dshState(tab.sessionId)
      .then((state) => {
        if (cancelled) return;
        setLive((current) => ({
          ...current,
          running: state.running,
          permissions: current.permissions === before ? state.pending : current.permissions,
        }));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [tab.sessionId, tab.tool, visible]);

  useEffect(() => {
    if (tab.tool !== "zcode" || !visible) return;
    let cancelled = false;
    const before = permissionsRef.current;
    void native
      .zcodeState(tab.sessionId)
      .then((state) => {
        if (cancelled) return;
        setZcodeRefusal(state.refusal);
        setLive((current) => ({
          ...current,
          running: state.running,
          permissions: current.permissions === before ? state.pending : current.permissions,
        }));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [tab.sessionId, tab.tool, visible]);

  useEffect(() => {
    if (live.error) setError(live.error);
  }, [live.error]);

  // The service's stream: held for the pane's lifetime, like the other two. A subscription is a
  // socket the service already keeps per session, so hiding the tab is not a reason to drop it -
  // and dropping it is what loses a turn's `started` event.
  useEffect(() => {
    if (tab.tool !== "opencode") return;
    let disposed = false;
    let releaseWatch: (() => void) | undefined;
    const unlisten: Array<() => void> = [];
    const keep = (promise: Promise<() => void>) => {
      void promise.then((off) => {
        if (disposed) off();
        else unlisten.push(off);
      });
    };
    const events = listen<string>("chat://event", (event) => {
      if (disposed) return;
      const payload = readChatEvent(event.payload, tab.sessionId);
      if (payload === null) return;
      if (payload.type.startsWith("form.")) refreshForms();
      else setLive((current) => applyEvent(current, payload));
    });
    const watch = listen<{ sessionId: string; state: string }>("chat://watch", (event) => {
      if (disposed || event.payload?.sessionId !== tab.sessionId) return;
      if (event.payload.state === "connected") {
        resync();
        refreshForms();
      }
    });
    keep(events);
    keep(watch);
    void Promise.all([events, watch]).then(() => {
      if (disposed) return;
      releaseWatch = retainAsyncSubscription(
        () => native.chatWatch(tab.sessionId),
        () => native.chatUnwatch(tab.sessionId),
      );
    }).catch(() => undefined);
    return () => {
      disposed = true;
      formRead.current += 1;
      window.clearTimeout(formRetry.current);
      for (const off of unlisten) off();
      releaseWatch?.();
    };
  }, [tab.tool, tab.sessionId, resync, refreshForms]);

  // The turn's own clock: when it starts, and what the store says it came to when it ends.
  useEffect(() => {
    if (!live.running) {
      if (wasRunning.current) {
        turnStart.current = null;
        // Whatever it wrote is in the store now.
        resync();
        // Pi and claude keep their own process on the session, and a resumed one reads the store
        // once. opencode's terminal talks to the service, so it is already live.
        if (tab.tool !== "opencode") storeMovedRef.current();
        const window = streamWindow.current;
        streamWindow.current = { first: 0, textFirst: 0, last: 0 };
        streamedSizes.current.clear();
        // The reply's own writing time, which is what the CLIs divide by; the thinking is only
        // the fallback when the model answered with no prose at all.
        const start = window.textFirst || window.first;
        reloadTurns(
          start === 0 ? null : Math.max(0, window.last - start),
          window.textFirst > 0 ? "text" : "reasoning",
        );
      }
      wasRunning.current = false;
      return;
    }
    if (!wasRunning.current) {
      turnStart.current = Date.now();
      streamWindow.current = { first: 0, textFirst: 0, last: 0 };
      streamedSizes.current.clear();
      brewing.current = Math.floor(Math.random() * BREWING.length);
    }
    wasRunning.current = true;
  }, [live.running, resync, tab.tool, reloadTurns]);

  // The running turn's elapsed figure is read from TurnClock, which keeps its own one-second
  // clock: ticking here re-rendered the whole transcript once a second for the duration of a turn.

  /**
   * Time the turn's writing, not its waiting.
   *
   * Every delta that lengthens an answer block moves the window's end, and the first one starts it,
   * so what is measured is the stretch the model spent writing - the same stretch OpenCode's own
   * footer divides by.
   */
  useEffect(() => {
    if (!live.running) return;
    const now = Date.now();
    // Two windows, because they answer two different questions. The reasoning window starts on the
    // first thing the model writes at all - thinking - and the answer window on the first words of
    // the reply. A rate over the reply's own window is what the CLIs show; a rate that silently
    // swallowed the thinking would read too high for a model that thinks a lot.
    let grew: "reasoning" | "text" | null = null;
    for (const block of live.blocks) {
      if (block.role !== "assistant") continue;
      if (block.kind !== "text" && block.kind !== "reasoning") continue;
      const size = (block.text ?? "").length;
      if (size <= (streamedSizes.current.get(block.id) ?? 0)) continue;
      streamedSizes.current.set(block.id, size);
      if (block.kind === "text") grew = "text";
      else if (grew === null) grew = "reasoning";
    }
    if (grew === null) return;
    const window = streamWindow.current;
    if (window.first === 0) {
      window.first = now;
      streamWindow.current = window;
    }
    if (grew === "text" && window.textFirst === 0) {
      window.textFirst = now;
      streamWindow.current = window;
    }
    window.last = now;
  }, [live.blocks, live.running]);

  /**
   * The same turn, reported outward: the view switch refuses to open the terminal over a reply
   * that is still being written. Only a change is reported - the reader's keystrokes do not
   * depend on it, but every report is a tab patch.
   */
  const reportedRunning = useRef<boolean | null>(null);
  const streamChangeRef = useRef(onStreamingChange);
  streamChangeRef.current = onStreamingChange;

  useEffect(() => {
    if (reportedRunning.current === live.running) return;
    reportedRunning.current = live.running;
    streamChangeRef.current(live.running);
  }, [live.running]);

  /**
   * The session's model and its background work, kept fresh while the pane is on screen.
   *
   * Polled rather than pushed: the store is the only place either is written, and a background
   * shell finishing writes nothing this pane subscribes to. Four seconds is slower than the
   * transcript's own stream and much faster than a reader noticing a stale row. Nothing is asked
   * while the pane is hidden.
   */
  const reloadPanel = useCallback(() => {
    void native
      .agentPanel(tab.tool, tab.sessionId)
      .then((next) => {
        setSessionPanel(key, next);
      })
      // A store that cannot be read is a fact about the strip, not something to swallow: the
      // reader is told, because an empty strip and an unreadable one look exactly alike.
      .catch((failure: unknown) => setSessionError(key, String(failure)));
  }, [key, setSessionError, setSessionPanel, tab.tool, tab.sessionId]);
  /**
   * The window a background subagent opens into.
   *
   * A subagent is a session of its own in all three tools, so its work is nowhere in this
   * transcript; the row opens the record that does exist. The window belongs to the session, so
   * two tabs showing the same session cannot open two copies of it.
   */
  const openJob = useCallback(
    (job: SessionPanel["jobs"][number]) => {
      // The window opens at once, with the row's own words as its title and the record still on
      // its way: a slow read (a store being scanned, a subagent's file being written) otherwise
      // looked like a click that did nothing. `request` is what keeps a slow answer from an
      // earlier row from landing in this one.
      const request = openSessionJob(key, job);
      void native
        .chatJobView(tab.tool, tab.sessionId, job.id, job.childSessionId, job.kind)
        .then((view) => {
          commitSessionJob(key, request, job.id, view.text, false, view.pending === true);
        })
        // A store that cannot hand the record over says why in the same window: a click that does
        // nothing at all is the worst answer, and it is what this used to give.
        .catch((failure: unknown) => {
          commitSessionJob(key, request, job.id, String(failure), true);
        });
    },
    [commitSessionJob, key, openSessionJob, tab.sessionId, tab.tool],
  );
  /**
   * Read the open window's record again while it is open.
   *
   * A subagent writes its conversation as it goes, and a row is opened while it is still running:
   * the first read can land before the reply exists, and a window that never reads again shows the
   * task alone until it is closed and reopened. Re-reading is what makes it a live view - and a
   * read that fails keeps what is on screen rather than replacing it with the error.
   */
  const openJobRef = jobView === null ? null : jobView.job;
  useEffect(() => {
    // A window on a hidden pane is not being read, and a subagent's transcript can be megabytes.
    if (openJobRef === null || !visible) return;
    const job = openJobRef;
    let cancelled = false;
    const timer = window.setInterval(() => {
      void native
        .chatJobView(tab.tool, tab.sessionId, job.id, job.childSessionId, job.kind)
        .then((view) => {
          if (cancelled) return;
          refreshSessionJob(key, job.id, view.text, view.pending === true);
        })
        .catch(() => undefined);
    }, 1_500);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
    // The window is re-read for as long as it shows this job. The job itself is the dependency,
    // not the whole view: the text changes on every read, and depending on it would restart the
    // timer each time.
  }, [key, openJobRef, refreshSessionJob, visible, tab.sessionId, tab.tool]);
  const jobCloseRef = useRef<HTMLButtonElement | null>(null);
  const jobOpenId = jobView === null ? null : jobView.job.id;
  useEffect(() => {
    if (jobOpenId === null) return;
    // The window takes the keyboard while it is up and gives it back when it closes: Escape is
    // the way out, and a reader who closed it lands where they were, not at the top of the page.
    const before = document.activeElement as HTMLElement | null;
    jobCloseRef.current?.focus();
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeSessionJob(key);
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      before?.focus?.();
    };
  }, [closeSessionJob, jobOpenId, key]);
  /**
   * Words a recall put back in the box.
   *
   * A stamp travels with them so the same message recalled twice is restored twice: the box is a
   * value, not an event, and two identical strings would otherwise read as one.
   */
  const [restore, setRestore] = useState<{ text: string; at: number } | undefined>(undefined);
  /**
   * What the composer's running-jobs strip shows.
   *
   * One record, read from the store: opencode's job table, claude's transcript, pi's session file.
   * A row was also built from the turn's unanswered tool calls, and that was wrong twice over -
   * the call is answered at once and the work goes on, so the row outlived its own truth, and its
   * id is a block id rather than a job, which is why clicking it reported that the store had no
   * record to open. Every one of the three tools writes the work down; the strip reads that.
   */
  const jobsPanel = useMemo((): SessionPanel | null => {
    const jobs = (panel?.jobs ?? []).filter((job) => !stoppedTasks.includes(job.id));
    if (panel === null && jobs.length === 0) return null;
    return { jobs };
  }, [panel, stoppedTasks]);
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    // A session with no background work does not need reading every four seconds: nothing is
    // running, so the next job can only appear with the next turn, and a turn that ends asks
    // once anyway (the effect below). A session that has work - shells, subagents - keeps the
    // fast poll, because a shell finishing writes nothing this pane subscribes to.
    const hasJobs = (jobsPanel?.jobs.length ?? 0) > 0;
    const period = hasJobs ? 4000 : 8000;
    const load = () => {
      void native
        .agentPanel(tab.tool, tab.sessionId)
        .then((next) => {
          if (cancelled) return;
          setSessionPanel(key, next);
        })
        // The rows on screen stay: a read that failed says nothing about the work it could not
        // see. What it does say is put beside them.
        .catch((failure: unknown) => {
          if (!cancelled) setSessionError(key, String(failure));
        });
    };
    load();
    const timer = window.setInterval(load, period);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [jobsPanel, key, setSessionError, setSessionPanel, visible, tab.tool, tab.sessionId]);

  // A turn that just ended may have started or finished work: ask once more, without waiting. A
  // hidden pane asks nothing - the four-second poll covers it when the reader comes back.
  useEffect(() => {
    if (live.running || !visible) return;
    void native
      .agentPanel(tab.tool, tab.sessionId)
      .then((next) => {
        setSessionPanel(key, next);
      })
      .catch((failure: unknown) => setSessionError(key, String(failure)));
  }, [key, live.running, setSessionError, setSessionPanel, visible, tab.tool, tab.sessionId]);

  /**
   * Send one message into the session.
   *
   * The block for it is added only after the service has accepted it, so a send that failed leaves
   * the transcript alone; the store's own copy replaces it on the next read.
   */
  const send = useCallback(
    async (text: string, attachments: Attachment[]) => {
      pinnedQuestionRef.current = null;
      if (tab.tool === "codex") {
        if (!tab.cwd) throw new Error(t("chat.cwdUnknown"));
        await native.codexSend(tab.sessionId, tab.cwd, text, attachments);
        setStopped(false);
        setError(null);
        setLive((current) => current.blocks.some((block) => block.id.startsWith("live:codex:") && block.role === "user" && block.text === text)
          ? current
          : { ...current, blocks: [...current.blocks, optimisticUser(text, Date.now())] });
        return;
      }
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
      if (tab.tool === "pi") {
        if (tab.cwd === undefined) throw new Error(t("chat.cwdUnknown"));
        await native.piSend(tab.sessionId, tab.cwd, text, attachments);
        // Pi records a queued message only when the current turn ends, so show it now - unless
        // its own echo already arrived while this call was in flight, which happens whenever the
        // agent is idle. Appending unconditionally is what drew the message twice.
        setLive((current) => {
          // A recalled message is no longer on screen, so it cannot be the echo of this send; the
          // old copy has the same words, and counting it left a recall-and-resend with no bubble
          // at all until pi got round to recording the message.
          const already = current.blocks.some(
            (block) =>
              block.role === "user" && block.text === text && !isRecalled(recalled, block),
          );
          return already
            ? current
            : {
                ...current,
                blocks: [...current.blocks, optimisticUser(text, Date.now())],
              };
        });
        return;
      }
      if (tab.tool === "dsh") {
        if (tab.cwd === undefined) throw new Error(t("chat.cwdUnknown"));
        // The first interactive action attaches the runtime; the transcript itself never did.
        await native.dshOpen(tab.sessionId);
        await native.dshSend(tab.sessionId, text, attachments);
        setStopped(false);
        // dsh's `session/query` receipt means the server accepted the prompt, not that the turn
        // ended. The pane's Stop button and turn clock hang off `running`, so mark the turn in
        // flight here, as claude's branch does; the runtime's first `session.status` (running or
        // idle) corrects it, and `dsh://exit` clears it.
        setLive((current) => {
          const already = current.blocks.some(
            (block) => block.role === "user" && block.text === text && !isRecalled(recalled, block),
          );
          return already
            ? { ...current, running: true }
            : { ...current, running: true, blocks: [...current.blocks, optimisticUser(text, Date.now())] };
        });
        return;
      }
      if (tab.tool === "zcode") {
        if (tab.cwd === undefined) throw new Error(t("chat.cwdUnknown"));
        // The first interactive action attaches the runtime; the transcript itself never did.
        await native.zcodeOpen(tab.sessionId);
        await native.zcodeSend(tab.sessionId, text);
        setStopped(false);
        // The command's ACK is the command's verdict, not the end of the turn. `running` hangs
        // off the turn clock and Stop button; the runtime's state patches correct it, and
        // `zcode://exit` clears it.
        setLive((current) => {
          const already = current.blocks.some(
            (block) => block.role === "user" && block.text === text && !isRecalled(recalled, block),
          );
          return already
            ? { ...current, running: true }
            : { ...current, running: true, blocks: [...current.blocks, optimisticUser(text, Date.now())] };
        });
        return;
      } else {
        await native.chatSend(tab.sessionId, text, attachments);
      }
      setLive((current) => ({
        ...current,
        blocks: [...current.blocks, optimisticUser(text, Date.now())],
      }));
    },
    [recalled, tab.cwd, tab.sessionId, tab.tool, t],
  );

  const stop = useCallback(async () => {
    if (tab.tool === "codex") {
      await native.codexInterrupt(tab.sessionId);
      setStopped(true);
      return;
    }
    // claude's stop is a process kill; the session stays resumable, so nothing is lost.
    if (tab.tool === "claude") {
      await native.claudeStop(tab.sessionId);
      setStopped(true);
      return;
    }
    // Pi owns its turn in an RPC process, not in the opencode service. Sending its UUID to
    // `chat_interrupt` is what produced "Expected a string starting with \"ses\"" and left the
    // turn running; the RPC abort is the only stop that process understands.
    if (tab.tool === "pi") {
      await native.piAbort(tab.sessionId);
      setStopped(true);
      return;
    }
    if (tab.tool === "dsh") {
      // There is no cancel RPC: the turn ends when this tab's runtime does, and an uncommitted
      // answer is lost with it. The transcript re-reads once the process is gone.
      await native.dshStop(tab.sessionId);
      setStopped(true);
      return;
    }
    if (tab.tool === "zcode") {
      // zcode's stop is a command: the turn ends and the runtime stays for the next message.
      await native.zcodeStop(tab.sessionId);
      setStopped(true);
      return;
    }
    await native.chatInterrupt(tab.sessionId);
  }, [tab.tool, tab.sessionId]);

  /** Stop one of the jobs the panel lists, then read the panel again so the chip goes away. */
  const cancelJob = useCallback(
    (job: SessionPanel["jobs"][number]) => {
      if (job.cancel === "job") {
        void native
          .chatCancelJob(job.id)
          .then(() => reloadPanel())
          .catch((failure: unknown) => setSessionError(key, String(failure)));
        return;
      }
      if (job.cancel === "task") {
        // A `stop_task` is a control request, not a tool call: the CLI writes no `TaskStop` line
        // for it, so the row is ended here rather than waiting for a record that never comes. It
        // is ended *after* the CLI accepted it - hiding a row on a request that failed is how a
        // task the reader thought they had stopped keeps running.
        void native
          .claudeStopTask(tab.sessionId, job.id)
          .then(() => {
            stopSessionTask(key, job.id);
            reloadPanel();
          })
          .catch((failure: unknown) => setSessionError(key, String(failure)));
        return;
      }
      if (job.cancel === "pid") {
        void native
          .piKillProcess(tab.sessionId, Number(job.id))
          .then(() => {
            stopSessionTask(key, job.id);
            reloadPanel();
          })
          .catch((failure: unknown) => setSessionError(key, String(failure)));
        return;
      }
      // A tool call the session is still in has no handle of its own, so stopping the turn is
      // what ends it; the transcript then says what happened to it.
      void stop();
    },
    [key, reloadPanel, setSessionError, stop, stopSessionTask, tab.sessionId],
  );

  const replyClaude = useCallback(async (requestId: string, decision: "allow" | "deny", answers?: string[][]) => {
    const remove = () => setLive((current) => ({
      ...current,
      permissions: current.permissions.filter((item) => item.id !== requestId),
    }));
    try {
      await native.claudePermissionReply(tab.sessionId, requestId, decision, answers);
    } catch (failure) {
      if (String(failure).includes("no longer pending")) remove();
      throw failure;
    }
    remove();
  }, [tab.sessionId]);

  const replyPermission = useCallback(
    async (
      requestId: string,
      decision: "once" | "always" | "reject" | "allow" | "deny",
    ) => {
      if (tab.tool === "claude") {
        if (decision !== "allow" && decision !== "deny") return;
        await replyClaude(requestId, decision);
        return;
      }
      if (tab.tool === "codex") {
        if (decision === "allow" || decision === "deny") return;
        await native.codexPermissionReply(tab.sessionId, requestId, decision);
        setLive((current) => ({ ...current, permissions: current.permissions.filter((request) => request.id !== requestId) }));
        return;
      }
      if (tab.tool === "dsh") {
        // dsh's approval wire has the same two answers as claude's card: `allowed-once` grants the
        // call and `rejected` refuses it. There is no "every one after this" to send.
        const outcome = decision === "allow" || decision === "once"
          ? "once"
          : decision === "deny" || decision === "reject"
            ? "reject"
            : null;
        if (outcome === null) return;
        await native.dshPermissionReply(tab.sessionId, requestId, outcome);
        setLive((current) => ({
          ...current,
          permissions: current.permissions.filter((request) => request.id !== requestId),
        }));
        return;
      }
      if (tab.tool === "zcode") {
        // zcode's card is an interaction answered by the option the pane's decision maps to:
        // `allow`/`once` grants the call once, `deny`/`reject` refuses it.
        await native.zcodeResolveInteraction(tab.sessionId, requestId, decision);
        setLive((current) => ({
          ...current,
          permissions: current.permissions.filter((request) => request.id !== requestId),
        }));
        return;
      }
      if (decision === "allow" || decision === "deny") return;
      await native.chatPermissionReply(tab.sessionId, requestId, decision);
    },
    [replyClaude, tab.sessionId, tab.tool],
  );

  const replyPiDialog = useCallback(async (requestId: string, response: { value?: string; confirmed?: boolean; cancelled?: boolean }) => {
    const remove = () => setLive((current) => ({
      ...current,
      permissions: current.permissions.filter((item) => item.id !== requestId),
    }));
    try {
      await native.piExtensionReply(tab.sessionId, requestId, response);
    } catch (failure) {
      if (String(failure).includes("no longer pending")) remove();
      throw failure;
    }
    remove();
  }, [tab.sessionId]);

  const replyDshQuestion = useCallback(
    async (requestId: string, answer: QuestionAnswer, cancelled = false) => {
      const remove = () =>
        setLive((current) => ({
          ...current,
          permissions: current.permissions.filter((item) => item.id !== requestId),
        }));
      try {
        if (cancelled) await native.dshCancelQuestion(tab.sessionId, requestId);
        else await native.dshAnswerQuestion(tab.sessionId, requestId, answer);
      } catch (failure) {
        // The runtime stopped waiting: the card goes, and the reader sees why the answer did nothing.
        if (String(failure).includes("不再等")) remove();
        throw failure;
      }
      remove();
    },
    [tab.sessionId],
  );

  useEffect(() => {
    const timers = live.permissions.flatMap((request) =>
      request.timeoutMs === undefined || request.receivedAt === undefined ? [] : [
        window.setTimeout(() => setLive((current) => ({
          ...current,
          permissions: current.permissions.filter((item) => item.id !== request.id),
        })), Math.max(0, request.receivedAt + request.timeoutMs - Date.now())),
      ],
    );
    return () => {
      for (const timer of timers) window.clearTimeout(timer);
    };
  }, [live.permissions]);

  /**
   * The requests the permission cards draw.
   *
   * pi's and codex's question dialogs have their own cards, and claude's question tool has the
   * question card; a fresh filtered array per render would defeat the memo on the cards.
   */
  const permissionRequests = useMemo(
    () =>
      live.permissions.filter(
        (request) =>
          tab.tool !== "pi" &&
          request.action !== "item/tool/requestUserInput" &&
          (tab.tool !== "claude" || request.action !== CLAUDE_QUESTION_TOOL) &&
          (tab.tool !== "dsh" || request.action !== "user-question/ask"),
      ),
    [live.permissions, tab.tool],
  );

  const prompts = useMemo(() => tab.tool === "pi" ? live.permissions.flatMap((request) => {
    const form = piQuestionForm(request);
    return form ? [form] : [];
  }) : tab.tool === "codex" ? live.permissions.flatMap((request) => {
    const form = codexQuestionForm(request);
    return form ? [form] : [];
  }) : tab.tool === "dsh" ? live.permissions.flatMap((request) => {
    const fields = request.action === "user-question/ask" ? dshQuestionFields(request.input) : [];
    return fields.length > 0 ? [{ id: request.id, title: "", fields }] : [];
  }) : tab.tool !== "claude" ? forms : live.permissions
    .filter((request) => request.action === CLAUDE_QUESTION_TOOL)
    .map((request) => ({ id: request.id, title: "", fields: claudeFields(request.input) })),
    [forms, live.permissions, tab.tool]);

  const replyQuestion = async (form: SessionForm, answer: QuestionAnswer | null) => {
    const submittedAt = Date.now();
    if (tab.tool === "pi") {
      // A held `ask_user` call answers several questions at once, in the order it asked them.
      if (form.id.startsWith("ask:")) {
        const answers = answer === null ? [] : form.fields.map(({ key }) => {
          const value = answer[key];
          return typeof value === "boolean" ? String(value) : String(value ?? "");
        });
        await native.piAnswerAsk(tab.sessionId, answers);
        // The card is gone once it has been answered: the call it was drawn for is complete, and
        // leaving it up would let the reader submit into a call that no longer holds questions.
        setLive((current) => ({
          ...current,
          permissions: current.permissions.filter((item) => item.id !== form.id),
        }));
      } else {
        let response: { value?: string; confirmed?: boolean; cancelled?: boolean };
        if (answer === null) {
          response = { cancelled: true };
        } else {
          const value = answer["0"];
          if (typeof value === "boolean") response = { confirmed: value };
          else if (typeof value === "string") response = { value };
          else throw new Error(t("chat.questionUnsupported"));
        }
        await replyPiDialog(form.id, response);
      }
    } else if (tab.tool === "codex") {
      const remove = () => setLive((current) => ({ ...current, permissions: current.permissions.filter((request) => request.id !== form.id) }));
      try {
        await native.codexPermissionReply(tab.sessionId, form.id, answer === null ? "reject" : "once", answer);
      } catch (failure) {
        if (String(failure).includes("no longer pending")) remove();
        throw failure;
      }
      remove();
    } else if (tab.tool === "dsh") {
      // The card's answer batch is keyed by the server's question ids, which are the field keys;
      // skipping the card is the server's own `{ cancelled: true }`, never an answer.
      if (answer === null) await replyDshQuestion(form.id, {}, true);
      else await replyDshQuestion(form.id, answer);
    } else if (tab.tool === "claude") {
      const answers = answer === null ? undefined : form.fields.map(({ key }) => {
        const value = answer[key];
        return Array.isArray(value) ? value : typeof value === "string" ? [value] : [];
      });
      await replyClaude(form.id, answer === null ? "deny" : "allow", answers);
    } else {
      try {
        await native.chatFormReply(tab.sessionId, form.id, answer);
      } catch (failure) {
        // The agent may have withdrawn the form. Reconcile with the authoritative list;
        // a transient reply failure must not discard a form that is still pending.
        refreshForms();
        throw failure;
      }
      setForms((current) => current.filter(({ id }) => id !== form.id));
      refreshForms();
    }
    if (answer !== null && !form.fields.some((field) => field.type === "string" && field.secret)) {
      const receipt = questionReceipt(form, answer, submittedAt);
      setReceipts((current) => current.some(({ id }) => id === receipt.id) ? current : [...current, receipt]);
    }
  };

  const loadOlder = useCallback(() => {
    if (inFlight.current || !hasMore || nextCursor === null) return;
    const el = scrollRef.current;
    const first = virtualizer.getVirtualItems()[0];
    // A folded run can grow when older blocks arrive, so anchor to a stable block.
    let anchorId: string | null = null;
    if (first) {
      for (let index = first.index; index < items.length; index += 1) {
        const item = items[index];
        if (item?.kind === "block") {
          anchorId = item.key;
          break;
        }
      }
    }
    anchor.current =
      !stick.current && el && first && anchorId !== null
        ? { id: anchorId, within: Math.max(0, el.scrollTop - first.start) }
        : null;
    inFlight.current = true;
    void readPage(nextCursor)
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
  }, [hasMore, items, nextCursor, readPage, virtualizer]);

  // A short page offers no scroll gesture to ask for the page above.
  useEffect(() => {
    if (!visible || reading || !hasMore || inFlight.current) return;
    const el = scrollRef.current;
    if (el === null) return;
    if (el.scrollHeight <= el.clientHeight + LOAD_MORE_PX) loadOlder();
  }, [visible, reading, hasMore, loadOlder]);

  const onScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const stuck = shouldStickToBottom(
      el.scrollTop,
      el.scrollHeight,
      el.clientHeight,
    );
    stick.current = stuck;
    // Only when it changes: a scroll is one gesture, and re-rendering the whole pane on every
    // frame of it would cost more than the button saves.
    setAway((current) => (current === !stuck ? current : !stuck));
    syncActiveQuestion();
    if (el.scrollTop < LOAD_MORE_PX) loadOlder();
  }, [loadOlder, syncActiveQuestion]);

  /** Put the newest line back on screen, which is what the button under the transcript asks for. */
  const toLatest = useCallback(() => {
    pinnedQuestionRef.current = null;
    stick.current = true;
    setAway(false);
    if (items.length > 0) {
      virtualizer.scrollToIndex(items.length - 1, { align: "end" });
    }
    if (questions.length > 0) {
      setActiveLine(questions.length - 1);
    }
  }, [items.length, questions.length, virtualizer]);

  useLayoutEffect(() => {
    if (items.length === 0) return;
    const last = items.length - 1;
    if (!landed.current) {
      landed.current = true;
      virtualizer.scrollToIndex(last, { align: "end" });
      const el = scrollRef.current;
      if (el) {
        // Correct the first landing after the visible rows have been measured.
        requestAnimationFrame(() => {
          el.scrollTop = el.scrollHeight;
        });
      }
      return;
    }
    const held = anchor.current;
    if (held) {
      anchor.current = null;
      const index = items.findIndex((item) => item.key === held.id);
      if (index >= 0) {
        const offset = virtualizer.getOffsetForIndex(index, "start");
        if (offset) {
          virtualizer.scrollToOffset(Math.max(0, offset[0] + held.within), {
            align: "start",
          });
        }
        return;
      }
      if (tab.tool === "pi") return;
    }
    if (stick.current) {
      virtualizer.scrollToIndex(last, { align: "end" });
      // The turn's clock sits under the last row rather than inside the virtual list, so
      // scrolling to the last index leaves it below the fold - under the composer.
      const el = scrollRef.current;
      if (el) requestAnimationFrame(() => { el.scrollTop = el.scrollHeight; });
    }
  }, [items, virtualizer, tab.tool]);

  // The clock appearing is not a new row, so the list does not move for it: the reader who is at
  // the bottom has to be taken to the bottom again, or the line shows up cut off.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the effect reads no value from these; it re-runs when they change, which is the point - a new clock or a settled stat changes the height under the fold
  useEffect(() => {
    if (!stick.current) return;
    const el = scrollRef.current;
    if (el) requestAnimationFrame(() => { el.scrollTop = el.scrollHeight; });
  }, [live.running, turnStats]);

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
  const unavailable = (tab.tool === "pi" || tab.tool === "codex") && tab.cwd === undefined ? t("chat.cwdUnknown") : tab.tool === "zcode" && zcodeRefusal !== null ? zcodeRefusal : claudeUnavailable;

  /**
   * Tell the app the terminal behind this pane is stale.
   *
   * One callback for the pane's life: the settings strip is memoised, and a fresh arrow on every
   * render would re-render it (and the composer holding it) on every streaming delta.
   */
  const onTerminalStale = useCallback(() => storeMovedRef.current(), []);
  /**
   * The settings strip, as an element.
   *
   * Memoised with the composer around it: rebuilt only when one of its own inputs changes, so a
   * streaming answer does not re-render the model/effort pickers on every delta.
   */
  const settingsElement = useMemo(
    () => (
      <SessionSettings
        tool={tab.tool}
        sessionId={tab.sessionId}
        cwd={tab.cwd}
        reported={live.model}
        piSettings={piSettings}
        piStateVersion={piStateVersion}
        codexStateVersion={codexStateVersion}
        visible={visible}
        running={live.running}
        // The app restarts the terminal behind the transcript, where nobody is watching it.
        onTerminalStale={onTerminalStale}
      />
    ),
    [
      codexStateVersion,
      live.model,
      live.running,
      onTerminalStale,
      piSettings,
      piStateVersion,
      tab.cwd,
      tab.sessionId,
      tab.tool,
      visible,
    ],
  );

  return (
    <div
      // The shared terminal canvas sits outside this container, so a transparent pane leaks TUI pixels.
      className="flex h-full min-h-0 flex-col bg-background"
      style={{ fontFamily: terminalFont.fontFamily, "--font-mono": terminalFont.fontFamily } as CSSProperties}
    >
      <div className="relative min-h-0 flex-1">
        <div
          ref={scrollRef}
          onScroll={onScroll}
          data-chat-transcript=""
          className={cn(
            "verta-doc-scroll h-full overflow-y-auto py-3",
            hasQuestions ? "pl-8 pr-4" : "px-4",
          )}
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
        ) : null}
        {blocks.length === 0 ? error ? null : (
          <p className="text-xs text-muted-foreground">
            {reading ? t("chat.opening") : t("chat.empty")}
          </p>
        ) : (
          <div
            className="relative w-full"
            style={{ height: virtualizer.getTotalSize() }}
          >
            {virtualizer.getVirtualItems().map((entry) => {
              const item = items[entry.index];
              if (!item) return null;
              const line = turnLines.get(entry.index);
              return (
                <div
                  key={entry.key}
                  data-index={entry.index}
                  ref={virtualizer.measureElement}
                  className="absolute inset-x-0 top-0"
                  style={{ transform: `translateY(${entry.start}px)` }}
                >
                  {item.kind === "machinery" ? (
                    <MachinerySummary
                      tools={item.tools}
                      thoughts={item.thoughts}
                      open={openKeys.has(item.key)}
                      onToggle={() => toggleRun(item.key)}
                    >
                      {item.blocks.map((block) => (
                        <BlockView
                          key={block.id}
                          source={blockSource}
                          block={block}
                          density="collapsed"
                          running={live.running}
                          onRecall={canRecall(tab.tool) ? recall : undefined}
                        />
                      ))}
                    </MachinerySummary>
                  ) : (
                    <BlockView
                      source={blockSource}
                      block={item.block}
                      density={density}
                      running={live.running}
                      onRecall={canRecall(tab.tool) ? recall : undefined}
                    />
                  )}
                  {/* What this turn came to, under the answer it belongs to. It is drawn like a
                      folded thought - the same size and colour - because it is the same kind of
                      aside: what the agent was doing, not what it said. The copy of the answer
                      sits at its left, where the reader reaches for it after reading the turn. */}
                  {line === undefined ? null : (
                    <p
                      data-chat-turn-stat=""
                      className="flex items-center gap-1.5 pt-1 pb-2 text-[11px] font-semibold text-muted-foreground"
                    >
                      {line.answer === "" ? null : <TurnCopy text={line.answer} />}
                      <span>{turnLineText(line.turn)}</span>
                    </p>
                  )}
                </div>
              );
            })}
          </div>
        )}
        {/* The turn that is running: what it is doing now, and for how long. The line for a turn
            that has ended sits under its own answer, in the list above. */}
        {blocks.length > 0 && live.running ? (
          <TurnClock startedAt={turnStart.current} brewing={brewing.current} />
        ) : null}
        {stopped ? (
          <p data-chat-stopped="" className="pt-1 pb-2 text-[10px] text-muted-foreground">
            {t("chat.stopped")}
          </p>
        ) : null}
        <PermissionCards
          requests={permissionRequests}
          answers={tab.tool === "claude" || tab.tool === "dsh" || tab.tool === "zcode" ? "two" : "three"}
          onReply={replyPermission}
        />
        </div>
        </div>
        {hasQuestions ? (
          <QuestionRail
            questions={questions}
            activeLine={activeLine}
            onJump={jumpToQuestion}
          />
        ) : null}
        {away ? (
          <button
            type="button"
            data-chat-to-latest=""
            title={t("chat.toLatest")}
            aria-label={t("chat.toLatest")}
            onClick={toLatest}
            className="absolute bottom-3 left-1/2 z-10 grid size-7 -translate-x-1/2 place-items-center rounded-full border border-border/70 bg-card/90 text-muted-foreground shadow-sm hover:text-foreground"
          >
            <HugeiconsIcon icon={ArrowDown01Icon} size={14} strokeWidth={2} />
          </button>
        ) : null}
      </div>
      {prompts.length > 0 ? (
        <div className="verta-doc-scroll mx-auto grid max-h-[45%] w-full max-w-3xl shrink-0 gap-2 overflow-y-auto px-4 pt-2">
          {prompts.map((form) => (
            <QuestionCard
              key={form.id}
              form={form}
              onReply={(answer) => replyQuestion(form, answer)}
            />
          ))}
        </div>
      ) : null}
      {/* What a background subagent did, floating over the transcript: its record is a session of
          its own, so reading it here beats switching tabs to find it. */}
      {jobView === null ? null : (
        <div
          data-chat-job-window=""
          // A window over the pane is a dialog: it says so, it is modal, and it is named by the
          // row it was opened from.
          role="dialog"
          aria-modal="true"
          aria-label={jobView.title}
          className="fixed inset-0 z-50 flex items-center justify-center p-6"
        >
          {/* The backdrop is the control that closes: the card itself stays a plain surface. */}
          <button
            type="button"
            title={t("chat.jobClose")}
            aria-label={t("chat.jobClose")}
            onClick={() => closeSessionJob(key)}
            className="absolute inset-0 cursor-default bg-black/40"
          />
          {/* No wider than the transcript's own column: the window explains a row of it, and one
              that reached past the pane read as a different surface. */}
          <div className="relative flex max-h-[85vh] w-full max-w-3xl flex-col overflow-hidden rounded-xl border border-border bg-card shadow-2xl">
            <div className="flex shrink-0 items-center gap-2 border-b border-border/70 px-3 py-2">
              <span className="min-w-0 flex-1 truncate font-mono text-[12px]">{jobView.title}</span>
              <button
                ref={jobCloseRef}
                type="button"
                title={t("chat.jobClose")}
                aria-label={t("chat.jobClose")}
                onClick={() => closeSessionJob(key)}
                className="shrink-0 rounded px-1.5 text-muted-foreground hover:bg-accent hover:text-foreground"
              >
                ×
              </button>
            </div>
            {/* The wheel scrolls the record itself, and the page behind it stays put: a long
                subagent transcript is read here, not scrolled through the transcript underneath. */}
            <pre className="verta-doc-scroll min-h-0 flex-1 overflow-auto overscroll-contain whitespace-pre-wrap px-3 py-2 font-mono text-[11px] leading-relaxed text-foreground/90">
              {jobView.loading
                ? [jobView.text.trim(), t("chat.jobLoading")].filter(Boolean).join("\n\n")
                : jobView.failed
                  ? t("chat.jobFailed", { reason: jobView.text })
                  : jobView.text}
            </pre>
          </div>
        </div>
      )}
      <Composer
        tool={tab.tool}
        sessionId={tab.sessionId}
        tabId={tab.id}
        // opencode's job table and claude's background tasks are read from disk; a tool call that
        // has not answered yet is running work in the transcript itself.
        panel={jobsPanel}
        panelError={panelError}
        visible={visible}
        restore={restore}
        onSend={unavailable === null ? send : undefined}
        onStop={live.running ? stop : undefined}
        unavailable={unavailable}
        // zcode's attachment upload needs SHA-256, which this build has no crate for; v1 sends
        // text only and the button is off until the upload lands.
        attachmentsDisabled={tab.tool === "zcode"}
        onCancelJob={cancelJob}
        onOpenJob={openJob}
        // Inside the box, on its own row: what the next turn runs with belongs with the message
        // about to be sent, not in the header above the transcript.
        settings={settingsElement}
      />
    </div>
  );
}

/** The copy of one turn's answer, at the left of the line that says what the turn cost. */
function TurnCopy({ text }: { text: string }) {
  const t = useT();
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      data-chat-copy=""
      title={copied ? t("chat.copied") : t("chat.copy")}
      aria-label={copied ? t("chat.copied") : t("chat.copy")}
      onClick={() => {
        void copyToClipboard(text).then(
          () => {
            setCopied(true);
            window.setTimeout(() => setCopied(false), 1500);
          },
          // A clipboard the webview refuses loses the copy, not the text.
          () => undefined,
        );
      }}
      className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
    >
      <HugeiconsIcon
        icon={copied ? Tick02Icon : Copy01Icon}
        size={12}
        strokeWidth={1.75}
      />
    </button>
  );
}
