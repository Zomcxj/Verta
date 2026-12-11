import { create } from "zustand";
import type { SessionPanel } from "@/lib/native";

/**
 * The parts of a session's background work that belong to the session, not to the tab that happens
 * to be showing it.
 *
 * The same pi session can be open in two chat tabs. The rows are read from one store, so the tabs
 * must agree on which of them the reader stopped, and only one floating job window can be open for
 * that session. Keeping those in the pane made the second tab a second copy of the truth.
 */
export type ChatJobView = {
  title: string;
  text: string;
  job: SessionPanel["jobs"][number];
  loading: boolean;
  failed?: boolean;
};

export type ChatPanelEntry = {
  panel: SessionPanel | null;
  error: string | null;
  /** Job ids stopped from this session's strip, shared by every tab showing it. */
  stopped: string[];
  job: ChatJobView | null;
  /** The newest job read, so a slow answer to an older row cannot land in the new one. */
  jobRequest: number;
  /** How many mounted panes currently show this session. */
  visible: number;
};

const EMPTY: ChatPanelEntry = {
  panel: null,
  error: null,
  stopped: [],
  job: null,
  jobRequest: 0,
  visible: 0,
};

type ChatPanelStore = {
  entries: Record<string, ChatPanelEntry>;
  setPanel: (key: string, panel: SessionPanel) => void;
  setError: (key: string, error: string) => void;
  stopTask: (key: string, id: string) => void;
  openJob: (key: string, job: SessionPanel["jobs"][number]) => number;
  commitJob: (key: string, request: number, jobId: string, text: string, failed?: boolean, pending?: boolean) => void;
  refreshJob: (key: string, jobId: string, text: string, pending?: boolean) => void;
  closeJob: (key: string) => void;
  closeJobIfUnseen: (key: string) => void;
  enter: (key: string) => void;
  leave: (key: string) => void;
  forget: (key: string) => void;
};

export function panelKey(tool: string, sessionId: string): string {
  return `${tool}:${sessionId}`;
}

function entryOf(state: ChatPanelStore, key: string): ChatPanelEntry {
  return state.entries[key] ?? EMPTY;
}

function update(
  state: ChatPanelStore,
  key: string,
  change: (current: ChatPanelEntry) => ChatPanelEntry,
): Pick<ChatPanelStore, "entries"> {
  const current = entryOf(state, key);
  const next = change(current);
  if (next === current) return state;
  return { entries: { ...state.entries, [key]: next } };
}

export const useChatPanelStore = create<ChatPanelStore>((set) => ({
  entries: {},
  setPanel: (key, panel) =>
    set((state) => update(state, key, (current) => ({ ...current, panel, error: null }))),
  setError: (key, error) =>
    set((state) =>
      update(state, key, (current) =>
        current.error === error ? current : { ...current, error },
      ),
    ),
  stopTask: (key, id) =>
    set((state) =>
      update(state, key, (current) =>
        current.stopped.includes(id)
          ? current
          : { ...current, stopped: [...current.stopped, id].slice(-20) },
      ),
    ),
  openJob: (key, job) => {
    let request = 0;
    set((state) => update(state, key, (current) => {
      request = current.jobRequest + 1;
      return {
        ...current,
        jobRequest: request,
        job: { title: job.title || job.id, text: "", job, loading: true },
      };
    }));
    return request;
  },
  commitJob: (key, request, jobId, text, failed = false, pending = false) =>
    set((state) =>
      update(state, key, (current) => {
        if (current.jobRequest !== request || current.job?.job.id !== jobId) return current;
        return { ...current, job: { ...current.job, text, loading: pending, failed } };
      }),
    ),
  refreshJob: (key, jobId, text, pending = false) =>
    set((state) =>
      update(state, key, (current) => {
        if (current.job?.job.id !== jobId) return current;
        if (current.job.text === text && current.job.loading === pending) return current;
        return { ...current, job: { ...current.job, text, loading: pending, failed: false } };
      }),
    ),
  closeJob: (key) =>
    set((state) =>
      update(state, key, (current) =>
        current.job === null ? current : { ...current, job: null },
      ),
    ),
  closeJobIfUnseen: (key) =>
    set((state) =>
      update(state, key, (current) =>
        current.visible === 0 && current.job !== null
          ? { ...current, job: null }
          : current,
      ),
    ),
  enter: (key) =>
    set((state) =>
      update(state, key, (current) => ({ ...current, visible: current.visible + 1 })),
    ),
  leave: (key) =>
    set((state) =>
      update(state, key, (current) =>
        current.visible === 0
          ? current
          : { ...current, visible: current.visible - 1 },
      ),
    ),
  forget: (key) =>
    set((state) => {
      if (!(key in state.entries)) return state;
      const entries = { ...state.entries };
      delete entries[key];
      return { entries };
    }),
}));

/** The entry for one session, or the shared empty entry while nothing has been read yet. */
export function useChatPanelSession(tool: string, sessionId: string): ChatPanelEntry {
  const key = panelKey(tool, sessionId);
  return useChatPanelStore((state) => state.entries[key]) ?? EMPTY;
}