import { useCallback, useEffect, useMemo, useRef } from "react";
import { isPaneBearingTab, type Tab } from "./useTabs";

type Result = {
  explorerRoot: string | null;
  inheritedCwdForNewTab: () => string | undefined;
};

/**
 * The directory the terminal surface of this tab stands in.
 *
 * A chat tab is one tab with two surfaces; when its terminal view is the one on screen, new
 * terminals and the explorer belong to that pane's directory, not to whatever terminal was opened
 * last. The transcript view carries no terminal surface, so it contributes nothing here.
 */
function terminalCwd(tab: Tab | undefined): string | undefined {
  if (!tab || !isPaneBearingTab(tab)) return undefined;
  if (tab.kind === "terminal") return tab.cwd;
  return tab.view === "terminal" ? tab.cwd : undefined;
}

export function useWorkspaceCwd(
  activeTab: Tab | undefined,
  tabs: Tab[],
  home: string | null,
): Result {
  const lastTerminalCwd = useRef<string | null>(null);
  const activeCwd = terminalCwd(activeTab);

  useEffect(() => {
    if (activeCwd) lastTerminalCwd.current = activeCwd;
  }, [activeCwd]);

  const explorerRoot = useMemo<string | null>(() => {
    if (activeCwd) return activeCwd;
    if (lastTerminalCwd.current) return lastTerminalCwd.current;
    const anyCwd = tabs.map(terminalCwd).find((cwd) => cwd !== undefined);
    if (anyCwd) return anyCwd;
    return home;
  }, [activeCwd, tabs, home]);

  const inheritedCwdForNewTab = useCallback((): string | undefined => {
    if (activeCwd) return activeCwd;
    // Editor tabs inherit the last terminal's cwd (or workspace home), not the file's folder;
    // opening a new terminal from a file shouldn't hijack the user's working directory context.
    return lastTerminalCwd.current ?? home ?? undefined;
  }, [activeCwd, home]);

  return { explorerRoot, inheritedCwdForNewTab };
}