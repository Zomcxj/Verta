import { create } from "zustand";

/**
 * Whether each chat pane's session is working right now.
 *
 * The tab strip draws a chat tab's state marker from this, and the pane itself is the only thing
 * that knows: a chat tab has no pty, so the terminal module's activity store - which is keyed by
 * pty - has nothing to say about it. Writing it here rather than lifting the pane's whole live
 * state into the store keeps one boolean per session moving instead of every block.
 */
type ChatActivityState = {
  /** Only sessions a pane has reported on exist here; a missing key means "nothing to say". */
  running: Record<string, boolean>;
  setRunning: (sessionId: string, running: boolean) => void;
  forget: (sessionId: string) => void;
};

export const useChatActivityStore = create<ChatActivityState>((set) => ({
  running: {},
  setRunning: (sessionId, running) =>
    set((state) =>
      state.running[sessionId] === running
        ? state
        : { running: { ...state.running, [sessionId]: running } },
    ),
  forget: (sessionId) =>
    set((state) => {
      if (!(sessionId in state.running)) return state;
      const next = { ...state.running };
      delete next[sessionId];
      return { running: next };
    }),
}));
