type ReturnToPanel = {
  sessionId: string;
  kind: "terminal" | "chat";
  leafId: number;
  ptyId: number | null;
  stop: (id: number) => Promise<void>;
  current: () => boolean;
  show: () => void;
  replace: () => number | null;
};

type Panel = { pending: Set<Promise<unknown>>; yielded: boolean };
const panels = new Map<string, Panel>();
const closing = new Map<string, Promise<void>>();
const switching = new Set<string>();
const heldLeaves = new Set<number>();

// An invoke can still be waiting in the native blocking queue when close is dispatched.
// Stop admitting work first, then wait even for calls that fail after starting an owner.
function release(sessionId: string, panel: Panel | undefined, close: () => Promise<void>) {
  const previous = closing.get(sessionId);
  const drain = Promise.allSettled([previous, ...(panel?.pending ?? [])]);
  const done = drain.then(close).finally(() => {
    if (closing.get(sessionId) === done) closing.delete(sessionId);
  });
  closing.set(sessionId, done);
  return done;
}

export function mountCodexPanel(sessionId: string, close?: () => Promise<void>) {
  const panel: Panel = { pending: new Set(), yielded: false };
  panels.set(sessionId, panel);
  return () => {
    if (panels.get(sessionId) !== panel) return;
    panels.delete(sessionId);
    if (!panel.yielded && close) void release(sessionId, panel, close);
  };
}

export function codexPanelOwnsWriter(sessionId: string) {
  return panels.get(sessionId)?.yielded === false && !switching.has(sessionId);
}

export async function withCodexPanel<T>(sessionId: string, run: () => Promise<T>): Promise<T> {
  const panel = panels.get(sessionId);
  if (!panel || panel.yielded) throw new Error("此会话的面板已关闭或正在切换");
  const start = () => {
    if (panels.get(sessionId) !== panel || !codexPanelOwnsWriter(sessionId)) {
      throw new Error("此会话已切换到终端或正在切换，请稍后重试");
    }
    return run();
  };
  const previous = closing.get(sessionId);
  const call = previous ? previous.then(start) : start();
  panel.pending.add(call);
  try {
    return await call;
  } finally {
    panel.pending.delete(call);
  }
}

export function codexHoldsLeaf(leafId: number) {
  return heldLeaves.has(leafId);
}

export async function switchCodexToPanel({ sessionId, kind, leafId, ptyId, stop, current, show, replace }: ReturnToPanel) {
  if (switching.has(sessionId)) return;
  if (ptyId === null) throw new Error("无法确认终端进程，请稍后重试");
  switching.add(sessionId);
  heldLeaves.add(leafId);
  try {
    await stop(ptyId);
    if (!current()) return;
    // A terminal-first tab must become a chat tab before it can acquire a fresh chat leaf.
    if (kind === "terminal") show();
    if (replace() === null) throw new Error("无法替换终端窗格");
    if (kind === "chat") show();
  } finally {
    heldLeaves.delete(leafId);
    switching.delete(sessionId);
  }
}

export async function switchCodexToCli(sessionId: string, close: () => Promise<void>, start: () => void) {
  const panel = panels.get(sessionId);
  if (switching.has(sessionId) || panel?.yielded) return;
  switching.add(sessionId);
  if (panel) panel.yielded = true;
  try {
    await release(sessionId, panel, close);
    const live = panels.get(sessionId);
    if (panel && live !== panel) return;
    // A cold tab can mount its panel during close. Its first reads are waiting on the
    // same barrier and must see the yield before any of them reaches native.
    if (live) live.yielded = true;
    start();
  } catch (failure) {
    const live = panels.get(sessionId);
    if (live) live.yielded = false;
    throw failure;
  } finally {
    switching.delete(sessionId);
  }
}
