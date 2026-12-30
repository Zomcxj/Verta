import { coverRuleFor } from "@/app/coverRule";
import { useAgentAttentionFlash } from "@/app/hooks/useAgentAttentionFlash";
import { useAgentNotifications } from "@/app/hooks/useAgentNotifications";
import { useAgentStateJudge } from "@/app/hooks/useAgentStateJudge";
import { useShellEdges } from "@/app/hooks/useShellEdges";
import { useTrayStateDot } from "@/app/hooks/useTrayStateDot";
import { RunCommandProvider } from "@/components/chat-code";
import { FloatingScrim } from "@/components/ui/floating-scrim";
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable";
import { Toaster } from "@/components/ui/sonner";
import { TooltipProvider } from "@/components/ui/tooltip";
import {
  consumeLaunchFiles,
  consumeLaunchHandoff,
  didLaunchWithDir,
  getLaunchDir,
} from "@/lib/launchDir";
import { native, type WireScreenshotSaved } from "@/lib/native";
import { IS_MAC } from "@/lib/platform";
import { boxDelta, boxLine, takeBox } from "@/modules/chat/lib/composerBridge";
import { codexHoldsLeaf, codexPanelOwnsWriter, switchCodexToCli, switchCodexToPanel } from "@/modules/chat/lib/codexWriter";
import { quoteShellArg } from "@/lib/shellQuote";
import { useZoom } from "@/lib/useZoom";
import { isMarkdownPath } from "@/lib/utils";
import {
  CommandPalette,
  createCommandItems,
  type OpenFileTarget,
  type PaletteInitialMode,
} from "@/modules/command-palette";
import { useControlBridge } from "@/modules/control";
import {
  type EditorPaneHandle,
  NewEditorDialog,
  useApplyEditorFontFamily,
  useApplyEditorFontSize,
  useEditorFileSync,
} from "@/modules/editor";
import { FileExplorer, type FileExplorerHandle } from "@/modules/explorer";
import { folderSessionTarget } from "@/modules/explorer/lib/agentActions";
import type { GitHistorySearchHandle } from "@/modules/git-history";
import {
  Header,
  SearchInline,
  type SearchInlineHandle,
  type SearchTarget,
} from "@/modules/header";
import { canOpenInChat, canStartPanelSession, canUseTerminal, isChatTool, type ChatTool } from "@/modules/chat";
import { blockedReason, nextView } from "@/modules/chat/lib/viewMode";
import { useT } from "@/modules/i18n";
import type { AgentTool } from "@/modules/launcher";
import {
  type AgentSession,
  LauncherPanel,
  openTabForSession,
  planSessionOpen,
  planSessionResume,
  workspaceForSession,
} from "@/modules/launcher";
import { newSessionCommand } from "@/modules/launcher/lib/resumeCommand";
import { setLspNavigator } from "@/modules/lsp";
import type { PreviewPaneHandle } from "@/modules/preview";
import {
  type ProjectEntry,
  basename as projectBasename,
} from "@/modules/projects";
import { useGlobalScreenshotHotkey } from "@/modules/screenshot/useGlobalScreenshotHotkey";
import { openSettingsWindow } from "@/modules/settings/openSettingsWindow";
import { usePreferencesStore } from "@/modules/settings/preferences";
import { setShowHidden } from "@/modules/settings/store";
import {
  type ShortcutHandlers,
  type ShortcutId,
  shouldDisablePaneSwapShortcut,
  useGlobalShortcuts,
} from "@/modules/shortcuts";
import {
  RIGHT_MAX_WIDTH,
  RIGHT_MIN_WIDTH,
  SIDEBAR_MAX_WIDTH,
  SIDEBAR_MIN_WIDTH,
  SidebarRail,
  useRightPanel,
  useSidebarPanel,
} from "@/modules/sidebar";
import {
  repositoryTargetScope,
  SourceControlPanel,
  useRepositoryTargeting,
  useSourceControlContext,
} from "@/modules/source-control";
import { StatusBar } from "@/modules/statusbar";
import {
  type CloseTabsPlan,
  type PaneBearingTab,
  isPaneBearingTab,
  TabSwitcherHud,
  type TerminalChoice,
  useTabPersistence,
  useTabRestore,
  useTabSwitcher,
  useTabs,
  useWindowTitle,
  useWorkspaceCwd,
} from "@/modules/tabs";
import { tabAgentIcon } from "@/modules/tabs/lib/tabAgentIcon";
import {
  clearFocusedTerminal,
  disposeSession,
  findLeaf,
  findLeafCwd,
  hasLeaf,
  isTerminalSurfaceTarget,
  leafFrameCount,
  leafIds,
  leafOutputBytes,
  leafScreenTail,
  leafUsesAlternateScreen,
  ptyIdForLeaf,
  navigateFocusedBlocks,
  type PaneBounds,
  type TerminalPaneHandle,
  useAgentActivityStore,
  useTerminalFileDrop,
  whenLeafPaints,
  whenSessionReady,
  writeToSession,
} from "@/modules/terminal";
import { bindTerminalWindowFocus } from "@/modules/terminal/ghostty/renderScheduling";
import { subscribeWindowPresentation } from "@/modules/terminal/ghostty/windowPresentation";
import { launchLineDisplayed } from "@/modules/terminal/lib/launchLine";
import { decideCwd, rememberCwd } from "@/modules/terminal/lib/spelledCwd";
import { pasteIntoSession } from "@/modules/terminal/lib/terminalSessionApi";
import type { TerminalSearchController } from "@/modules/terminal/search/TerminalSearchController";
import {
  LivePageResizeBridge,
  ThemeProvider,
  useThemeFileEditing,
  WindowActivityBridge,
  WindowVibrancyBridge,
} from "@/modules/theme";
import { useWindowHidden } from "@/modules/theme/WindowActivityBridge";
import { UpdateNotice } from "@/modules/updater";
import {
  envForRoot,
  getWslHome,
  LOCAL_WORKSPACE,
  useWorkspaceEnvStore,
  type WorkspaceEnv,
  workspaceScopeKey,
} from "@/modules/workspace";
import { openUsageWindow } from "@/usage/openUsageWindow";
import { listen } from "@tauri-apps/api/event";
import { dirname, homeDir } from "@tauri-apps/api/path";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import { CloseDialogs } from "./components/CloseDialogs";
import {
  addSessionOpening,
  dropSessionOpening,
  type SessionOpeningStart,
  sessionOpeningAlive,
  sessionOpeningOnScreen,
} from "./components/sessionOpening";
import { WorkspaceInputBar } from "./components/WorkspaceInputBar";
import {
  type ProjectsSub,
  WorkspaceSurface,
} from "./components/WorkspaceSurface";
import { hasOpenPathTab, renamedPath } from "./hooks/tabCloseGuards";
import { useAppCloseGuard } from "./hooks/useAppCloseGuard";
import { useTabCloseGuards } from "./hooks/useTabCloseGuards";
import { useTray } from "./hooks/useTray";
import { useWorkspaceSwitcher } from "./hooks/useWorkspaceSwitcher";
import {
  noteSessionOpeningLifted,
  noteSessionOpeningShown,
  type SessionOpeningLift,
  type SessionOpeningWait,
  sessionOpeningLeaf,
} from "./sessionOpeningLog";

// Real-application benchmark driver (scripts/app-lab). `__VERTA_BENCH__` is the literal `false`
// in a normal build, so this is `null` and neither the import nor its chunk is emitted.
const BenchBridge = __VERTA_BENCH__
  ? lazy(() => import("@/bench/BenchBridge"))
  : null;

/** Session-opening overlay: lift it once the agent has taken the screen over. */
const AGENT_UI_POLL_MS = 120;
/**
 * The hard cap on the cover, for the case where the wait ends with the launch command still
 * displayed. Every rule in `coverRule.ts` refuses to fire while that line is on screen, so the wait
 * can legitimately run this long; at the cap it ends anyway and the caller lifts the cover, which is
 * the one path that can show the user a line typed on their behalf. It stays a cap because an agent
 * that never takes over must still hand the pane back.
 *
 * It was 30 s, and at 30 s it did exactly that: a slow agent was still holding its launch line on
 * the normal screen, and the cap lifted the cover onto the line every rule had just refused to
 * expose. The rule the reader set for this (2026-11-22) is that the cover lifts onto the agent's own
 * screen, never onto the command, so the clock is now only the last resort: a screen that has become
 * clean lifts through `timeout-no-command` (15 s) on any tick, and this cap exists solely for an
 * agent that never draws anything at all.
 */
const AGENT_UI_HARD_CAP_MS = 60_000;
/** Fallback: never cover the terminal forever when the wait is inconclusive.
 *
 * This is a separate timer from the wait above, so it has to outlast it: at 8.5s it lifted the
 * cover while the launch command was still on screen, which is the flicker the cover exists to
 * prevent. It now matches the hard cap, which is the longest the wait itself will ever take. */
const SESSION_OPENING_FALLBACK_MS = AGENT_UI_HARD_CAP_MS + 500;

/** @returns a promise that resolves after `ms` milliseconds. */
function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * Has the agent taken the screen away from the launch command? What we wait for is the
 * **screen**, not the process and not a byte count.
 *
 * The thing being hidden is the launch command, so the question is "is that line still
 * displayed?", and neither of the other two answers it:
 *
 * - a byte count is satisfied by a banner. pi paints its version, its key hints and a
 *   paragraph on the *normal* screen, several hundred bytes above nothing, while the
 *   command line is still sitting above them - measured on this machine, and the
 *   animation ended on exactly what it exists to hide. pi only takes the screen over a
 *   second or so later, and until it does the command is displayed;
 * - the shell's own "has a child process" query is not reliable for the agents this
 *   starts. Windows reports the parent of a process at creation time, and a launcher
 *   that exits immediately leaves its pid behind: measured here, opencode.exe was
 *   recorded as a child of a process that no longer existed, so the walk from the shell
 *   found no children while the agent was running. Depending on it made the cover lift
 *   early on some runs and late on others.
 *
 * So: the leaf has moved to the alternate screen (a separate buffer, so the shell's
 * scrollback - command included - stops being displayed), or the screen no longer shows
 * the command we wrote. Both are read from the leaf itself. The byte threshold stays as
 * a fallback for an agent that does neither, and everything is capped by the timeout:
 * the cover must not block the user forever.
 *
 * The counts only say when to look; what says the frame is there is the renderer's own
 * report (`whenLeafPaints`). Bytes move before the frame does, so lifting on a signal
 * alone can land on a pane that has not been painted since, and that frame is the
 * previous screen - the one with the command on it.
 */
/**
 * Paints, then re-reads the screen and reports whether the launch command is still on it.
 *
 * `whenLeafPaints` only promises that *a* frame was drawn; it says nothing about what that frame
 * shows. Every exit below has to be sure about the second, so the check is repeated after the
 * paint rather than trusted from the tick that decided: the tick read the screen before the
 * renderer caught up, and the frame that arrives can be the agent clearing its screen - a blank
 * one, where `showsLaunch` was conveniently false. That is the other half of the flicker.
 *
 * A blank frame is let through, deliberately, and that was decided by measurement rather than by
 * argument (`session-opening-latency.mjs`, this machine, 2026-11-13): opencode clears the screen at
 * about 4.4 s and paints its own UI at about 10.2 s, so refusing a blank frame to avoid one blank
 * moment made every opening 5.8 s longer (4.4 s -> 10.2 s). What the cover exists to hide is the
 * command, and it is gone by 4.4 s. The pause the user reported is therefore *not* this, and
 * `sessionOpeningLog.ts` is what will catch it when it happens.
 */
async function paintsWithoutLaunchLine(
  leafId: number,
  command: string,
  sinceFrame: number,
): Promise<boolean> {
  await whenLeafPaints(leafId, 1_500, sinceFrame);
  const after = leafScreenTail(leafId);
  return !launchLineDisplayed(after, command, leafUsesAlternateScreen(leafId));
}

/**
 * A newly attached shell can swallow the first byte written to it: the pty is live before the
 * shell has taken the terminal over. Wait for its first output (the prompt) instead of guessing a
 * delay, so the resume command arrives whole. A prompt already printed satisfies this at once.
 *
 * Waiting for the *first* byte is not enough, which is what a lost first letter looks like from
 * the outside: a shell that is still drawing its prompt has taken the terminal over but is not
 * reading yet, and the first character written is consumed by the line discipline before the
 * prompt finishes. So the wait ends when the output has stopped growing - a prompt is a burst that
 * ends, and a command typed into a shell that has finished printing it is never lost. The quiet
 * period is short because this is a wait the reader sits through, and it is capped like the first
 * wait so a shell that never goes quiet cannot hold the pane.
 */
/**
 * Type a command into a freshly attached shell without losing its first character.
 *
 * A shell that has only just printed its prompt still has a line discipline that has not finished
 * switching over, and the first byte written is the one it eats. Waiting for the prompt to settle
 * (below) fixes most of it; a leading newline fixes the rest, because a newline at a prompt is a
 * no-op - an empty command, answered by another prompt - so the character that gets lost is that
 * one, and the command that follows arrives whole.
 */
/**
 * The permission mode a claude session is in, for the terminal that has to start in it.
 *
 * A running process reports its own mode; a session with no process answers with what it will
 * start with. `null` covers both "nothing is known" and "the store could not be asked", which
 * leaves the command without the flag - the CLI's own setting is a better default than a guess.
 */
async function claudePermissionMode(sessionId: string): Promise<string | null> {
  try {
    const state = await native.claudeState(sessionId);
    return state.permission ?? null;
  } catch {
    return null;
  }
}

async function typeIntoLeaf(leafId: number, command: string): Promise<boolean> {
  if (!writeToSession(leafId, "\r")) return false;
  await new Promise((resolve) => setTimeout(resolve, 30));
  return writeToSession(leafId, `${command}\r`);
}

