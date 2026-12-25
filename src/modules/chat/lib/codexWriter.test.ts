import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { native } from "@/lib/native";
import { openTabForSession } from "@/modules/launcher/lib/openSession";
import {
  codexHoldsLeaf,
  mountCodexPanel,
  switchCodexToCli,
  switchCodexToPanel,
} from "./codexWriter";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@/modules/workspace", () => ({ LOCAL_WORKSPACE: { kind: "local" } }));

function deferred() {
  let resolve!: () => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<void>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

const ipc = vi.mocked(invoke);
beforeEach(() => {
  ipc.mockReset().mockResolvedValue(undefined);
});

describe("Codex CLI to panel", () => {
  it.each(["terminal", "chat"] as const)("keeps the %s leaf until stop is confirmed, including on a second click", async (kind) => {
    const stop = deferred();
    const events: string[] = [];
    const options = {
      sessionId: `from-${kind}`, kind, leafId: kind === "chat" ? 2 : 1, ptyId: 52,
      stop: native.ptyCodexHandoff,
      current: () => true,
      show: () => events.push("panel"),
      replace: () => events.push("new leaf"),
    };
    ipc.mockReturnValueOnce(stop.promise);
    const first = switchCodexToPanel(options);
    const second = switchCodexToPanel(options);
    expect(events).toEqual([]);
    expect(codexHoldsLeaf(options.leafId)).toBe(true);
    expect(codexHoldsLeaf(99)).toBe(false);
    expect(ipc.mock.calls).toEqual([["pty_codex_handoff", { id: 52 }]]);
    stop.resolve();
    await Promise.all([first, second]);
    expect(events).toEqual(kind === "terminal" ? ["panel", "new leaf"] : ["new leaf", "panel"]);
  });

  it("refuses a missing PTY, leaves the old leaf on timeout and allows retry", async () => {
    const options = {
      sessionId: "retry", kind: "terminal" as const, leafId: 3, ptyId: 53,
      stop: vi.fn().mockRejectedValueOnce(new Error("timeout")).mockResolvedValue(undefined),
      current: () => true, show: vi.fn(), replace: vi.fn(),
    };
    await expect(switchCodexToPanel({ ...options, ptyId: null })).rejects.toThrow();
    expect(options.stop).not.toHaveBeenCalled();
    await expect(switchCodexToPanel(options)).rejects.toThrow("timeout");
    expect(options.show).not.toHaveBeenCalled();
    expect(options.replace).not.toHaveBeenCalled();
    expect(codexHoldsLeaf(3)).toBe(false);
    await switchCodexToPanel(options);
    expect(options.show).toHaveBeenCalledOnce();
  });

  it("does not commit to a tab replaced while native was stopping", async () => {
    const show = vi.fn();
    const replace = vi.fn();
    await switchCodexToPanel({
      sessionId: "replaced", kind: "chat", leafId: 4, ptyId: 54,
      stop: async () => {}, current: () => false, show, replace,
    });
    expect(show).not.toHaveBeenCalled();
    expect(replace).not.toHaveBeenCalled();
  });

  it.each(["terminal", "chat"])("finds a Codex chat tab in %s view instead of opening another writer", (view) => {
    const existing = { kind: "chat", tool: "codex", id: 5, sessionId: "reopen", view };
    expect(openTabForSession([existing], "reopen")).toBe(existing);
    expect(openTabForSession([{ ...existing, tool: "pi" }], "reopen")).toBeUndefined();
  });
});

describe("Codex panel to CLI", () => {
  it("does not write model or effort options while the panel is yielded to the CLI", async () => {
    const id = "options-handoff";
    const detach = mountCodexPanel(id);
    const close = deferred();
    const move = switchCodexToCli(id, () => close.promise, vi.fn());

    const result = await Promise.allSettled([native.codexSetOptions(id, "gpt-test", "high")]);
    close.resolve();
    await move;

    expect(ipc).not.toHaveBeenCalled();
    expect(result[0]?.status).toBe("rejected");
    detach();
  });

  it("does not let a yielded panel interrupt the CLI-owned Codex turn", async () => {
    const id = "interrupt-handoff";
    const detach = mountCodexPanel(id);
    const close = deferred();
    const move = switchCodexToCli(id, () => close.promise, vi.fn());

    const result = await Promise.allSettled([native.codexInterrupt(id)]);
    close.resolve();
    await move;

    expect(ipc).not.toHaveBeenCalled();
    expect(result[0]?.status).toBe("rejected");
    detach();
  });

  it("does not let a yielded panel answer a CLI-owned Codex approval", async () => {
    const id = "approval-handoff";
    const detach = mountCodexPanel(id);
    const close = deferred();
    const move = switchCodexToCli(id, () => close.promise, vi.fn());

    const result = await Promise.allSettled([native.codexPermissionReply(id, "request", "reject")]);
    close.resolve();
    await move;

    expect(ipc).not.toHaveBeenCalled();
    expect(result[0]?.status).toBe("rejected");
    detach();
  });

  it("drains state, recall and send before closing; late settings and user calls cannot resume behind the CLI", async () => {
    const id = "drain";
    const unmount = mountCodexPanel(id);
    const state = deferred();
    const recall = deferred();
    const send = deferred();
    const close = deferred();
    const start = vi.fn();
    ipc.mockImplementation((command) => ({
      codex_state: state.promise, chat_recall: recall.promise, codex_send: send.promise,
      codex_close: close.promise,
    })[command] ?? Promise.resolve());
    const calls = () => [native.codexState(id, "cwd"), native.chatRecall("codex", id, ["a"]), native.codexSend(id, "cwd", "hi", [])];
    const admitted = calls();
    const move = () => switchCodexToCli(id, () => native.codexClose(id), start);
    const first = move();
    const second = move();
    expect(ipc).toHaveBeenCalledTimes(3);
    state.resolve();
    send.resolve();
    await Promise.all([admitted[0], admitted[2]]);
    expect(ipc).toHaveBeenCalledTimes(3);
    recall.resolve();
    await Promise.all(admitted);
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("codex_close", { sessionId: id }));
    expect(start).not.toHaveBeenCalled();
    await expect(native.codexState(id, "cwd")).rejects.toThrow();
    close.resolve();
    await Promise.all([first, second]);
    expect(start).toHaveBeenCalledOnce();
    for (const call of calls()) await expect(call).rejects.toThrow();
    expect(ipc).toHaveBeenCalledTimes(4);
    unmount();
    const remount = mountCodexPanel(id);
    await native.codexState(id, "cwd");
    expect(ipc).toHaveBeenCalledTimes(5);
    remount();
  });

  it("releases the panel on failed close and keeps unrelated sessions and tools independent", async () => {
    const unmount = mountCodexPanel("failed");
    const other = mountCodexPanel("other");
    const close = deferred();
    const start = vi.fn();
    const move = switchCodexToCli("failed", () => close.promise, start);
    await native.codexState("other", "cwd");
    await native.chatRecall("pi", "failed", ["a"]);
    await expect(native.codexState("failed", "cwd")).rejects.toThrow();
    close.reject(new Error("failed"));
    await expect(move).rejects.toThrow("failed");
    expect(start).not.toHaveBeenCalled();
    await native.codexState("failed", "cwd");
    await switchCodexToCli("failed", async () => {}, start);
    expect(start).toHaveBeenCalledOnce();
    unmount();
    other();
  });

  it("keeps a late settings refresh out after unmount, and waits for cleanup on a fast reopen", async () => {
    const id = "detach";
    const state = deferred();
    const close = deferred();
    const closing = vi.fn(() => close.promise);
    ipc.mockReturnValueOnce(state.promise);
    const detach = mountCodexPanel(id, closing);
    const admitted = native.codexState(id, "cwd");
    detach();
    expect(closing).not.toHaveBeenCalled();
    await expect(native.codexState(id, "cwd")).rejects.toThrow();
    const next = mountCodexPanel(id);
    const fresh = native.codexState(id, "cwd");
    state.resolve();
    await admitted;
    await vi.waitFor(() => expect(closing).toHaveBeenCalledOnce());
    expect(ipc).toHaveBeenCalledOnce();
    close.resolve();
    await fresh;
    expect(ipc).toHaveBeenCalledTimes(2);
    next();
  });

  it("does not double-close or lose a still-mounted panel if CLI attachment fails", async () => {
    const id = "attach";
    const release = vi.fn(async () => {});
    const detach = mountCodexPanel(id, release);
    const move = () => switchCodexToCli(id, release, () => { throw new Error("not attached"); });
    await expect(move()).rejects.toThrow("not attached");
    await native.codexState(id, "cwd");
    await switchCodexToCli(id, release, () => {});
    detach();
    await expect(native.codexState(id, "cwd")).rejects.toThrow();
    expect(release).toHaveBeenCalledTimes(2);
  });

  it("does not leave a restored tab stranded if its pane mounts while switching", async () => {
    const id = "cold";
    const close = deferred();
    const start = vi.fn();
    const move = switchCodexToCli(id, () => close.promise, start);
    const detach = mountCodexPanel(id);
    close.resolve();
    await move;
    expect(start).toHaveBeenCalledOnce();
    await expect(native.codexState(id, "cwd")).rejects.toThrow();
    detach();
  });

  it("cannot start the CLI after its panel is replaced during cleanup", async () => {
    const id = "removed";
    const close = deferred();
    const start = vi.fn();
    const detach = mountCodexPanel(id);
    const move = switchCodexToCli(id, () => close.promise, start);
    detach();
    const next = mountCodexPanel(id);
    const fresh = native.codexState(id, "cwd");
    close.resolve();
    await move;
    await fresh;
    expect(start).not.toHaveBeenCalled();
    expect(ipc).toHaveBeenCalledOnce();
    next();
  });
});
