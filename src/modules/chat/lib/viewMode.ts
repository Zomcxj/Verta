import type { ChatView } from "@/modules/tabs/lib/useTabs";

export type ViewLike = {
  view?: ChatView;
  streaming?: boolean;
};

export function nextView(view: ChatView = "chat"): ChatView {
  return view === "chat" ? "terminal" : "chat";
}

/**
 * Whether the terminal view may be opened over the transcript.
 *
 * A reply that is still streaming is being written into the transcript, and the reader has to be
 * able to see it arrive: opening the terminal over it hides the one thing that is moving.
 */
export function canSwitchToTerminal(tab: ViewLike): boolean {
  return !tab.streaming;
}

/**
 * Whether the transcript may be shown again, over a terminal that is running something.
 *
 * Always. This used to be refused whenever the pane had a foreground process, which is wrong twice
 * over: the surface being switched to is the transcript, which has no process to disturb, and the
 * pane is not torn down - `TerminalStack` keeps every pane mounted and hides the layer - so the
 * command the reader started keeps running and is there when they switch back. Refusing left a chat
 * tab stuck on its terminal for as long as the agent ran, which is exactly the case the switch exists
 * to serve. A guard that asks about foreground processes belongs on closing a tab, not on looking
 * away from one.
 */
export function canSwitchToChat(): boolean {
  return true;
}

export function blockedReason(
  tab: ViewLike,
  target: ChatView,
): "streaming" | null {
  if (target === "terminal" && !canSwitchToTerminal(tab)) return "streaming";
  return null;
}