async function waitForLeafOutput(leafId: number, timeoutMs = 2_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  const quietMs = 40;
  let lastBytes = -1;
  let quietSince = 0;
  while (Date.now() < deadline) {
    const bytes = leafOutputBytes(leafId);
    if (bytes > 0) {
      if (bytes !== lastBytes) {
        lastBytes = bytes;
        quietSince = Date.now();
      } else if (Date.now() - quietSince >= quietMs) {
        return;
      }
    }
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

async function waitForAgentUi(
  leafId: number,
  base: number,
  command: string,
  sinceFrame: number,
): Promise<SessionOpeningWait> {
  const hardCap = Date.now() + AGENT_UI_HARD_CAP_MS;
  /** The echo has been seen, so a screen without it means the agent replaced it. */
  let echoed = false;
  /** When the output last grew, for the silence rule below. */
  let lastGrowthAt = Date.now();
  let lastBytes = 0;
  const startedAt = Date.now();
  // Counted so a slow opening can be read from its own record instead of re-derived: how many times
  // the screen was read, and how many of those a rule fired on while the frame that arrived still
  // showed the launch line (see `paintsWithoutLaunchLine`).
  let ticks = 0;
  let heldTicks = 0;
  // DEV-only trace: what each tick saw and which rule ended the wait. A probe reads this
  // after opening a session, so the moment the cover lifts can be judged from measurements
  // rather than from re-reading the loop.
  const trace = import.meta.env.DEV
    ? (() => {
        const w = window as unknown as { __vertaOpenTrace?: unknown[] };
        if (!w.__vertaOpenTrace) w.__vertaOpenTrace = [];
        return w.__vertaOpenTrace;
      })()
    : null;
  while (Date.now() < hardCap) {
    ticks += 1;
    const bytes = leafOutputBytes(leafId) - base;
    if (bytes > lastBytes) {
      lastBytes = bytes;
      lastGrowthAt = Date.now();
    }
    const elapsed = Date.now() - startedAt;
    const silentFor = Date.now() - lastGrowthAt;
    const screen = leafScreenTail(leafId);
    const alt = leafUsesAlternateScreen(leafId);
    const showsLaunch = launchLineDisplayed(screen, command, alt);
    // The agent's own screen has to be there: an empty one is an agent that has just
    // cleared or switched buffers and has not painted yet, and lifting onto that trades
    // a visible command line for a blank pane.
    const hasOwnScreen = screen !== null && screen.trim().length > 0;
    trace?.push({
      t: elapsed,
      bytes,
      alt,
      echoed,
      showsLaunch,
      hasOwnScreen,
      silentFor,
      screenTail: screen === null ? null : screen.slice(-160),
    });
    if (showsLaunch) echoed = true;
    // Which rule (if any) lifts the cover. The decision is a pure function so it can be tested
    // tick by tick; see `coverRule.ts` for what each rule requires and why.
    const rule = coverRuleFor({
      elapsed,
      bytes,
      silentFor,
      showsLaunch,
      hasOwnScreen,
      alt,
      echoed,
    });
    // `coverRuleFor` already refuses when the command is on screen. The paint is awaited and the
    // screen read a second time because the tick read it before the renderer caught up: the frame
    // that lands can be a cleared buffer, and that frame is the one the user would see.
    if (
      rule !== null &&
      (await paintsWithoutLaunchLine(leafId, command, sinceFrame))
    ) {
      trace?.push(
        rule === "silence"
          ? { t: elapsed, exit: rule, bytes, silentFor }
          : rule === "bytes-fallback"
            ? { t: elapsed, exit: rule, bytes }
            : { t: elapsed, exit: rule },
      );
      return { rule, ticks, heldTicks, bytes };
    }
    if (rule !== null) {
      // The rule said lift, but the frame that arrived put the command back (or cleared to
      // nothing). Recorded so a run that keeps bouncing here is visible in the trace rather than
      // looking like an agent that simply takes a long time.
      heldTicks += 1;
      trace?.push({ t: elapsed, heldBy: rule, showsLaunch, hasOwnScreen });
    }
    await delay(AGENT_UI_POLL_MS);
  }
  // Past the hard cap the command may still be on screen. Lifting here would show it, so the
  // cover stays and the caller's own fallback timer hands the pane back instead.
  trace?.push({ t: Date.now() - startedAt, exit: "hard-cap" });
  return { rule: "gave-up", ticks, heldTicks, bytes: lastBytes };
}

export default function App() {
  const {
    tabs,
    activeId,
    setActiveId,
    booted,
    reorderTabByGap,
    markBooted,
    allocId,
    replaceTabs,
    clearResumeIntent,
    newTab,
    newBlockTab,
    newAgentTab,
    newAgentGroupTab,
    newPrivateTab,
    openFileTab,
    pinTab,
    newPreviewTab,
    newMarkdownTab,
    setMarkdownView,
    setOverrideLanguage,
    openGitDiffTab,
    openCommitHistoryTab,
    openProjectsTab,
    renameProjectsTab,
    openNotesTab,
    openChatTab,
    showTerminalTabAsChat,
    attachChatPaneToTab,
    restartChatPaneToTab,
    openCommitFileDiffTab,
    closeTab,
    closeTabs,
    updateTab,
    selectByIndex,
    setLeafCwd,
    focusPane,
    focusNextPaneInTab,
    swapActivePaneInDirection,
    splitActivePane,
    closeActivePane,
    closePaneByLeaf,
    resetWorkspace,
  } = useTabs(getLaunchDir() ? { cwd: getLaunchDir() } : undefined);

  // Mirror `tabs` into a ref so callbacks scheduled with `setTimeout`
  // (e.g. cdInNewTab) read the latest pane state instead of a stale closure.
  const tabsRef = useRef(tabs);
  const activeIdRef = useRef(activeId);

  /**
   * The tab whose terminal pane is on screen right now.
   *
   * A chat tab is one tab with two surfaces; in its terminal view the pane is as live as any
   * terminal's, so the shortcuts and paste paths that write to "the terminal" have to reach it.
   */
  const activePaneTab = useMemo<PaneBearingTab | null>(() => {
    const t = tabs.find((x) => x.id === activeId);
    if (!t || !isPaneBearingTab(t)) return null;
    if (t.kind === "chat" && t.view !== "terminal") return null;
    return t;
  }, [tabs, activeId]);
  const activeLeafId = activePaneTab?.activeLeafId ?? null;

  const searchAddons = useRef<Map<number, TerminalSearchController>>(new Map());
  const [activeSearchAddon, setActiveSearchAddon] =
    useState<TerminalSearchController | null>(null);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const searchInlineRef = useRef<SearchInlineHandle | null>(null);
  /** True while the usage window is up: the shell behind it dims, the way a dialog's does. */
  const [usageWindowOpen, setUsageWindowOpen] = useState(false);
  useEffect(() => {
    // The usage window is its own webview, and another window's visibility cannot be read from this
    // one. The Rust side that shows and hides it says so instead.
    const off = listen<boolean>("verta:usage-window", (event) =>
      setUsageWindowOpen(event.payload === true),
    );
    return () => {
      void off.then((unlisten) => unlisten());
    };
  }, []);
  const terminalRefs = useRef<Map<number, TerminalPaneHandle>>(new Map());
  const editorRefs = useRef<Map<number, EditorPaneHandle>>(new Map());
  const previewRefs = useRef<Map<number, PreviewPaneHandle>>(new Map());
  const [activeEditorHandle, setActiveEditorHandle] =
    useState<EditorPaneHandle | null>(null);
  const [gitHistoryHandle, setGitHistoryHandle] =
    useState<GitHistorySearchHandle | null>(null);
  const { zoomIn, zoomOut, zoomReset } = useZoom();
  useApplyEditorFontFamily();
  useApplyEditorFontSize();
  const terminalPathDropTarget = useTerminalFileDrop();
  const explorerRef = useRef<FileExplorerHandle>(null);

  // Drives session disposal off the pane tree, not React lifecycles;
  // split/unsplit re-mount components but the leaf is still live.
  const liveLeavesRef = useRef<Set<number>>(new Set());

  const clearWorkspaceState = useCallback(() => {
    for (const id of liveLeavesRef.current) disposeSession(id);
    searchAddons.current.clear();
    terminalRefs.current.clear();
    editorRefs.current.clear();
    previewRefs.current.clear();
    setActiveSearchAddon(null);
    setActiveEditorHandle(null);
  }, []);

  const workspaceEnv = useWorkspaceEnvStore((s) => s.env);
  const setWorkspaceEnv = useWorkspaceEnvStore((s) => s.setEnv);
  const {
    home,
    launchCwd,
    launchCwdResolved,
    adoptWorkspaceEnv,
    prepareEnv,
    applyEnv,
  } = useWorkspaceSwitcher({
    tabsRef,
    workspaceEnv,
    setWorkspaceEnv,
    resetWorkspace,
    clearWorkspaceState,
  });

  const t = useT();

  const tabsHydrated = useTabRestore({
    ready: launchCwdResolved,
    allocId,
    replaceTabs,
    markBooted,
    adoptWorkspaceEnv,
    previewLabel: t("tabs.preview"),
  });

  useTabPersistence({ tabs, activeId, enabled: tabsHydrated });

  useLayoutEffect(() => {
    tabsRef.current = tabs;
    activeIdRef.current = activeId;
  }, [tabs, activeId]);

  const {
    sidebarRef,
    sidebarWidthRef,
    sidebarView,
    sidebarCollapsed,
    sidebarSliding,
    endSidebarSlide,
    initialSidebarCollapsed,
    persistSidebarView,
    persistSidebarCollapsed,
    toggleSidebar,
    openSidebarView,
    persistSidebarWidth,
    toggleExplorerFocus,
  } = useSidebarPanel(explorerRef);

  const {
    rightRef: rightPanelRef,
    rightWidthRef,
    rightCollapsed,
    rightSliding,
    endRightSlide,
    initialRightCollapsed,
    persistRightCollapsed,
    persistRightWidth,
    toggleRightPanel,
    openRightPanel,
  } = useRightPanel();

  /**
   * The row the three regions are laid out in.
   *
   * Which of them owns the window's own edge is decided from their *layout* and written as an attribute
   * by `useShellEdges`: the sheet's rounded corner has to move with the panel, not with the flag the
   * panel persists afterwards. Held as a node rather than a ref because zen mode replaces the element
   * and the hook has to attach again.
   */
  const [shellRow, setShellRow] = useState<HTMLElement | null>(null);
  useShellEdges(shellRow);

  const [newEditorOpen, setNewEditorOpen] = useState(false);
  const [commandPaletteOpen, setCommandPaletteOpen] = useState(false);
  const [paletteInitialMode, setPaletteInitialMode] =
    useState<PaletteInitialMode>("commands");
  const openCommandPalette = useCallback(
    (mode: PaletteInitialMode = "commands") => {
      setPaletteInitialMode(mode);
      setCommandPaletteOpen(true);
    },
    [],
  );

  /** The header's opener for the command list: same call, stable identity. */
  const openCommandPaletteFromHeader = useCallback(
    () => openCommandPalette("commands"),
    [openCommandPalette],
  );

  /** The header's opener for the settings window: imported, so this only fixes the identity. */
  const openSettingsFromHeader = useCallback(
    () => void openSettingsWindow(),
    [],
  );

  /**
   * The header's opener for the usage window.
   *
   * It only asks for the window. The dim is the window's to raise, once it has shown itself, and only
   * the event it sends decides either way: this used to dim here, on the click, "while this window
   * still has the focus" - and since a first open has to build a webview and boot a page first, what
   * that produced was a mask over a window with nothing on top of it, which is what "点击后先出现蒙版
   * 再弹窗口" is reporting. Waiting for the event is safe now because the scrim is mounted without a
   * fade (`instant`): a fading layer is never ticked for a window that has just lost the foreground.
   */
  const openUsageFromHeader = useCallback(() => {
    void openUsageWindow();
  }, []);

  const activeTab = tabs.find((t) => t.id === activeId);

  /**
   * Whether the terminal is the surface on screen: a terminal tab, or a chat tab in its terminal
   * view.
   */
  const isTerminalTab = activePaneTab !== null;
  const isBlockTab =
    activePaneTab !== null &&
    activePaneTab.kind === "terminal" &&
    activePaneTab.blocks === true;
  const isEditorTab = activeTab?.kind === "editor";
  const isGitHistoryTab = activeTab?.kind === "git-history";

  /**
   * The workspace env follows whichever env the terminal is in. The file tree's
   * root is the active terminal's cwd, and when the two disagree it goes looking
   * for a Linux path on the local filesystem (and reports an invalid path), so
   * both directions have to be kept in sync.
   */
  const followTerminalEnv = useCallback(
    async (env: WorkspaceEnv) => {
      const current = useWorkspaceEnvStore.getState().env;
      const same =
        current.kind === "local"
          ? env.kind === "local"
          : env.kind === "wsl" && env.distro === current.distro;
      if (same) return;
      await adoptWorkspaceEnv(env);
    },
    [adoptWorkspaceEnv],
  );

  const activeLeafEnv = useMemo(() => {
    if (activeTab?.kind !== "terminal") return null;
    const leaf = findLeaf(activeTab.paneTree, activeTab.activeLeafId);
    if (!leaf) return null;
    // Trust the env stored on the leaf; older tabs only kept a cwd, so infer from
    // the path (a drive letter means Windows, /home means the distro).
    return (
      leaf.workspace ?? (leaf.cwd ? envForRoot(leaf.cwd, workspaceEnv) : null)
    );
  }, [activeTab, workspaceEnv]);

  // The shell the active leaf runs, so the input bar names it rather than the machine's default.
  const activeLeafShell = useMemo(() => {
    if (activeTab?.kind !== "terminal") return null;
    return findLeaf(activeTab.paneTree, activeTab.activeLeafId)?.shell ?? null;
  }, [activeTab]);

  useEffect(() => {
    if (activeLeafEnv) void followTerminalEnv(activeLeafEnv);
  }, [activeLeafEnv, followTerminalEnv]);

  useEditorFileSync({ tabs, tabsRef, editorRefs });
  useThemeFileEditing({ tabsRef, openFileTab });

  const { explorerRoot, inheritedCwdForNewTab } = useWorkspaceCwd(
    activeTab,
    tabs,
    launchCwd ?? home,
  );

  useWindowTitle(activeTab, explorerRoot);

  const taskbarAttentionFlash = usePreferencesStore(
    (s) => s.taskbarAttentionFlash,
  );
  useAgentAttentionFlash({ enabled: taskbarAttentionFlash });
  // Two switches, not one: the flash above and the system notification here are told to
  // stop separately, and a change the notification covers still flashes the button as well.
  const desktopNotifications = usePreferencesStore(
    (s) => s.desktopNotifications,
  );
  useAgentNotifications({
    enabled: desktopNotifications,
    tabs,
    onJump: setActiveId,
  });
  // The same switch: the tray dot is the other half of "tell me without the window", and the
  // in-app surfaces (the tab's marker, the bell) stay on whatever it is set to.
  useTrayStateDot({ enabled: desktopNotifications });
  useAgentStateJudge({ tabs });

  useEffect(() => {
    setActiveSearchAddon(
      activeLeafId !== null
        ? (searchAddons.current.get(activeLeafId) ?? null)
        : null,
    );
    setActiveEditorHandle(editorRefs.current.get(activeId) ?? null);
  }, [activeId, activeLeafId]);

  const handleSearchReady = useCallback(
    (leafId: number, addon: TerminalSearchController) => {
      searchAddons.current.set(leafId, addon);
      if (leafId === activeLeafId) setActiveSearchAddon(addon);
    },
    [activeLeafId],
  );

  const disposeTab = useCallback(
    (id: number) => {
      // Terminal-leaf-keyed maps (terminalRefs/searchAddons) are pruned by
      // the effect below as the pane tree changes; only the tab-id-keyed
      // handles need explicit cleanup here.
      editorRefs.current.delete(id);
      previewRefs.current.delete(id);
      closeTab(id);
    },
    [closeTab],
  );

  const disposeTabs = useCallback(
    (anchorId: number, plan: CloseTabsPlan) => {
      const closedIds = closeTabs(anchorId, plan);
      for (const id of closedIds) {
        editorRefs.current.delete(id);
        previewRefs.current.delete(id);
      }
    },
    [closeTabs],
  );

  const disposeDeletedTabs = useCallback(
    (ids: number[]) => {
      if (ids.length === 0) return;
      // Deleting files on disk closes their tabs and may close them all; open a
      // fresh one so the window never ends up empty.
      const doomed = new Set(ids);
      if (!tabsRef.current.some((t) => !doomed.has(t.id))) newTab();
      for (const id of ids) disposeTab(id);
    },
    [disposeTab, newTab],
  );

  const {
    pendingCloseTab,
    pendingTerminalCloseTab,
    pendingDeleteTabs,
    pendingCloseMany,
    closeManyConfirming,
    handleClose,
    handleCloseTabsToRight,
    handleCloseOtherTabs,
    confirmClose,
    cancelClose,
    confirmTerminalClose,
    cancelTerminalClose,
    confirmDeleteClose,
    cancelDeleteClose,
    confirmCloseMany,
    cancelCloseMany,
    handlePathsDeleted,
  } = useTabCloseGuards({
    tabs,
    activeId,
    disposeTab,
    disposeDeletedTabs,
    disposeTabs,
  });

  const { pendingAppClose, confirmAppClose, cancelAppClose, requestAppQuit } =
    useAppCloseGuard(tabsRef);
  useTray(requestAppQuit);

  useEffect(() => {
    const live = new Set<number>();
    for (const t of tabs) {
      if (isPaneBearingTab(t)) {
        for (const id of leafIds(t.paneTree)) live.add(id);
      }
    }
    for (const id of liveLeavesRef.current) {
      if (!live.has(id)) disposeSession(id);
    }
    liveLeavesRef.current = live;
    for (const k of [...terminalRefs.current.keys()])
      if (!live.has(k)) terminalRefs.current.delete(k);
    for (const k of [...searchAddons.current.keys()])
      if (!live.has(k)) searchAddons.current.delete(k);
  }, [tabs]);

  // The tab the user is on, by its leaves, because that is what tells "a session is
  // waiting on me" apart from "a session started waiting while I was elsewhere": the
  // first is the live phase, the second is the latch the tab marker and the
  // notification layers read. Kept here rather than in the judge, because only the
  // app knows which tab is active, and the judge reads it every tick anyway.
  //
  // The window has to be unseen for any of it to stop counting: a window closed into the tray,
  // minimized or behind another one shows the user nothing, so being on that tab is not being
  // seen. A window that is merely unfocused is not that - the user can still see it, and the
  // markers on it are how they see what happened. Without this, a question asked while the window
  // was in the tray went unflagged whenever the user had left the agent's own tab in front.
  const windowHidden = useWindowHidden();
  useEffect(() => {
    const tab = tabs.find((t) => t.id === activeId);
    const surfaceVisible =
      tab !== undefined &&
      isPaneBearingTab(tab) &&
      (tab.kind === "terminal" || tab.view === "terminal");
    useAgentActivityStore
      .getState()
      .setForegroundLeaves(
        surfaceVisible && !windowHidden ? leafIds(tab.paneTree) : [],
      );
  }, [activeId, tabs, windowHidden]);

  // Most-recently-used tab ids, most recent first, pruned to live tabs. Drives
  // the Ctrl+Tab quick switcher so it cycles by recency, not strip order.
  const mruRef = useRef<number[]>([activeId]);
  useEffect(() => {
    mruRef.current = [
      activeId,
      ...mruRef.current.filter((id) => id !== activeId),
    ];
  }, [activeId]);
  useEffect(() => {
    const live = new Set(tabs.map((t) => t.id));
    mruRef.current = mruRef.current.filter((id) => live.has(id));
  }, [tabs]);

  const getSwitcherOrder = useCallback(() => {
    const ids = tabsRef.current.map((t) => t.id);
    const present = new Set(ids);
    const ordered = mruRef.current.filter((id) => present.has(id));
    for (const id of ids) if (!ordered.includes(id)) ordered.push(id);
    return [activeId, ...ordered.filter((id) => id !== activeId)];
  }, [activeId]);

  const { state: switcherState, step: stepSwitcher } = useTabSwitcher({
    getOrder: getSwitcherOrder,
    onCommit: (id) => {
      if (tabsRef.current.some((t) => t.id === id)) setActiveId(id);
    },
  });

  const captureActiveSelection = useCallback((): string | null => {
    const t = tabs.find((x) => x.id === activeId);
    if (!t) return null;
    if (isPaneBearingTab(t) && (t.kind === "terminal" || t.view === "terminal")) {
      const lid = t.activeLeafId;
      return terminalRefs.current.get(lid)?.getSelection() ?? null;
    }
    if (t.kind === "editor") {
      return editorRefs.current.get(activeId)?.getSelection() ?? null;
    }
    return null;
  }, [tabs, activeId]);

  /**
   * cwd for a new local terminal. Never inherit a WSL path: that is a directory
   * inside the distro and would be invalid for PowerShell.
   */
  const localCwdForNewTab = useCallback(async () => {
    const inherited = inheritedCwdForNewTab();
    if (inherited && /^[A-Za-z]:[\\/]/.test(inherited)) return inherited;
    try {
      return (await homeDir()).replace(/\\/g, "/");
    } catch {
      return undefined;
    }
  }, [inheritedCwdForNewTab]);

  /**
   * Open a specific terminal picked from the plus-button popover. For WSL the cwd
   * is the distro's own home: a local path means nothing there, and leaving it
   * empty makes the file tree fall back to the previous terminal's path and look
   * for a Windows directory inside WSL.
   */
  const openTerminalChoice = useCallback(
    async ({ shell, env }: TerminalChoice) => {
      const cwd =
        env.kind === "wsl"
          ? await getWslHome(env.distro).catch(() => undefined)
          : await localCwdForNewTab();
      // Resolve and authorize the home dir first, then switch env and open the tab
      // in one commit. Landing them separately leaves a frame where the file tree
      // searches the new env with the old root, flashing a "path not found".
      const nextHome = await prepareEnv(env);
      applyEnv(env, nextHome ?? cwd ?? null);
      newTab(cwd, { shell, workspace: env });
    },
    [newTab, prepareEnv, applyEnv, localCwdForNewTab],
  );

  /**
   * Plain new terminal (Ctrl+T, command palette, "default terminal" in the plus
   * menu). It is always this machine's shell: a terminal does not follow the workspace
   * env, or a project opened from WSL would put the local terminal inside the distro.
   * WSL is reached on purpose - a session row, or the terminal list in the plus menu,
   * both of which name the distro.
   */
  const openNewTab = useCallback(() => {
    void openTerminalChoice({ env: LOCAL_WORKSPACE });
  }, [openTerminalChoice]);

  /** The projects panel (local projects and remote repositories). It always lands on
   * the local list, which is what the header icon is for. A second click on that icon
   * puts it away again: the button is a toggle, not a one-way door. */
  const openProjects = useCallback(() => {
    const open = tabsRef.current.find((tab) => tab.kind === "projects");
    if (open) {
      void handleClose(open.id);
      return;
    }
    openProjectsTab(t("tabs.new.projects"));
  }, [openProjectsTab, handleClose, t]);

  /** The notes tab: one, over the markdown files next to the executable. `notes_dir`
   * creates the folder and authorizes it, which is the grant the tab's fs calls need.
   * Clicking the header's note icon while the tab is open closes it - through the same
   * close path everything else takes, so the note is written before the tab goes. */
  const openNotes = useCallback(() => {
    const open = tabsRef.current.find((tab) => tab.kind === "notes");
    if (open) {
      void handleClose(open.id);
      return;
    }
    void native
      .notesDir()
      .then((root) => openNotesTab(t("notes.tabTitle"), root))
      .catch((error) =>
        toast.error(t("notes.openFailed", { error: String(error) })),
      );
  }, [openNotesTab, handleClose, t]);

  /** Keep the tab chip and the window title naming the list on screen. */
  const renameProjectsPanel = useCallback(
    (sub: ProjectsSub) => {
      renameProjectsTab(
        sub === "remotes" ? t("remotes.tabTitle") : t("tabs.new.projects"),
      );
    },
    [renameProjectsTab, t],
  );

  const openNewPrivateTab = useCallback(() => {
    newPrivateTab(inheritedCwdForNewTab());
  }, [newPrivateTab, inheritedCwdForNewTab]);

  const openNewBlockTab = useCallback(() => {
    newBlockTab(inheritedCwdForNewTab());
  }, [newBlockTab, inheritedCwdForNewTab]);

  /**
   * The transition layer shown while a session opens (see
   * `SessionOpeningOverlay`). Resuming a session writes a command into the
   * terminal and the line shows up the instant it lands; this layer covers that
   * moment while the write goes through.
   *
   * Held as the leaf it was opened for rather than a bare flag: the layer belongs to
   * one tab, and it must lift the moment that tab is gone or the user has moved to
   * another one. Closing a session the instant it starts used to leave the animation
   * spinning over an unrelated terminal until the fallback timer ran out. Each start
   * also takes a token, so a slower earlier start cannot lift a newer one's layer.
   */
  /**
   * Every session that is starting right now, not only the newest.
   *
   * Sessions are opened one after another, and each one covers its own pane until its own UI is
   * painted. A single entry meant the newest start replaced the older ones, so their panes were
   * uncovered while their sessions were still starting - and their screens already held the resume
   * command. Reported as "连续点击多个会话，只有最后一个切标签切回加载动画还在，其它的都变成了终端指令".
   */
  const [sessionOpenings, setSessionOpenings] = useState<
    readonly SessionOpeningStart[]
  >([]);
  /** Set by every start, so a slower earlier start cannot lift a newer one's layer. */
  const sessionOpeningToken = useRef(0);
  /**
   * One fallback timer per leaf, not one for the window.
   *
   * Several sessions can be starting at once - a restore does exactly that - and a single timer meant
   * the newer start cancelled the older one's last resort, so that cover had nothing left that could
   * take it down and stayed up over a terminal that was already running.
   */
  const sessionOpeningTimers = useRef(new Map<number, number>());
  const clearSessionOpeningTimer = useCallback((leafId: number) => {
    const timer = sessionOpeningTimers.current.get(leafId);
    if (timer === undefined) return;
    window.clearTimeout(timer);
    sessionOpeningTimers.current.delete(leafId);
  }, []);
  const showSessionOpening = useCallback(
    (leafId: number, tool: string | null): number => {
      const token = ++sessionOpeningToken.current;
      setSessionOpenings((starts) =>
        addSessionOpening(starts, leafId, tool, token),
      );
      noteSessionOpeningShown(token, leafId, tool);
      // The timer is the last resort: a session that never reports its UI up must not
      // cover a terminal indefinitely.
      clearSessionOpeningTimer(leafId);
      sessionOpeningTimers.current.set(
        leafId,
        window.setTimeout(() => {
          sessionOpeningTimers.current.delete(leafId);
          noteSessionOpeningLifted(token, "fallback-timer", null, null);
          setSessionOpenings((starts) => dropSessionOpening(starts, leafId));
        }, SESSION_OPENING_FALLBACK_MS),
      );
      return token;
    },
    [clearSessionOpeningTimer],
  );
  /**
   * Lift this start's cover, and only this one.
   *
   * Several sessions can be starting at once, so there is no "current start" to compare against: a
   * token that is no longer pending is ignored by the record itself (`noteSessionOpeningLifted`),
   * and the leaf is what decides which entry leaves the list.
   *
   * What ended it and what the wait saw are recorded with the duration, and the leaf's screen is
   * read here, at the instant the cover lifts: that is the frame every rule in `coverRule.ts` is a
   * question about, and an opening that waited too long can only be explained by it.
   */
  const hideSessionOpening = useCallback(
    (
      token: number,
      lift: SessionOpeningLift = "ui-painted",
      wait: SessionOpeningWait | null = null,
    ) => {
      const leafId = sessionOpeningLeaf(token);
      noteSessionOpeningLifted(
        token,
        lift,
        wait,
        leafId === null ? null : leafScreenTail(leafId),
      );
      if (leafId !== null) {
        setSessionOpenings((starts) => dropSessionOpening(starts, leafId));
      }
    },
    [],
  );
  useEffect(() => {
    const timers = sessionOpeningTimers.current;
    return () => {
      for (const timer of timers.values()) window.clearTimeout(timer);
      timers.clear();
    };
  }, []);
  /**
   * Whether the layer belongs to the tab on screen right now (`sessionOpeningVisible`):
   * a leaf lives in exactly one tab, and a session start is not tied to what the user is
   * looking at afterwards.
   */
  /**
   * Which start the layer is drawn for: the one belonging to the tab on screen.
   *
   * There is one layer because there is one tab on screen. Which start it belongs to follows the
   * reader, and every other start keeps its own pane hidden through `coveredLeaves`.
   */
  const sessionOpeningOnScreenNow = sessionOpeningOnScreen(
    sessionOpenings,
    tabs,
    activeId,
  );
  /**
   * The layer lives as long as the leaf it was opened for.
   *
   * Switching to another tab only hides it: `sessionOpeningShown` is what the workspace draws, and
   * the session keeps starting while the reader is looking elsewhere. Ending the layer on that
   * switch meant coming back to a plain terminal in the middle of a start - the launch command on
   * screen, no transition - reported as "加载动画一切标签就没了". Closing the tab is what ends it,
   * because then there is no pane left to cover.
   */
  useEffect(() => {
    if (sessionOpenings.length === 0) return;
    // A start whose tab (and pane) is gone has nothing left to cover. Each one is dropped on its own,
    // so a closed tab cannot take another session's cover with it.
    const gone = sessionOpenings.filter(
      (start) => !sessionOpeningAlive(tabs, start.leafId),
    );
    if (gone.length === 0) return;
    for (const start of gone) {
      hideSessionOpening(start.token, "tab-closed");
    }
  }, [sessionOpenings, tabs, hideSessionOpening]);

  /**
   * The folder scan, reached through a ref because the hook that provides it is created further
   * down this component: opening a session is defined above it, and a session is only opened after
   * the first render, so the ref is filled by the time anything calls it.
   */
  const discoverRepositoriesRef = useRef<
    (folder: string | null, env: WorkspaceEnv) => void
  >(() => {});
  const switchExistingView = useRef<(tabId: number) => void>(() => {});

  // Keyed by tab *and* leaf: a tab whose terminal was replaced has a new leaf that was never given
  // a command, and a guard that only knew the tab left that leaf sitting at a bare prompt.
  const chatTerminalStarted = useRef(new Set<string>());
  const startChatTerminal = useCallback(
    (tabId: number, tool: ChatTool, sessionId: string, cwd: string, leafId: number, withOverlay: boolean) => {
      const key = `${tabId}:${leafId}`;
      if (chatTerminalStarted.current.has(key)) return;
      // The last door: no caller may hand a panel-only tool's session to a shell.
      if (!canUseTerminal(tool)) return;
      // An id the shell cannot take is refused before anything is attached; the command itself is
      // built below, once the session's own mode is known.
      if (!planSessionResume(tool, sessionId, cwd, { kind: "local" })) return;
      chatTerminalStarted.current.add(key);
      const opening = withOverlay ? showSessionOpening(leafId, tool) : null;
      void (async () => {
        await whenSessionReady(leafId);
        // A claude terminal starts in the mode the pane is showing: it is a second process on the
        // same session, and a claude process reads its mode once, when it comes up.
        const permission = tool === "claude" ? await claudePermissionMode(sessionId) : null;
        const plan = planSessionResume(tool, sessionId, cwd, { kind: "local" }, permission);
        if (plan === null) {
          chatTerminalStarted.current.delete(key);
          if (opening !== null) hideSessionOpening(opening, "write-failed");
          return;
        }
        await waitForLeafOutput(leafId);
        const baseBytes = leafOutputBytes(leafId);
        const baseFrame = leafFrameCount(leafId);
        if (!(await typeIntoLeaf(leafId, plan.command))) {
          // Nothing was typed, so this tab is not started: the switch to the terminal asks again
          // rather than showing a shell nobody gave a command to.
          chatTerminalStarted.current.delete(key);
          if (opening !== null) hideSessionOpening(opening, "write-failed");
          return;
        }
        if (opening !== null) {
          const wait = await waitForAgentUi(leafId, baseBytes, plan.command, baseFrame);
          hideSessionOpening(opening, "ui-painted", wait);
        }
      })();
    },
    [hideSessionOpening, showSessionOpening],
  );

  /**
   * Open a session's transcript in a pane of this app's own, rather than resuming it in a
   * terminal. Only the tools whose store holds a readable transcript are offered.
   */
  const handleOpenChat = useCallback(
    (session: AgentSession) => {
      if (!isChatTool(session.tool)) return;
      const existing = openTabForSession(tabsRef.current, session.id);
      if (existing) {
        setActiveId(existing.id);
        if (existing.kind === "terminal" || (existing.kind === "chat" && existing.view === "terminal")) switchExistingView.current(existing.id);
        return;
      }
      const tabId = openChatTab(
        session.tool,
        session.id,
        session.title || session.id,
        session.cwd,
      );
      // The pane is attached *and* its session resumed now, not on the first switch: the terminal
      // is already running behind the transcript, so switching to it shows a session that is
      // ready rather than a shell that is still being handed its command. Nothing is covered
      // here - the transcript is on top, and there is nothing to hide the start from.
      if (!session.cwd || session.tool === "codex") return;
      // A panel-only tool has no terminal to preload, and no pane to attach: the transcript is the
      // tab, so opening one must not allocate a PTY for it.
      if (!canUseTerminal(session.tool)) return;
      const leafId = attachChatPaneToTab(tabId, session.cwd);
      if (leafId === null) return;
      startChatTerminal(tabId, session.tool, session.id, session.cwd, leafId, false);
    },
    [attachChatPaneToTab, openChatTab, setActiveId, startChatTerminal],
  );

  const handleOpenSession = useCallback(
    (session: AgentSession) => {
      // A panel-only tool has no terminal to resume: its row opens the transcript this app reads,
      // which is the whole of what this app offers for it. `planSessionOpen` would build a shell
      // command out of a tool that has none.
      if (isChatTool(session.tool) && !canUseTerminal(session.tool)) {
        // A panel-only tool still has rows this pane cannot open (a dsh subagent, a session that
        // lives in a distro); `canOpenInChat` is the same predicate the session list uses, so a
        // click on such a row does nothing rather than opening an empty pane.
        if (!canOpenInChat(session)) return;
        handleOpenChat(session);
        return;
      }
      // The session decides both env and command: a local session has to run in a
      // local terminal. Do not let the terminal guess the current env, or a local
      // session started from a WSL terminal gets a local command in a distro shell.
      const plan = planSessionOpen(session);
      // A session already resumed somewhere is *that* tab, not another one: every agent here writes
      // its own session file, and two of them on one file overwrite each other's turns.
      const open = openTabForSession(tabsRef.current, session.id);
      if (open) {
        setActiveId(open.id);
        setActiveSessionId(session.id);
        if (open.kind === "chat" && open.tool === "codex" && open.view !== "terminal") {
          switchExistingView.current(open.id);
        }
        // Coming back to a session that is already open still means "show me this project" - the
        // panel may have been left somewhere else, or may never have been placed at all. The folder
        // is asked about once, so a second click on the same row costs nothing.
        if (plan) discoverRepositoriesRef.current(plan.cwd, plan.workspace);
        return;
      }
      if (!plan) {
        console.error("[verta] refusing to build a resume command", session.id);
        // An id the shell cannot take and a tool with no command-line resume both come back as
        // "no plan", and either way the click did nothing visible: say so, and name the tool, since
        // some of them (zcode, dsh) can only be reopened in their own client.
        toast.error(t("launcher.resumeUnavailable", { tool: session.tool }));
        return;
      }
      const { leafId } = newAgentTab(
        plan.cwd,
        session.title,
        plan.workspace,
        session.tool,
        // The tab carries the session it resumed: the session list marks its row
        // with this tab's live state.
        session.id,
      );
      setActiveSessionId(session.id);
      // The folder a session opens at is often not itself a checkout - a workspace of projects, or
      // one whose work sits a level down - and the panel has nothing to show for it. Asked here and
      // only here: opening a session is the moment the user means "show me this project". A `cd` in
      // a plain terminal is not, and must not move the panel out from under them.
      discoverRepositoriesRef.current(plan.cwd, plan.workspace);
      // Cover the moment the command lands in the terminal (see
      // SessionOpeningOverlay).
      const opening = showSessionOpening(leafId, session.tool);
      void (async () => {
        await whenSessionReady(leafId);
        // Snapshot the output counter before writing: later growth is what got
        // painted on screen.
        const baseBytes = leafOutputBytes(leafId);
        const baseFrame = leafFrameCount(leafId);
        if (!(await typeIntoLeaf(leafId, plan.command))) {
          console.error(`[verta] terminal ${leafId} closed before resume`);
          hideSessionOpening(opening, "write-failed");
          return;
        }
        // Wait for the agent's UI before lifting: lifting early exposes a terminal
        // with the command just typed into it.
        const wait = await waitForAgentUi(
          leafId,
          baseBytes,
          plan.command,
          baseFrame,
        );
        hideSessionOpening(opening, "ui-painted", wait);
      })();
    },
    [newAgentTab, showSessionOpening, hideSessionOpening, setActiveId, t, handleOpenChat],
  );

  /**
   * Type what the transcript's box held into the terminal that is now on screen.
   *
   * The two views are one session, and the box the reader was writing in is gone the moment the
   * view switches: without this, half a message - or the files it carried - simply vanished. The
   * words go in as a line, not as a send: the reader still decides when it is sent.
   *
   * The pane behind the transcript is hidden, not unmounted, so the box keeps its words and the
   * switch is offered them again on the way back. What this terminal has already been given is
   * remembered per pane, and only the rest is typed: coming and going must not type the same
   * message into the agent's prompt over and over.
   */
  const handedRef = useRef(new Map<string, string>());
  const handOverBox = useCallback((tabId: number, leafId: number, started: boolean) => {
    const box = takeBox(tabId);
    if (box === null) return;
    const line = boxLine(box, (path) => quoteShellArg(path));
    if (line === "") return;
    const slot = `${tabId}:${leafId}`;
    const typed = boxDelta(handedRef.current.get(slot) ?? "", line);
    handedRef.current.set(slot, line);
    if (typed === "") return;
    void (async () => {
      if (started) {
        // The agent's own prompt has just been typed; a moment of quiet keeps the two apart.
        await delay(300);
      } else {
        // A terminal that is already running its agent is asked to settle, then takes the words.
        await waitForLeafOutput(leafId);
      }
      writeToSession(leafId, typed);
    })();
  }, []);

  /**
   * Start the terminal behind a chat tab again, so it reads the session as it is now.
   *
   * That terminal is a second process on the same session, and a resumed agent reads the session
   * once, when it starts. Every turn this pane writes - and every recall - leaves it showing a
   * conversation the store no longer holds, and the reader only finds out by switching over to it.
   * The restart happens behind the transcript, where nobody watches it: the pane is replaced and
   * the session typed into the new one. A terminal the reader is looking at is theirs, and is left
   * alone - it is the live one.
   */
  const restartChatTerminal = useCallback(
    (tabId: number) => {
      const tab = tabsRef.current.find((item) => item.id === tabId);
      if (tab?.kind !== "chat" || !tab.cwd || tab.view === "terminal") return;
      if (tab.tool === "codex" && !codexPanelOwnsWriter(tab.sessionId)) return;
      const leafId = restartChatPaneToTab(tabId, tab.cwd);
      if (leafId === null) return;
      if (tab.tool === "codex") return;
      startChatTerminal(tabId, tab.tool, tab.sessionId, tab.cwd, leafId, false);
    },
    [restartChatPaneToTab, startChatTerminal],
  );

  const returnCodexToPanel = useCallback(
    async (tab: PaneBearingTab, sessionId: string) => {
      const { id, activeLeafId: leafId, cwd, kind } = tab;
      if (!cwd || tab.paneTree.kind !== "leaf" || tab.paneTree.id !== leafId) {
        throw new Error(t("chat.codexSplitSwitch"));
      }
      if (tab.paneTree.workspace?.kind === "wsl") throw new Error(t("chat.resumeFailed"));
      const ptyId = ptyIdForLeaf(leafId);
      await switchCodexToPanel({
        sessionId, kind, leafId, ptyId,
        stop: native.ptyCodexHandoff,
        current: () => {
          const live = tabsRef.current.find((item) => item.id === id);
          return live?.kind === kind && live.sessionId === sessionId && live.activeLeafId === leafId
            && live.paneTree?.kind === "leaf" && live.paneTree.id === leafId
            && ptyIdForLeaf(leafId) === ptyId;
        },
        show: () => kind === "terminal" ? showTerminalTabAsChat(id) : updateTab(id, { view: "chat" }),
        replace: () => restartChatPaneToTab(id, cwd),
      });
    },
    [restartChatPaneToTab, showTerminalTabAsChat, t, updateTab],
  );

  /** Codex transfers a single writer. Other tools keep their pane and terminal alive together. */
  const toggleChatView = useCallback(
    async (tabId: number) => {
      const tab = tabsRef.current.find((item) => item.id === tabId);
      if (tab?.kind !== "chat") return;
      // A panel-only tool has one view. There is nothing to switch to, and the menu does not offer
      // it; a keyboard path or a restored shortcut must not reach the terminal either.
      if (!canUseTerminal(tab.tool)) throw new Error(t("chat.terminalUnavailable"));
      const target = nextView(tab.view);
      const reason = blockedReason({ streaming: tab.streaming === true }, target);
      if (reason === "streaming") {
        toast.error(t("chat.streamingBlocked"));
        return;
      }
      if (target === "chat") {
        if (tab.tool === "codex") {
          if (!isPaneBearingTab(tab)) throw new Error(t("chat.resumeFailed"));
          return returnCodexToPanel(tab, tab.sessionId);
        }
        updateTab(tabId, { view: "chat" });
        return;
      }
      const cwd = tab.cwd;
      if (!cwd) {
        toast.error(t("chat.noCwd"));
        return;
      }
      if (tab.tool === "codex") {
        if (!planSessionResume(tab.tool, tab.sessionId, cwd, { kind: "local" })) throw new Error(t("chat.resumeFailed"));
        return switchCodexToCli(tab.sessionId, async () => {
          const live = tabsRef.current.find((item) => item.id === tabId);
          if (live?.kind === "chat" && live.streaming) throw new Error(t("chat.streamingBlocked"));
          await native.codexClose(tab.sessionId);
        }, () => {
          const live = tabsRef.current.find((item) => item.id === tabId);
          if (live?.kind !== "chat" || live.view === "terminal" || live.sessionId !== tab.sessionId) return;
          const leafId = attachChatPaneToTab(tabId, cwd);
          if (leafId === null) throw new Error(t("chat.resumeFailed"));
          startChatTerminal(tabId, tab.tool, tab.sessionId, cwd, leafId, !isPaneBearingTab(live));
          handOverBox(tabId, leafId, true);
          updateTab(tabId, { view: "terminal" });
        });
      }
      // The pane's own process is left running: claude and pi keep their background work - shells
      // and subagents - in that process tree, and a view switch is not a reason to end it. The two
      // views are never open at once, so the terminal resumes the same session beside it.
      if (isPaneBearingTab(tab)) {
        const started = !chatTerminalStarted.current.has(`${tab.id}:${tab.activeLeafId}`);
        startChatTerminal(tab.id, tab.tool, tab.sessionId, cwd, tab.activeLeafId, false);
        handOverBox(tab.id, tab.activeLeafId, started);
        updateTab(tabId, { view: "terminal" });
        return;
      }
      const plan = planSessionResume(tab.tool, tab.sessionId, cwd, {
        kind: "local",
      });
      if (!plan) {
        toast.error(t("chat.resumeFailed"));
        return;
      }
      const leafId = attachChatPaneToTab(tabId, cwd);
      if (leafId === null) {
        toast.error(t("chat.resumeFailed"));
        return;
      }
      startChatTerminal(tabId, tab.tool, tab.sessionId, cwd, leafId, tab.tool !== "pi");
      handOverBox(tabId, leafId, true);
      updateTab(tabId, { view: "terminal" });
    },
    [
      attachChatPaneToTab,
      handOverBox,
      startChatTerminal,
      returnCodexToPanel,
      t,
      updateTab,
    ],
  );

  /**
   * Start the terminal behind a chat tab before it is asked for.
   *
   * The two views share one session, and the terminal is a second process on it: resuming it while
   * the reader is still reading the transcript is what makes the switch instant. A tab restored at
   * launch, or one whose pane was never attached, used to get its command only *after* the switch -
   * so the reader saw a bare shell first and the agent second.
   */
  useEffect(() => {
    const tab = tabsRef.current.find((item) => item.id === activeId);
    if (tab?.kind !== "chat" || tab.view !== "chat") return;
    if (!canUseTerminal(tab.tool)) return;
    if (tab.tool === "codex") return;
    if (!tab.cwd || isPaneBearingTab(tab)) return;
    const leafId = attachChatPaneToTab(tab.id, tab.cwd);
    if (leafId === null) return;
    startChatTerminal(tab.id, tab.tool, tab.sessionId, tab.cwd, leafId, false);
  }, [activeId, attachChatPaneToTab, startChatTerminal]);

  /** Show a terminal-first session's transcript in the same tab. */
  const openTerminalTabAsChat = useCallback(
    async (tabId: number) => {
      const tab = tabsRef.current.find((item) => item.id === tabId);
      if (tab?.kind !== "terminal" || !tab.sessionId || !tab.agent || !isChatTool(tab.agent)) return;
      if (!canUseTerminal(tab.agent)) return;
      if (tab.agent === "codex") return returnCodexToPanel(tab, tab.sessionId);
      // That terminal is already running the agent: it was resumed when the tab opened, so this
      // leaf must never be handed a second command.
      chatTerminalStarted.current.add(`${tabId}:${tab.activeLeafId}`);
      showTerminalTabAsChat(tabId);
    },
    [returnCodexToPanel, showTerminalTabAsChat],
  );

  /**
   * The tab menu's one view item.
   *
   * A chat tab switches between its transcript and its terminal; a terminal session opens as a
   * panel. Both are "show me the other surface of this session", which is why they share a menu
   * entry - and why the chip that used to sit over the CLI view is gone.
   */
  const switchTabView = useCallback(
    (tabId: number) => {
      const tab = tabsRef.current.find((item) => item.id === tabId);
      if (tab === undefined) return;
      if (tab.kind === "chat") {
        void toggleChatView(tabId).catch((failure: unknown) => toast.error(String(failure)));
        return;
      }
      void openTerminalTabAsChat(tabId).catch((failure: unknown) => toast.error(String(failure)));
    },
    [toggleChatView, openTerminalTabAsChat],
  );
  switchExistingView.current = switchTabView;

  /** The chat pane reports its streaming turn, so the switch can refuse while one is in flight. */
  const setChatStreaming = useCallback(
    (tabId: number, streaming: boolean) => {
      const tab = tabsRef.current.find((item) => item.id === tabId);
      if (tab?.kind !== "chat" || tab.streaming === streaming) return;
      updateTab(tabId, { streaming });
    },
    [updateTab],
  );

  /**
   * Open a session in a worktree that already exists.
   *
   * The creation is the source-control dialog's job (`AddWorktreeDialog`, reached from the
   * session row's menu too), so this starts where that ends: the directory is there, and what
   * is left is the same as `handleOpenSession` - one agent per session, one tab, the resume
   * command written once the terminal is ready. A sentence returned here is shown inside that
   * dialog, because the worktree exists by now and closing it would leave the reader without
   * the one thing they can act on.
   */
  const handleOpenWorktree = useCallback(
    async (
      session: AgentSession,
      worktreePath: string,
    ): Promise<string | null> => {
      // Two agents on one session file overwrite each other's turns, so a session that is
      // already open is returned to instead of started again.
      const open = openTabForSession(tabsRef.current, session.id);
      if (open) {
        setActiveId(open.id);
        setActiveSessionId(session.id);
        discoverRepositoriesRef.current(
          session.cwd,
          workspaceForSession(session),
        );
        return t("launcher.worktreeAlreadyOpen");
      }
      const workspace = workspaceForSession(session);
      const plan = planSessionResume(
        session.tool,
        session.id,
        worktreePath,
        workspace,
      );
      if (!plan) {
        return t("launcher.resumeUnavailable", { tool: session.tool });
      }
      const { leafId } = newAgentTab(
        worktreePath,
        session.title,
        workspace,
        session.tool,
        session.id,
      );
      setActiveSessionId(session.id);
      discoverRepositoriesRef.current(worktreePath, workspace);
      const opening = showSessionOpening(leafId, session.tool);
      void (async () => {
        await whenSessionReady(leafId);
        const baseBytes = leafOutputBytes(leafId);
        const baseFrame = leafFrameCount(leafId);
        if (!(await typeIntoLeaf(leafId, plan.command))) {
          hideSessionOpening(opening, "write-failed");
          toast.error(
            t("launcher.worktreeCreatedNoTerminal", { path: worktreePath }),
          );
          return;
        }
        const wait = await waitForAgentUi(
          leafId,
          baseBytes,
          plan.command,
          baseFrame,
        );
        hideSessionOpening(opening, "ui-painted", wait);
      })();
      return null;
    },
    [newAgentTab, showSessionOpening, hideSessionOpening, setActiveId, t],
  );

  /**
   * A restored session tab resumes on its first activation: the warm choke point in
   * `useTabs` flips `cold` when the tab becomes active, and this runs the same
   * sequence a click on the session row runs. A restored tab that is never opened
   * again stays a cold shell, so nothing spawns for it.
   */
  const restoredResumes = useRef(new Set<number>());
  useEffect(() => {
    if (!tabsHydrated) return;
    for (const tab of tabs) {
      if (tab.kind !== "terminal" || tab.cold || !tab.pendingResume) continue;
      if (restoredResumes.current.has(tab.id)) continue;
      restoredResumes.current.add(tab.id);

      // The session was stored with the tab, but the command is built from the leaf
      // the tab has now: the env and cwd it was saved with.
      const leaf = findLeaf(tab.paneTree, tab.activeLeafId);
      const plan =
        tab.agent && tab.sessionId && leaf?.cwd
          ? planSessionResume(
              tab.agent,
              tab.sessionId,
              leaf.cwd,
              leaf.workspace,
            )
          : null;
      if (!plan || !tab.sessionId) {
        // The session cannot be rebuilt (the directory did not survive, or the id is
        // unusable): come back as the plain terminal the tab still is, and let the
        // session list stop pointing at it.
        clearResumeIntent(tab.id, true);
        continue;
      }

      // The same "show me this project" a click on the session row answers: the source-control panel
      // is placed on whichever repository this folder holds, once per folder. A restored tab is the
      // one path to a session that does not go through `handleOpenSession`, so without this the
      // panel stayed wherever it was - the folder's own repositories were never asked about.
      discoverRepositoriesRef.current(plan.cwd, plan.workspace);

      const opening = showSessionOpening(tab.activeLeafId, tabAgentIcon(tab));
      setActiveSessionId(tab.sessionId);
      void (async () => {
        await whenSessionReady(tab.activeLeafId);
        const baseBytes = leafOutputBytes(tab.activeLeafId);
        const baseFrame = leafFrameCount(tab.activeLeafId);
        if (!writeToSession(tab.activeLeafId, `${plan.command}\r`)) {
          hideSessionOpening(opening, "write-failed");
          clearResumeIntent(tab.id, true);
          return;
        }
        const wait = await waitForAgentUi(
          tab.activeLeafId,
          baseBytes,
          plan.command,
          baseFrame,
        );
        hideSessionOpening(opening, "ui-painted", wait);
        clearResumeIntent(tab.id, false);
      })();
    }
  }, [
    tabs,
    tabsHydrated,
    showSessionOpening,
    hideSessionOpening,
    clearResumeIntent,
  ]);

  const handleNewProjectSession = useCallback(
    (entry: ProjectEntry, tool: AgentTool) => {
      // The menus are filtered; this is the last door, and it matches `startChatTerminal`'s.
      if (!canUseTerminal(tool)) return;
      const distro =
        entry.workspace.kind === "wsl" ? entry.workspace.distro : null;
      const command = newSessionCommand(tool, distro);
      const { leafId } = newAgentTab(
        entry.path,
        projectBasename(entry.path),
        entry.workspace,
        tool,
      );
      const opening = showSessionOpening(leafId, tool);
      void (async () => {
        await whenSessionReady(leafId);
        const baseBytes = leafOutputBytes(leafId);
        const baseFrame = leafFrameCount(leafId);
        if (!(await typeIntoLeaf(leafId, command))) {
          console.error(
            `[verta] terminal ${leafId} closed before starting ${tool}`,
          );
          hideSessionOpening(opening, "write-failed");
          return;
        }
        const wait = await waitForAgentUi(
          leafId,
          baseBytes,
          command,
          baseFrame,
        );
        hideSessionOpening(opening, "ui-painted", wait);
      })();
    },
    [newAgentTab, showSessionOpening, hideSessionOpening],
  );

  /**
   * "Open with {agent}" on a folder in the file tree: a session of that agent, run in that folder.
   *
   * The folder is the whole of it - an agent's unit of work is a project directory, not a file in
   * one - so the path becomes the session's directory and its own name becomes the title, and the
   * command is the same one the project row sends. There is no second way to start an agent here,
   * so there is no second thing to keep in step with it.
   */
  const handleNewFolderSession = useCallback(
    (path: string, tool: AgentTool) => {
      if (canStartPanelSession(tool)) {
        // A panel-only tool has no terminal to type into: its own runtime takes the folder as a
        // workspace and creates the session, and the tab opens straight on the transcript.
        void (async () => {
          try {
            const { sessionId } =
              tool === "dsh" ? await native.dshNew(path) : await native.zcodeNew(path);
            const { title } = folderSessionTarget(path, workspaceEnv);
            openChatTab(tool, sessionId, title, path);
          } catch (failure) {
            toast.error(String(failure));
          }
        })();
        return;
      }
      if (!canUseTerminal(tool)) return;
      const { cwd, title, workspace } = folderSessionTarget(path, workspaceEnv);
      const distro = workspace.kind === "wsl" ? workspace.distro : null;
      const command = newSessionCommand(tool, distro);
      const { leafId } = newAgentTab(cwd, title, workspace, tool);
      const opening = showSessionOpening(leafId, tool);
      void (async () => {
        await whenSessionReady(leafId);
        const baseBytes = leafOutputBytes(leafId);
        const baseFrame = leafFrameCount(leafId);
        if (!(await typeIntoLeaf(leafId, command))) {
          console.error(
            `[verta] terminal ${leafId} closed before starting ${tool}`,
          );
          hideSessionOpening(opening, "write-failed");
          return;
        }
        const wait = await waitForAgentUi(
          leafId,
          baseBytes,
          command,
          baseFrame,
        );
        hideSessionOpening(opening, "ui-painted", wait);
      })();
    },
    [newAgentTab, openChatTab, showSessionOpening, hideSessionOpening, workspaceEnv],
  );

  /** "Open in terminal" on a project row: just opens a plain terminal tab there. */
  /**
   * A project row's commit graph, in its own tab.
   *
   * The row already names the repository, so this asks git for the repository and the branch the
   * row is on and opens the graph - the same thing the source control panel's "commit graph" button
   * does, without having to point the panel at the project first.
   */
  const handleOpenProjectGitGraph = useCallback(
    async (entry: ProjectEntry) => {
      try {
        await native
          .workspaceAuthorize(entry.path, entry.workspace)
          .catch(() => null);
        const repo = await native.gitResolveRepo(entry.path);
        if (!repo) return;
        openCommitHistoryTab({ repoRoot: repo.repoRoot, branch: repo.branch });
      } catch (error) {
        toast.error(String(error));
      }
    },
    [openCommitHistoryTab],
  );

  const handleOpenProjectTerminal = useCallback(
    (entry: ProjectEntry) => {
      newTab(entry.path, { workspace: entry.workspace });
    },
    [newTab],
  );

  /** The markdown preview draws a "Run" button on fenced commands; it sends to
   * whichever terminal is active, the same way a resumed session does. */
  const runInActiveTerminal = useCallback(
    (command: string) =>
      activeLeafId !== null && writeToSession(activeLeafId, `${command}\r`),
    [activeLeafId],
  );

  const sendCd = useCallback(
    (path: string) => {
      if (activeLeafId === null) return;
      const term = terminalRefs.current.get(activeLeafId);
      if (!term) return;
      term.write(`cd ${quoteShellArg(path)}\r`);
      term.focus();
    },
    [activeLeafId],
  );

  const cdInNewTab = useCallback(
    (path: string) => {
      const tabId = newTab(path);
      setTimeout(() => {
        const tab = tabsRef.current.find((x) => x.id === tabId);
        if (tab?.kind !== "terminal") return;
        const t = terminalRefs.current.get(tab.activeLeafId);
        if (!t) return;
        t.write(`cd ${quoteShellArg(path)}\r`);
        t.focus();
      }, 80);
    },
    [newTab],
  );

  const handleOpenFile = useCallback(
    (path: string, pin?: boolean) => {
      // Markdown opens in its rendered view by default; a per-tab toggle flips
      // it to the raw editor. Other files default to preview (pin=false);
      // explicit actions like context-menu "Open" pass pin=true to persist.
      if (isMarkdownPath(path)) newMarkdownTab(path);
      else openFileTab(path, pin ?? false);
    },
    [openFileTab, newMarkdownTab],
  );

  const openLaunchFiles = useCallback(
    (paths: string[]) => {
      for (const path of paths) {
        // A file handed in from outside - "Open With", a CLI argument - is the user saying "this
        // one", and it usually lives in a directory the app has never been pointed at. The parent
        // is registered rather than the file, so that reading it and saving it are both allowed,
        // which is the same trade `authorize_user_spawn_cwd` makes for a terminal.
        void dirname(path)
          .then((dir) => native.workspaceAuthorize(dir))
          .catch(() => null)
          .then(() => handleOpenFile(path, true));
      }
    },
    [handleOpenFile],
  );

  // Warm start: the backend emits once the window already exists. Attach on
  // mount so an "Open With" that lands mid-restore isn't dropped: the backend
  // also seeds the drain-once state, so the boot drain below is the safety net.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    (async () => {
      const off = await listen<string[]>("verta:open-file", (e) => {
        openLaunchFiles(e.payload);
      });
      if (disposed) off();
      else unlisten = off;
    })();
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [openLaunchFiles]);

  // Cold start: files arrive as CLI args (Linux/Windows) or the macOS open-files
  // event, and get_launch_files drains them once. Wait for `booted` so the tab opens
  // into a resolved workspace - the env is adopted during boot, and a file opened
  // before that would land in the wrong one. Booting first also lets openFileTab
  // dedupe against a session that already had the file open.
  useEffect(() => {
    if (!booted) return;
    void (async () => {
      openLaunchFiles(await consumeLaunchFiles());
    })();
  }, [booted, openLaunchFiles]);

  // A folder passed as an argument (`verta.exe <dir>`, which is what the Explorer verb
  // runs) is a request to work there, not a preference for where the next session
  // starts: the cold tab has no cwd of its own, so nothing else would open on it and
  // the click would look like it did nothing. Open a terminal on it once boot is done,
  // the way a launch file is opened. A terminal on that folder also becomes the
  // workspace root.
  useEffect(() => {
    if (!booted || !didLaunchWithDir()) return;
    const dir = getLaunchDir();
    if (!dir) return;
    const alreadyOpen = tabsRef.current.some(
      (tab) => tab.kind === "terminal" && tab.cwd === dir,
    );
    if (!alreadyOpen) newTab(dir);
  }, [booted, newTab]);

  // A second launch of the app (the shortcut, "Open in Verta" on a folder, clicking the
  // icon again) does not start a second Verta: it hands its launch target to this one and
  // exits. This is where that target is opened, the same way a cold launch opens one.
  const openLaunchHandoff = useCallback(async () => {
    const handoff = await consumeLaunchHandoff();
    openLaunchFiles(handoff.files);
    if (!handoff.dir) return;
    // Authorized before the tab opens, the same trade a cold launch makes in the backend: a
    // folder handed in from outside is the user saying "work here", and the file tree reads it
    // through the authorized-root check.
    await native.workspaceAuthorize(handoff.dir).catch(() => null);
    const alreadyOpen = tabsRef.current.some(
      (tab) => tab.kind === "terminal" && tab.cwd === handoff.dir,
    );
    if (!alreadyOpen) newTab(handoff.dir);
  }, [openLaunchFiles, newTab]);

  useEffect(() => {
    if (!booted) return;
    // A handoff that landed before the page was listening is only in the backend's queue, so
    // drain once at boot as well as on every event.
    void openLaunchHandoff();
  }, [booted, openLaunchHandoff]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    (async () => {
      const off = await listen("verta:launch-handoff", () => {
        void openLaunchHandoff();
      });
      if (disposed) off();
      else unlisten = off;
    })();
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [openLaunchHandoff]);

  const handleExplorerPathRenamed = useCallback(
    (from: string, to: string) => {
      for (const tab of tabsRef.current) {
        if (tab.kind === "notes") {
          if (!tab.activePath) continue;
          const path = renamedPath(tab.activePath, from, to);
          if (path === null) continue;
          updateTab(tab.id, { activePath: path });
          continue;
        }
        if (tab.kind !== "editor" && tab.kind !== "markdown") continue;
        const path = renamedPath(tab.path, from, to);
        if (path === null) continue;
        const i = path.lastIndexOf("/");
        updateTab(tab.id, {
          path,
          title: i === -1 ? path : path.slice(i + 1),
          // An editor pane reads this as "the same document, at a new path": it carries its buffer
          // and its unsaved flag over rather than loading the new name from disk.
          ...(tab.kind === "editor" && { renamedFrom: tab.path }),
        });
      }
    },
    [updateTab],
  );

  const canReplaceExplorerPath = useCallback(
    (path: string) => !hasOpenPathTab(tabsRef.current, path),
    [],
  );

  const activeTerminalLeafCwd =
    activePaneTab !== null
      ? (findLeafCwd(activePaneTab.paneTree, activePaneTab.activeLeafId) ??
        activePaneTab.cwd ??
        null)
      : null;

  /**
   * The directory the bottom bar names while a transcript is on screen.
   *
   * A chat tab showing its chat owns no terminal, so the leaf above has nothing to say - but the
   * session still runs in a directory, and that is the one its own CLI prints in its footer. A
   * chat tab carries it for claude and pi, which are started there; opencode keeps it on the
   * session, so it is asked for once and remembered for as long as that tab is open.
   */
  const chatTab = activeTab?.kind === "chat" ? activeTab : null;
  const chatTabSession = chatTab?.sessionId ?? null;
  const chatTabCwd = chatTab?.cwd ?? null;
  const chatTabTool = chatTab?.tool ?? null;
  const [chatCwd, setChatCwd] = useState<string | null>(null);
  useEffect(() => {
    // A claude or pi tab carries its own directory, and so does an opencode tab that has one: the
    // tab is the answer whenever it has one. Asking the service about a session id it never issued
    // is a 400, so the service is only asked for opencode - and only when the tab has no directory.
    if (chatTabCwd !== null) {
      setChatCwd(chatTabCwd);
      return;
    }
    if (chatTabSession === null || chatTabTool !== "opencode") {
      setChatCwd(null);
      return;
    }
    let cancelled = false;
    void native
      .chatDirectory(chatTabSession)
      .then((found) => {
        if (!cancelled) setChatCwd(found);
      })
      .catch(() => {
        if (!cancelled) setChatCwd(null);
      });
    return () => {
      cancelled = true;
    };
  }, [chatTabSession, chatTabCwd, chatTabTool]);
  const activeCwd = activeTerminalLeafCwd ?? chatCwd;

  const activeFilePath = (() => {
    if (activeTab?.kind === "editor") return activeTab.path;
    if (activeTab?.kind === "git-diff") {
      if (/^([A-Za-z]:|\/|\\)/.test(activeTab.path)) return activeTab.path;
      const root = activeTab.repoRoot.replace(/[\\/]+$/, "");
      const rel = activeTab.path.replace(/^[\\/]+/, "");
      return `${root}/${rel}`;
    }
    if (activeTab?.kind === "git-commit-file") {
      const root = activeTab.repoRoot.replace(/[\\/]+$/, "");
      const rel = activeTab.path.replace(/^[\\/]+/, "");
      return `${root}/${rel}`;
    }
    return null;
  })();
  const explorerActiveFilePath =
    activeTab?.kind === "editor" || activeTab?.kind === "markdown"
      ? activeTab.path
      : null;
  const isRepositoryContextCurrent = useCallback((workspaceKey: string) => {
    const currentEnv = workspaceScopeKey(useWorkspaceEnvStore.getState().env);
    // The pin is scoped to the workspace root and the session tab too (see
    // `repositoryTargetScope`), and only the environment has to have stayed the same for a
    // resolved repo to apply.
    return workspaceKey.startsWith(`${currentEnv}\u0000`);
  }, []);
  const openSourceControl = useCallback(() => {
    // "Open in source control" means: have it on screen. `toggleRightPanel` was used here, so a
    // right-click on a folder while the panel was already open *closed* it - the one case where the
    // user had just asked to look at it.
    openRightPanel();
  }, [openRightPanel]);
  const toggleHiddenFiles = useCallback(() => {
    openSidebarView("explorer");
    void setShowHidden(!usePreferencesStore.getState().showHidden);
  }, [openSidebarView]);
  const {
    repositoryTarget: sourceControlRepositoryTarget,
    openInSourceControl: handleOpenRepositoryInSourceControl,
    openGitHistory: handleOpenGitHistoryForPath,
    followActiveContext: handleFollowRepositoryContext,
    discoverForFolder: discoverRepositoriesForFolder,
  } = useRepositoryTargeting({
    workspaceKey: repositoryTargetScope(
      workspaceScopeKey(workspaceEnv),
      explorerRoot,
      activeTab?.id ?? null,
    ),
    isContextCurrent: isRepositoryContextCurrent,
    openSourceControl,
    openCommitHistoryTab,
  });
  discoverRepositoriesRef.current = discoverRepositoriesForFolder;

  /**
   * Pressing a project row: switch to that project's env (local / WSL), point the
   * source-control panel at that project, and open a terminal at its root.
   *
   * Declared up here rather than beside its other callers because it needs the panel hooks,
   * and those come below the tab-opening callbacks this block sits among.
   */
  const openProject = useCallback(
    (entry: ProjectEntry) => {
      void adoptWorkspaceEnv(entry.workspace);
      // The source-control column follows the project that was just opened, and is made
      // visible rather than toggled: pressing a project is a request to look at that repo, and
      // toggling would close a panel the user already had open.
      void handleOpenRepositoryInSourceControl(entry.path);
      openRightPanel();
      handleOpenProjectTerminal(entry);
    },
    [
      adoptWorkspaceEnv,
      handleOpenProjectTerminal,
      handleOpenRepositoryInSourceControl,
      openRightPanel,
    ],
  );

  const explorerGitDecorations = usePreferencesStore(
    (s) => s.explorerGitDecorations,
  );
  const { sourceControl, openGitGraphFromContext } = useSourceControlContext({
    activeTab,
    tabs,
    activeTerminalLeafCwd,
    explorerRoot,
    launchCwd,
    launchCwdResolved,
    home,
    sidebarView,
    sidebarCollapsed,
    gitPanelOpen: !rightCollapsed,
    explorerGitDecorations,
    repositoryTarget: sourceControlRepositoryTarget,
    openCommitHistoryTab,
  });

  const openPreviewTab = useCallback(
    (url: string) => {
      const id = newPreviewTab(url);
      // Focus the address bar if the URL is empty so the user can type.
      if (!url) {
        setTimeout(() => previewRefs.current.get(id)?.focusAddressBar(), 0);
      }
      return id;
    },
    [newPreviewTab],
  );

  const splitActivePaneInActiveTab = useCallback(
    (dir: "row" | "col") => {
      const t = tabsRef.current.find((x) => x.id === activeId);
      if (t?.kind !== "terminal") return;
      if (codexHoldsLeaf(t.activeLeafId)) return;
      splitActivePane(activeId, dir);
    },
    [activeId, splitActivePane],
  );

  const livePaneBounds = useCallback((tabId: number): PaneBounds[] => {
    const tab = document.querySelector<HTMLElement>(
      `[data-terminal-tab="${tabId}"]`,
    );
    if (!tab) return [];
    return [...tab.querySelectorAll<HTMLElement>("[data-pane-leaf]")].flatMap(
      (element) => {
        const id = Number(element.dataset.paneLeaf);
        if (!Number.isFinite(id)) return [];
        const { left, right, top, bottom } = element.getBoundingClientRect();
        return [{ id, left, right, top, bottom }];
      },
    );
  }, []);

  /** The header's openers, stable so the strip's memoised pieces are not re-rendered for a new arrow. */
  const openNewPreviewTab = useCallback(
    () => openPreviewTab(""),
    [openPreviewTab],
  );
  const openNewEditorDialog = useCallback(() => setNewEditorOpen(true), []);

  /** The new-file dialog's result: a stable identity, since the dialog is memoised. */
  const openCreatedFile = useCallback(
    (path: string) => openFileTab(path),
    [openFileTab],
  );

  const swapActivePane = useCallback(
    (direction: "left" | "right" | "up" | "down") => {
      swapActivePaneInDirection(activeId, direction, livePaneBounds(activeId));
    },
    [activeId, livePaneBounds, swapActivePaneInDirection],
  );

  const handleCloseTabOrPane = useCallback(() => {
    const t = tabsRef.current.find((x) => x.id === activeId);
    if (t?.kind === "terminal" && leafIds(t.paneTree).length > 1) {
      closeActivePane(activeId);
      return;
    }
    void handleClose(activeId);
  }, [activeId, closeActivePane, handleClose]);

  const [zenMode, setZenMode] = useState(false);

  /** Region capture: the backend grabs the screen and opens the overlay; on
   * selection it crops, saves, and copies to the clipboard.
   *
   * Declared above the shortcut table on purpose: the Alt+A binding is wired
   * there, and a later declaration would be used before it is initialized. */
  const startScreenshot = useCallback(() => {
    void native.screenshotBegin().catch((e) => {
      toast.error(t("screenshot.failed", { error: String(e) }));
    });
  }, [t]);

  const shortcutHandlers = useMemo<ShortcutHandlers>(
    () => ({
      "commandPalette.open": () => openCommandPalette("commands"),
      "commandPalette.files": () => openCommandPalette("files"),
      "commandPalette.content": () => openCommandPalette("content"),
      "tab.new": openNewTab,
      "tab.newBlock": openNewBlockTab,
      "tab.newPrivate": openNewPrivateTab,
      "tab.newPreview": () => openPreviewTab(""),
      "tab.newEditor": () => setNewEditorOpen(true),
      "tab.close": handleCloseTabOrPane,
      "tab.next": () => stepSwitcher(1),
      "tab.prev": () => stepSwitcher(-1),
      "tab.selectByIndex": (e) => selectByIndex(parseInt(e.key, 10) - 1),
      "pane.splitRight": () => splitActivePaneInActiveTab("row"),
      "pane.splitDown": () => splitActivePaneInActiveTab("col"),
      "pane.focusNext": () => focusNextPaneInTab(activeId, 1),
      "pane.focusPrev": () => focusNextPaneInTab(activeId, -1),
      "pane.swapLeft": () => swapActivePane("left"),
      "pane.swapRight": () => swapActivePane("right"),
      "pane.swapUp": () => swapActivePane("up"),
      "pane.swapDown": () => swapActivePane("down"),
      "pane.source": toggleRightPanel,
      "terminal.clear": () => {
        clearFocusedTerminal();
      },
      "blocks.prev": () => navigateFocusedBlocks(-1),
      "blocks.next": () => navigateFocusedBlocks(1),
      "search.focus": () => {
        const editor = editorRefs.current.get(activeId);
        if (editor) editor.openSearch();
        else searchInlineRef.current?.focus();
      },
      "settings.open": () => void openSettingsWindow(),
      "screenshot.capture": startScreenshot,
      "sidebar.toggle": toggleSidebar,
      "explorer.focus": toggleExplorerFocus,
      "explorer.toggleHidden": toggleHiddenFiles,
      "view.zoomIn": zoomIn,
      "view.zoomOut": zoomOut,
      "view.zoomReset": zoomReset,
      "view.zenMode": () => setZenMode((v) => !v),
      "chat.toggleView": () => switchTabView(activeId),
      "editor.undo": () => editorRefs.current.get(activeId)?.undo(),
      "editor.redo": () => editorRefs.current.get(activeId)?.redo(),
      "editor.save": () => {
        void editorRefs.current.get(activeId)?.save();
      },
      "editor.codeComplete": () =>
        editorRefs.current.get(activeId)?.triggerCodeComplete(),
    }),
    [
      activeId,
      openCommandPalette,
      stepSwitcher,
      handleCloseTabOrPane,
      openNewTab,
      openNewBlockTab,
      openNewPrivateTab,
      openPreviewTab,
      selectByIndex,
      splitActivePaneInActiveTab,
      focusNextPaneInTab,
      swapActivePane,
      toggleRightPanel,
      toggleSidebar,
      toggleExplorerFocus,
      toggleHiddenFiles,
      zoomIn,
      zoomOut,
      zoomReset,
      startScreenshot,
      switchTabView,
    ],
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: captureActiveSelection is a deliberate extra entry; dropping it would change when the guard identity changes
  const shortcutsDisabled = useCallback(
    (id: ShortcutId, e: KeyboardEvent) => {
      const terminalPaneCount =
        activePaneTab !== null ? leafIds(activePaneTab.paneTree).length : null;
      if (shouldDisablePaneSwapShortcut(id, terminalPaneCount)) return true;
      if (
        id === "editor.undo" ||
        id === "editor.redo" ||
        id === "editor.save" ||
        id === "editor.codeComplete"
      ) {
        return activeTab?.kind !== "editor";
      }
      if (id === "chat.toggleView") {
        return activeTab?.kind !== "chat" && !(activeTab?.kind === "terminal" && activeTab.agent === "codex" && activeTab.sessionId);
      }
      if (id === "terminal.clear") {
        // Only intercept ⌘K while a terminal is focused; elsewhere let the key
        // fall through (we never preventDefault when disabled).
        const target =
          (e.target as HTMLElement | null) ?? document.activeElement;
        return !isTerminalSurfaceTarget(target);
      }
      if (id === "blocks.prev" || id === "blocks.next") {
        return !isBlockTab;
      }
      if (id === "sidebar.toggle") {
        // Ctrl+B is also Claude Code's "run in background" key. While a terminal
        // is focused, let Ctrl+B reach the shell/Claude instead of toggling the
        // sidebar. Ctrl+Shift+B (second binding) still toggles it from anywhere.
        const target =
          (e.target as HTMLElement | null) ?? document.activeElement;
        const inTerminal = isTerminalSurfaceTarget(target);
        // Only defer the plain (no-shift) Ctrl/⌘+B binding; the Shift variant
        // is the always-on toggle and is never claimed by the terminal.
        return inTerminal && !e.shiftKey;
      }
      return false;
    },
    [activeTab, captureActiveSelection],
  );

  useGlobalShortcuts(shortcutHandlers, { isDisabled: shortcutsDisabled });
  // The same chord, held by the operating system as well: a window listener only hears keys while
  // the window has the focus, and a capture of the screen behind a minimised or unfocused window is
  // what the global half is for.
  useGlobalScreenshotHotkey();

  const registerTerminalHandle = useCallback(
    (leafId: number, h: TerminalPaneHandle | null) => {
      if (h) terminalRefs.current.set(leafId, h);
      else terminalRefs.current.delete(leafId);
    },
    [],
  );

  const registerEditorHandle = useCallback(
    (id: number, h: EditorPaneHandle | null) => {
      if (h) {
        editorRefs.current.set(id, h);
        const pending = pendingEditorNavigation.current.get(id);
        if (pending != null) {
          pendingEditorNavigation.current.delete(id);
          if (pending.line === undefined) h.focus();
          else h.gotoLine(pending.line, { focus: pending.focus });
        }
      } else {
        editorRefs.current.delete(id);
      }
      if (id === activeId) setActiveEditorHandle(h);
    },
    [activeId],
  );

  const registerPreviewHandle = useCallback(
    (id: number, h: PreviewPaneHandle | null) => {
      if (h) previewRefs.current.set(id, h);
      else previewRefs.current.delete(id);
    },
    [],
  );

  const handlePreviewUrl = useCallback(
    (id: number, url: string) => updateTab(id, { url }),
    [updateTab],
  );

  const authorizedCwds = useRef(new Set<string>());
  /** The shell a leaf runs, when it named one: only the install that spelled a path can translate it. */
  const shellForLeaf = useCallback((leafId: number): string | null => {
    for (const tab of tabsRef.current) {
      if (tab.kind !== "terminal") continue;
      const leaf = findLeaf(tab.paneTree, leafId);
      if (leaf?.shell) return leaf.shell;
    }
    return null;
  }, []);
  /**
   * The env a leaf runs in, as the leaf itself recorded it.
   *
   * A leaf without one is a plain local terminal (older tabs only kept a cwd), so the answer is
   * `local` and its POSIX spellings are still the shell's to explain.
   */
  const envForLeaf = useCallback((leafId: number): WorkspaceEnv => {
    for (const tab of tabsRef.current) {
      if (tab.kind !== "terminal") continue;
      const leaf = findLeaf(tab.paneTree, leafId);
      if (leaf) return leaf.workspace ?? LOCAL_WORKSPACE;
    }
    return LOCAL_WORKSPACE;
  }, []);
  /**
   * The Windows spelling of a cwd the shell reported, or nothing while it is still being asked about.
   *
   * A Git-Bash pane reports `/tmp/...`, which nothing on the Windows side can open: the sibling menu
   * beside the breadcrumb asked `list_subdirs` about it and got 系统找不到指定的路径. The shell is asked
   * once per spelling (`spelledCwd`) and the answer is what the leaf keeps.
   */
  const askedCwds = useRef(new Set<string>());
  const handleTerminalCwd = useCallback(
    (leafId: number, reported: string) => {
      const decision = decideCwd(
        reported,
        undefined,
        envForLeaf(leafId).kind === "wsl" ? "wsl" : "local",
      );
      if (decision.kind === "ask") {
        if (askedCwds.current.has(reported)) return;
        askedCwds.current.add(reported);
        void native
          .translatePath(reported, shellForLeaf(leafId))
          .then((windows) => rememberCwd(reported, windows))
          .catch(() => rememberCwd(reported, null))
          .then((cwd) => {
            askedCwds.current.delete(reported);
            handleTerminalCwd(leafId, cwd);
          });
        // Nothing is written until the shell has answered: a spelling that cannot be opened is worse
        // than the path the pane was showing a moment ago, and it would be what a restored tab saved.
        return;
      }
      const cwd = decision.cwd;
      setLeafCwd(leafId, cwd);
      if (cwd && !authorizedCwds.current.has(cwd)) {
        authorizedCwds.current.add(cwd);
        // The env is the leaf's own: a distro's `/home/x` authorized as a local path is authorized
        // against this machine's filesystem, which is not where the directory is.
        native.workspaceAuthorize(cwd, envForLeaf(leafId)).catch(() => {
          authorizedCwds.current.delete(cwd);
        });
      }
    },
    [setLeafCwd, shellForLeaf, envForLeaf],
  );

  const handleFocusLeaf = useCallback(
    (tabId: number, leafId: number) => focusPane(tabId, leafId),
    [focusPane],
  );

  const handleLeafExit = useCallback(
    (leafId: number, _code: number) => {
      if (codexHoldsLeaf(leafId)) return;
      const all = tabsRef.current;
      const tab = all.find(
        (t): t is PaneBearingTab => isPaneBearingTab(t) && hasLeaf(t.paneTree, leafId),
      );
      if (tab === undefined) return;
      // Last pane of the last tab: quit instead of respawning a shell. A chat tab keeps its
      // transcript after its pane goes, so only a terminal tab ends the window.
      if (
        tab.kind === "terminal" &&
        leafIds(tab.paneTree).length === 1 &&
        all.length === 1
      ) {
        void getCurrentWindow().close();
      } else {
        closePaneByLeaf(leafId);
      }
    },
    [closePaneByLeaf],
  );

  const handleEditorDirty = useCallback(
    (id: number, dirty: boolean) => updateTab(id, { dirty }),
    [updateTab],
  );

  const handleRenameTab = useCallback(
    (id: number, title: string) => updateTab(id, { customTitle: title.trim() }),
    [updateTab],
  );

  const searchTarget = useMemo<SearchTarget>(() => {
    if (isTerminalTab && activeLeafId !== null && activeSearchAddon)
      return {
        kind: "terminal",
        addon: activeSearchAddon,
        focus: () => terminalRefs.current.get(activeLeafId)?.focus(),
      };
    if (isEditorTab && activeEditorHandle)
      return {
        kind: "editor",
        handle: activeEditorHandle,
        focus: () => activeEditorHandle.focus(),
      };
    if (isGitHistoryTab && gitHistoryHandle)
      return {
        kind: "git-history",
        handle: gitHistoryHandle,
        focus: () => {},
      };
    return null;
  }, [
    isTerminalTab,
    isEditorTab,
    isGitHistoryTab,
    activeLeafId,
    activeSearchAddon,
    activeEditorHandle,
    gitHistoryHandle,
  ]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: the palette list is rebuilt from its own inputs today; adding the two openers would rebuild it whenever their identity shifts
  const commandPaletteItems = useMemo(
    () =>
      commandPaletteOpen
        ? createCommandItems({
            tabs,
            activeId,
            searchTarget,
            explorerRoot,
            home,
            openNewTab,
            openNewBlock: openNewBlockTab,
            openNewPrivate: openNewPrivateTab,
            openNewEditor: () => setNewEditorOpen(true),
            openNewPreview: () => openPreviewTab(""),
            openProjects,
            openGitGraph: openGitGraphFromContext,
            toggleSourceControl: toggleRightPanel,
            closeActiveTabOrPane: handleCloseTabOrPane,
            splitPaneRight: () => splitActivePaneInActiveTab("row"),
            splitPaneDown: () => splitActivePaneInActiveTab("col"),
            focusSearch: () => searchInlineRef.current?.focus(),
            focusExplorerSearch: () => explorerRef.current?.focusSearch(),
            toggleSidebar,
            toggleHiddenFiles,
            openSettings: () => void openSettingsWindow(),
            openKeyboardShortcuts: () => void openSettingsWindow("shortcuts"),
          })
        : [],
    [
      commandPaletteOpen,
      tabs,
      activeId,
      searchTarget,
      explorerRoot,
      home,
      openNewTab,
      openNewBlockTab,
      openNewPrivateTab,
      openPreviewTab,
      openGitGraphFromContext,
      toggleRightPanel,
      handleCloseTabOrPane,
      splitActivePaneInActiveTab,
      toggleSidebar,
      toggleHiddenFiles,
    ],
  );

  const pendingEditorNavigation = useRef<
    Map<number, { line?: number; focus: boolean }>
  >(new Map());
  const openContentHit = useCallback(
    (path: string, line: number) => {
      const id = openFileTab(path, true);
      if (id == null) return;
      const h = editorRefs.current.get(id);
      if (h) h.gotoLine(line);
      else pendingEditorNavigation.current.set(id, { line, focus: true });
    },
    [openFileTab],
  );

  // `target.side` (open to the side) has no host support yet: plain open.
  const openPaletteFile = useCallback(
    (path: string, target: OpenFileTarget) => {
      if (target.line !== undefined) openContentHit(path, target.line);
      else handleOpenFile(path, true);
    },
    [openContentHit, handleOpenFile],
  );

  const openControlFile = useCallback(
    ({
      path,
      line,
      focus,
    }: {
      path: string;
      line?: number;
      focus: boolean;
    }) => {
      const id = openFileTab(path, true, { activate: focus });
      const editor = editorRefs.current.get(id);
      if (line !== undefined) {
        if (editor) editor.gotoLine(line, { focus });
        else pendingEditorNavigation.current.set(id, { line, focus });
      } else if (focus) {
        if (editor) editor.focus();
        else pendingEditorNavigation.current.set(id, { focus: true });
      }
      return id;
    },
    [openFileTab],
  );

  useControlBridge({
    ready: tabsHydrated && launchCwdResolved,
    tabsRef,
    activeTabIdRef: activeIdRef,
    onOpen: openControlFile,
  });

  useEffect(() => {
    setLspNavigator({ openFile: openContentHit });
    return () => setLspNavigator(null);
  }, [openContentHit]);

  const insertHistoryCommand = useMemo(
    () =>
      isTerminalTab && activeLeafId !== null
        ? (cmd: string) => {
            writeToSession(activeLeafId, cmd);
            terminalRefs.current.get(activeLeafId)?.focus();
          }
        : null,
    [isTerminalTab, activeLeafId],
  );

  /**
   * Follow-up toast once the screenshot is saved.
   *
   * "Insert path" only shows on a terminal tab: anywhere else the button has
   * nowhere to insert, so it is better to omit it than to offer a dead click.
   * It inserts raw text without a trailing newline: the user usually wants to
   * keep typing arguments.
   */
  useEffect(() => {
    let disposed = false;
    let stops: Array<() => void> = [];
    const canInsert = isTerminalTab && activeLeafId !== null;
    const insertPath = (path: string) => {
      if (activeLeafId === null) return;
      // Use bracketed paste so a path with spaces or CJK is not parsed as a command.
      pasteIntoSession(activeLeafId, path);
      terminalRefs.current.get(activeLeafId)?.focus();
    };
    void (async () => {
      const offSaved = await listen<WireScreenshotSaved>(
        "screenshot:saved",
        (event) => {
          const saved = event.payload;
          toast.success(t("screenshot.saved"), {
            description: saved.clipboardError
              ? t("screenshot.notCopied", {
                  path: saved.path,
                  error: saved.clipboardError,
                })
              : t("screenshot.copied", { path: saved.path }),
            action: canInsert
              ? {
                  label: t("screenshot.insertPath"),
                  onClick: () => insertPath(saved.path),
                }
              : undefined,
          });
        },
      );
      const offFailed = await listen<string>("screenshot:failed", (event) => {
        toast.error(t("screenshot.failed", { error: event.payload }));
      });
      if (disposed) {
        offSaved();
        offFailed();
        return;
      }
      stops = [offSaved, offFailed];
    })();
    return () => {
      disposed = true;
      for (const stop of stops) stop();
    };
  }, [t, activeLeafId, isTerminalTab]);

  const shell = (
    <ThemeProvider>
      <TooltipProvider>
        {BenchBridge && (
          <Suspense fallback={null}>
            <BenchBridge
              tabs={tabs}
              activeId={activeId}
              booted={booted}
              setActiveId={setActiveId}
              newTab={newTab}
              newBlockTab={newBlockTab}
              newAgentGroupTab={newAgentGroupTab}
              splitActivePane={splitActivePane}
              closeTab={closeTab}
              readBuffer={(leafId, maxLines) =>
                terminalRefs.current.get(leafId)?.getBuffer(maxLines) ?? null
              }
            />
          </Suspense>
        )}
        <div className="relative flex h-screen flex-col overflow-hidden bg-frame text-foreground">
          {!zenMode && (
            <Header
              tabs={tabs}
              activeId={activeId}
              onSelect={setActiveId}
              onNew={openNewTab}
              onNewTerminal={openTerminalChoice}
              onNewBlock={openNewBlockTab}
              onNewPrivate={openNewPrivateTab}
              onNewPreview={openNewPreviewTab}
              onNewEditor={openNewEditorDialog}
              onNewGitGraph={openGitGraphFromContext}
              onOpenProjectsPanel={openProjects}
              onOpenNotes={openNotes}
              onClose={handleClose}
              onCloseTabsToRight={handleCloseTabsToRight}
              onCloseOtherTabs={handleCloseOtherTabs}
              onPin={pinTab}
              onRename={handleRenameTab}
              onReorder={reorderTabByGap}
              onToggleChatView={switchTabView}
              onToggleSidebar={toggleSidebar}
              onToggleGitPanel={toggleRightPanel}
              onScreenshot={startScreenshot}
              onOpenCommandPalette={openCommandPaletteFromHeader}
              onOpenSettings={openSettingsFromHeader}
              onOpenUsage={openUsageFromHeader}
              onOverrideLanguage={setOverrideLanguage}
            />
          )}

          <main ref={setShellRow} className="zoom-content flex min-h-0 flex-1 flex-col">
            <ResizablePanelGroup
              orientation="horizontal"
              // The window's own margin lives here, on the row, and not on the regions: it used to be
              // the sidebar's `pl-2` and the right panel's `pr-2`, so collapsing either one took the
              // margin with it and the pane met the window flush (reported with two screenshots).
              // The row always exists, so the margin always does.
              className="min-h-0 flex-1 px-2"
              // One flag for the group: while either side is being toggled its width change is drawn
              // as a slide, and every panel in the row moves with it - so the terminal growing as the
              // sidebar closes is part of the same motion rather than a jump after it.
              data-panel-slide={sidebarSliding || rightSliding ? "" : undefined}
              onTransitionEnd={(event) => {
                // `flex-grow` is the only thing this animates, and the event bubbles up from the
                // panels themselves.
                if (event.propertyName !== "flex-grow") return;
                endSidebarSlide();
                endRightSlide();
              }}
              onLayoutChanged={(_, { isUserInteraction }) => {
                const width = sidebarRef.current?.getSize().inPixels ?? 0;
                persistSidebarWidth(width, isUserInteraction);
                const rightWidth =
                  rightPanelRef.current?.getSize().inPixels ?? 0;
                persistRightWidth(rightWidth, isUserInteraction);
              }}
            >
              <ResizablePanel
                id="sidebar"
                panelRef={sidebarRef}
                defaultSize={
                  initialSidebarCollapsed
                    ? "0px"
                    : `${sidebarWidthRef.current}px`
                }
                minSize={`${SIDEBAR_MIN_WIDTH}px`}
                maxSize={`${SIDEBAR_MAX_WIDTH}px`}
                collapsible
                collapsedSize={0}
                onResize={(size) => {
                  persistSidebarCollapsed(size.inPixels <= 0);
                }}
              >
                <div data-shell="sidebar" className="h-full min-h-0 pr-0.5">
                  <div className="verta-pane flex h-full min-h-0 flex-col">
                    <div
                      key={sidebarView}
                      className="min-h-0 flex-1 verta-panel-in"
                    >
                      {sidebarView === "launcher" ? (
                        <LauncherPanel
                          activeSessionId={activeSessionId}
                          onOpenSession={handleOpenSession}
                          onOpenChat={handleOpenChat}
                          onOpenWorktree={handleOpenWorktree}
                          tabs={tabs}
                          workspaceRoot={explorerRoot}
                        />
                      ) : sidebarView === "explorer" ? (
                        <FileExplorer
                          ref={explorerRef}
                          rootPath={explorerRoot}
                          gitStatus={
                            explorerGitDecorations ? sourceControl.status : null
                          }
                          activeFilePath={explorerActiveFilePath}
                          onOpenFile={handleOpenFile}
                          onPathRenamed={handleExplorerPathRenamed}
                          onPathsDeleted={handlePathsDeleted}
                          canReplacePath={canReplaceExplorerPath}
                          onRevealInTerminal={cdInNewTab}
                          onOpenWithAgent={handleNewFolderSession}
                          onOpenInSourceControl={
                            handleOpenRepositoryInSourceControl
                          }
                          onOpenGitHistory={handleOpenGitHistoryForPath}
                          pathDropTarget={terminalPathDropTarget}
                          visible={!sidebarCollapsed}
                        />
                      ) : null}
                    </div>
                    <SidebarRail
                      activeView={sidebarView}
                      onSelectView={persistSidebarView}
                    />
                  </div>
                </div>
              </ResizablePanel>
              {/* The seam this separator closes, by the region on its left/right: with that region gone the
                  stylesheet takes the separator's width away (see the seam rules in `globals.css`). */}
              <ResizableHandle
                data-seam="sidebar"
                className="w-1 rounded-full bg-transparent transition-colors duration-[var(--dur-fast)] after:w-4 hover:bg-border"
              />
              <ResizablePanel id="workspace" defaultSize="78%" minSize="30%">
                {/* Both seams share the same padding (0.5 each) so sidebar↔terminal
                    and terminal↔Git look equally wide; the window's own margin is the
                    row's (`px-2` on the panel group), so collapsing either panel cannot
                    take it away and leave the pane flush against the window. */}
                <div data-shell="workspace" className="h-full min-h-0 px-0.5">
                  <div className="verta-pane flex h-full min-h-0 flex-col">
                    {/* `relative` is for the find box: it floats over the workspace's top-right
                        corner while it is open, instead of standing in the header and pushing the
                        pane down. It is inside this box, not the shell, so an open Git panel to the
                        right does not end up underneath it. */}
                    <div className="relative min-h-0 flex-1">
                      <WorkspaceSurface
                        tabs={tabs}
                        activeId={activeId}
                        activeTab={activeTab}
                        registerTerminalHandle={registerTerminalHandle}
                        onSearchReady={handleSearchReady}
                        onCwd={handleTerminalCwd}
                        onExit={handleLeafExit}
                        onFocusLeaf={handleFocusLeaf}
                        registerEditorHandle={registerEditorHandle}
                        onEditorDirtyChange={handleEditorDirty}
                        onEditorCloseTab={disposeTab}
                        registerPreviewHandle={registerPreviewHandle}
                        onPreviewUrlChange={handlePreviewUrl}
                        onOpenCommitFile={openCommitFileDiffTab}
                        onGitHistorySearchHandle={setGitHistoryHandle}
                        onSetMarkdownView={setMarkdownView}
                        onOpenProject={openProject}
                        onOpenProjectTerminal={handleOpenProjectTerminal}
                        onOpenProjectGitGraph={handleOpenProjectGitGraph}
                        onNewProjectSession={handleNewProjectSession}
                        onProjectsSubChange={renameProjectsPanel}
                        onNotesUpdate={updateTab}
                        onChatStreaming={setChatStreaming}
                        onChatStoreMoved={restartChatTerminal}
                        sessionOpening={sessionOpeningOnScreenNow !== null}
                        sessionOpeningTool={
                          sessionOpeningOnScreenNow?.tool ?? null
                        }
                        sessionOpeningLeaves={sessionOpenings.map(
                          (start) => start.leafId,
                        )}
                      />
                      <SearchInline
                        ref={searchInlineRef}
                        target={searchTarget}
                      />
                    </div>

                    <WorkspaceInputBar
                      isBlockTab={isBlockTab}
                      isTerminalTab={isTerminalTab}
                      activeLeafId={activeLeafId}
                      cwd={activeCwd}
                      home={home}
                      shell={activeLeafShell}
                    />
                  </div>
                </div>
              </ResizablePanel>
              {/* As above, mirrored: this seam belongs to the Git panel's side of the row. */}
              <ResizableHandle
                data-seam="right"
                className="w-1 rounded-full bg-transparent transition-colors duration-[var(--dur-fast)] after:w-4 hover:bg-border"
              />
              <ResizablePanel
                id="gitPanel"
                panelRef={rightPanelRef}
                defaultSize={
                  initialRightCollapsed ? "0px" : `${rightWidthRef.current}px`
                }
                minSize={`${RIGHT_MIN_WIDTH}px`}
                maxSize={`${RIGHT_MAX_WIDTH}px`}
                collapsible
                collapsedSize={0}
                onResize={(size) => {
                  persistRightCollapsed(size.inPixels <= 0);
                }}
              >
                <div data-shell="right" className="h-full min-h-0 pl-0.5">
                  <div className="verta-pane flex h-full min-h-0 flex-col">
                    {/* The panel and the stash list below it are siblings, so this wrapper has to
                        be the column that divides the height between them: with a block wrapper
                        the panel took the whole box, the stash section was laid out past its
                        bottom edge, and `.verta-pane`'s `overflow: hidden` cut it off - it was
                        drawn nowhere. */}
                    <div className="verta-panel-in flex min-h-0 flex-1 flex-col">
                      <SourceControlPanel
                        open
                        sourceControl={sourceControl}
                        onOpenDiff={openGitDiffTab}
                        onOpenGitGraph={openGitGraphFromContext}
                        onOpenFile={handleOpenFile}
                        onNavigateToPath={cdInNewTab}
                        repositoryTarget={sourceControlRepositoryTarget}
                        onFollowRepositoryContext={
                          handleFollowRepositoryContext
                        }
                      />
                    </div>
                  </div>
                </div>
              </ResizablePanel>
            </ResizablePanelGroup>
          </main>

          {!zenMode && (
            <StatusBar
              cwd={activeCwd}
              filePath={activeFilePath}
              home={home}
              onCd={sendCd}
              privateActive={
                activePaneTab !== null &&
                activePaneTab.kind === "terminal" &&
                activePaneTab.private === true
              }
            />
          )}

          {/* Instant: the usage window takes the focus as it opens, and the compositor stops
              ticking for the window it took it from - an animated scrim stayed invisible until the
              window was clicked. */}
          <FloatingScrim open={usageWindowOpen} instant />
          <WindowVibrancyBridge />
          {IS_MAC ? <LivePageResizeBridge /> : null}
          <WindowActivityBridge
            bindFocus={bindTerminalWindowFocus}
            subscribePresentation={subscribeWindowPresentation}
          />

          <Toaster position="bottom-right" />

          {switcherState && (
            <TabSwitcherHud tabs={tabs} state={switcherState} />
          )}

          <CommandPalette
            open={commandPaletteOpen}
            onOpenChange={setCommandPaletteOpen}
            initialMode={paletteInitialMode}
            commandItems={commandPaletteItems}
            workspaceRoot={explorerRoot}
            onOpenContentHit={openContentHit}
            onOpenFile={openPaletteFile}
            insertCommand={insertHistoryCommand}
          />

          <NewEditorDialog
            open={newEditorOpen}
            onOpenChange={setNewEditorOpen}
            rootPath={explorerRoot ?? home}
            onCreated={openCreatedFile}
          />

          <UpdateNotice />

          <CloseDialogs
            tabs={tabs}
            pendingCloseTab={pendingCloseTab}
            onCancelClose={cancelClose}
            onConfirmClose={confirmClose}
            pendingTerminalCloseTab={pendingTerminalCloseTab}
            onCancelTerminalClose={cancelTerminalClose}
            onConfirmTerminalClose={confirmTerminalClose}
            pendingDeleteTabs={pendingDeleteTabs}
            onCancelDeleteClose={cancelDeleteClose}
            onConfirmDeleteClose={confirmDeleteClose}
            pendingCloseMany={pendingCloseMany}
            closeManyConfirming={closeManyConfirming}
            onCancelCloseMany={cancelCloseMany}
            onConfirmCloseMany={confirmCloseMany}
            pendingAppClose={pendingAppClose}
            onCancelAppClose={cancelAppClose}
            onConfirmAppClose={confirmAppClose}
          />
        </div>
      </TooltipProvider>
    </ThemeProvider>
  );

  return (
    <RunCommandProvider value={runInActiveTerminal}>{shell}</RunCommandProvider>
  );
}
