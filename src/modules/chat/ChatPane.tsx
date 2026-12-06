import { useVirtualizer } from "@tanstack/react-virtual";
import { ArrowDown01Icon } from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { listen } from "@tauri-apps/api/event";
import { type Attachment, type ConversationBlock, type ConversationPage, native, type QuestionAnswer, type SessionForm, type SessionPanel } from "@/lib/native";
import { cn } from "@/lib/utils";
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
import { BlockView, MachinerySummary } from "./BlockView";
import { ChatViewToggle } from "./components/ChatViewToggle";
import { Composer } from "./Composer";
import { QuestionCard } from "./QuestionCard";
import { QuestionRail } from "./QuestionRail";
import { PermissionCards } from "./PermissionCards";
import { SessionSettings } from "./SessionSettings";
import { applyClaudeLine, applyEvent, applyPiRecord, emptyLive, type LiveState, readChatEvent } from "./lib/live";
import { useChatActivityStore } from "./lib/activity";
import { loadDensity, nextDensity, saveDensity, transcriptItems, userQuestions, type Density } from "./lib/density";
import { optimisticUser } from "./lib/optimistic";
import { mergeOlder, readRecentHistory, shouldStickToBottom } from "./lib/paging";
import { resolveActiveQuestionLine } from "./lib/questionRail";
import { isRecalled, loadRecalled, rememberRecalled, type Recall, turnOf } from "./lib/recall";
import { CLAUDE_QUESTION_TOOL, claudeFields, piQuestionForm, questionReceipt } from "./lib/questions";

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
  /** Switch this tab between its transcript and its terminal. */
  onToggleView: () => void;
  /** True while a reply streams; the terminal view must not be opened over it. */
  streaming: boolean;
  /**
   * Reports the same streaming turn upward.
   *
   * The switch lives outside this pane, and it has to refuse while a reply is in flight: the
   * transcript is being written, and the terminal layer would cover the one thing that moves.
   */
  onStreamingChange: (streaming: boolean) => void;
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
  onToggleView,
  onStreamingChange,
}: Props) {
  const t = useT();
  const terminalFont = useTerminalFont();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [live, setLive] = useState<LiveState>(() => emptyLive([]));
  const [forms, setForms] = useState<SessionForm[]>([]);
  const [piSettings, setPiSettings] = useState<ConversationPage["piSettings"]>();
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
  /** A stop the reader asked for. The transcript has no such marker, so this screen owns it. */
  const [stopped, setStopped] = useState(false);
  /** Whether thoughts and tool calls are one grey line, gone, or opened. */
  const [density, setDensity] = useState<Density>(loadDensity);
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
  const [panel, setPanel] = useState<SessionPanel | null>(null);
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
    return merged;
  }, [live.blocks, receipts, recalled]);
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
  }, [tab.sessionId]);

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

  const recall = useCallback((block: ConversationBlock) => {
    // One message is one turn: its own words, and everything the agent wrote before the next
    // message from the reader. Taking the answer with the question is what "recall" means here.
    const turn = turnOf(blocks, block);
    setRecalled(rememberRecalled(tab.tool, tab.sessionId, turn));
    if (tab.tool === "pi" || tab.tool === "claude") {
      setLive((current) => ({ ...current, running: false }));
    }
    void native
      .chatRecall(tab.tool, tab.sessionId, turn.map((item) => item.id))
      .then(resync)
      .catch((failure: unknown) => setError(String(failure)));
  }, [blocks, resync, tab.sessionId, tab.tool]);

  // The first page. Deferred until the pane is shown: a chat tab restored at launch is not
  // worth a query on a store nobody has asked to see yet.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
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
  }, [visible, readPage]);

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
            current.running || current.permissions.length > 0
              ? { ...current, running: false, permissions: [] }
              : current,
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
    if (tab.tool === "pi") {
      if (!visible) return;
      keep(listen<{ sessionId: string; record: unknown }>("pi://event", (event) => {
        if (disposed || event.payload?.sessionId !== tab.sessionId) return;
        setLive((current) => applyPiRecord(current, event.payload.record));
      }));
      keep(listen<{ sessionId: string }>("pi://exit", (event) => {
        if (disposed || event.payload?.sessionId !== tab.sessionId) return;
        setLive((current) => ({ ...current, running: false, permissions: [] }));
        resync();
      }));
      return () => {
        disposed = true;
        for (const off of unlisten) off();
        void native.piClose(tab.sessionId).catch(() => undefined);
      };
    }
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
      if (!disposed) return native.chatWatch(tab.sessionId);
    }).catch(() => undefined);
    return () => {
      disposed = true;
      formRead.current += 1;
      window.clearTimeout(formRetry.current);
      for (const off of unlisten) off();
      void native.chatUnwatch(tab.sessionId).catch(() => undefined);
    };
  }, [tab.tool, tab.sessionId, visible, resync, refreshForms]);

  // A turn that has just ended: whatever it wrote is in the store now.
  useEffect(() => {
    if (wasRunning.current && !live.running) resync();
    wasRunning.current = live.running;
  }, [live.running, resync]);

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
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    const load = () => {
      void native
        .agentPanel(tab.tool, tab.sessionId)
        .then((next) => {
          if (!cancelled) setPanel(next);
        })
        .catch(() => {
          // A store that cannot be read leaves the strip as it was; the transcript already says
          // whatever it can say about the same session.
        });
    };
    load();
    const timer = window.setInterval(load, 4000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [visible, tab.tool, tab.sessionId]);

  // A turn that just ended may have started or finished work: ask once more, without waiting.
  useEffect(() => {
    if (live.running) return;
    void native
      .agentPanel(tab.tool, tab.sessionId)
      .then(setPanel)
      .catch(() => undefined);
  }, [live.running, tab.tool, tab.sessionId]);

  /**
   * Send one message into the session.
   *
   * The block for it is added only after the service has accepted it, so a send that failed leaves
   * the transcript alone; the store's own copy replaces it on the next read.
   */
  const send = useCallback(
    async (text: string, attachments: Attachment[]) => {
      pinnedQuestionRef.current = null;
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
        // Pi records a queued message only when the current turn ends, so show it now; the
        // later `message_end` settles this bubble rather than adding a second one.
        setLive((current) => ({
          ...current,
          blocks: [...current.blocks, optimisticUser(text, Date.now())],
        }));
        return;
      } else {
        await native.chatSend(tab.sessionId, text, attachments);
      }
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

  const replyClaude = useCallback(async (requestId: string, decision: "allow" | "deny", answers?: string[][]) => {
    await native.claudePermissionReply(tab.sessionId, requestId, decision, answers);
    setLive((current) => ({
      ...current,
      permissions: current.permissions.filter((item) => item.id !== requestId),
    }));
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

  const prompts = useMemo(() => tab.tool === "pi" ? live.permissions.flatMap((request) => {
    const form = piQuestionForm(request);
    return form ? [form] : [];
  }) : tab.tool !== "claude" ? forms : live.permissions
    .filter((request) => request.action === CLAUDE_QUESTION_TOOL)
    .map((request) => ({ id: request.id, title: "", fields: claudeFields(request.input) })),
    [forms, live.permissions, tab.tool]);

  const replyQuestion = async (form: SessionForm, answer: QuestionAnswer | null) => {
    const submittedAt = Date.now();
    if (tab.tool === "pi") {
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
    } else if (tab.tool === "claude") {
      const answers = answer === null ? undefined : form.fields.map(({ key }) => {
        const value = answer[key];
        return Array.isArray(value) ? value : typeof value === "string" ? [value] : [];
      });
      await replyClaude(form.id, answer === null ? "deny" : "allow", answers);
    } else {
      await native.chatFormReply(tab.sessionId, form.id, answer);
      setForms((current) => current.filter(({ id }) => id !== form.id));
      refreshForms();
    }
    if (answer !== null) {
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
    if (stick.current) virtualizer.scrollToIndex(last, { align: "end" });
  }, [items, virtualizer, tab.tool]);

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
  const unavailable = tab.tool === "pi" && tab.cwd === undefined ? t("chat.cwdUnknown") : claudeUnavailable;

  return (
    <div
      className="flex h-full min-h-0 flex-col"
      style={{ fontFamily: terminalFont.fontFamily, "--font-mono": terminalFont.fontFamily } as CSSProperties}
    >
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
        <div className="-mr-1">
          <ChatViewToggle view={tab.view ?? "chat"} onToggle={onToggleView} />
        </div>
      </div>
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
                          source={{ tool: tab.tool, sessionId: tab.sessionId }}
                          block={block}
                          density="collapsed"
                          running={live.running}
                          onRecall={recall}
                        />
                      ))}
                    </MachinerySummary>
                  ) : (
                    <BlockView
                      source={{ tool: tab.tool, sessionId: tab.sessionId }}
                      block={item.block}
                      density={density}
                      running={live.running}
                      onRecall={recall}
                    />
                  )}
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
          requests={live.permissions.filter((request) => tab.tool !== "pi" && (tab.tool !== "claude" || request.action !== CLAUDE_QUESTION_TOOL))}
          answers={tab.tool === "claude" ? "two" : "three"}
          onReply={replyPermission}
        />
        </div>
        </div>
        {hasQuestions ? (
          <QuestionRail
            questions={questions}
            activeLine={activeLine}
            onJump={(question) => {
              pinnedQuestionRef.current = question.key;
              stick.current = false;
              setAway(true);
              const clickedLine = questions.findIndex(
                (entry) => entry.key === question.key,
              );
              if (clickedLine >= 0) setActiveLine(clickedLine);
              virtualizer.scrollToIndex(question.index, { align: "start" });
            }}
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
      <Composer
        tool={tab.tool}
        sessionId={tab.sessionId}
        panel={panel}
        onSend={unavailable === null ? send : undefined}
        onStop={live.running ? stop : undefined}
        unavailable={unavailable}
        // Inside the box, on its own row: what the next turn runs with belongs with the message
        // about to be sent, not in the header above the transcript.
        settings={
          tab.tool === "claude" || tab.tool === "opencode" || tab.tool === "pi" ? (
            <SessionSettings
              tool={tab.tool}
              sessionId={tab.sessionId}
              cwd={tab.cwd}
              reported={live.model}
              piSettings={piSettings}
              visible={visible}
              running={live.running}
            />
          ) : undefined
        }
      />
    </div>
  );
}
