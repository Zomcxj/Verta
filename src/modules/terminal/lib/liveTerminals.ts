import {
  isPaneBearingTab,
  type PaneBearingTab,
  type Tab,
} from "@/modules/tabs/lib/useTabs";

export { isPaneBearingTab };

/**
 * Tabs whose panes TerminalStack mounts: terminal tabs, and chat tabs once their terminal view has
 * been opened. Cold tabs (restored, not yet activated) are excluded so no PTY is spawned until
 * first activation.
 */
export function selectLiveTerminals(tabs: Tab[]): PaneBearingTab[] {
  return tabs.filter(
    (tab): tab is PaneBearingTab => isPaneBearingTab(tab) && !tab.cold,
  );
}

/**
 * Whether this tab's terminal pane is the surface on screen.
 *
 * A terminal tab's pane always is. A chat tab's pane is only on screen in its terminal view: the
 * chat surface is a layer of its own, and showing both would put the transcript and the shell in
 * the same place.
 */
export function usesTerminalLayer(tab: Tab | undefined): boolean {
  if (!tab || tab.cold) return false;
  if (tab.kind === "terminal") return true;
  if (tab.kind !== "chat") return false;
  return tab.view === "terminal" && isPaneBearingTab(tab);
}