import type { ConversationBlock } from "@/lib/native";
import { describe, expect, it, vi } from "vitest";
import {
  isRecalled,
  loadRecalled,
  recallTurn,
  rememberRecalled,
  turnOf,
} from "./recall";

function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, value); },
  };
}

function sent(id: string, atMs: number, text = "deploy it"): ConversationBlock {
  return { id, role: "user", kind: "text", atMs, text, tool: null, raw: null };
}

describe("recalled chat messages", () => {
  it("remembers one recalled block per session without crossing sessions", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    expect(loadRecalled("pi", "ses-a")).toEqual([]);
    const recalled = rememberRecalled("pi", "ses-a", sent("block-1", 1));
    expect(recalled.map((entry) => entry.id)).toEqual(["block-1"]);
    expect(loadRecalled("pi", "ses-a").map((entry) => entry.id)).toEqual(["block-1"]);
    expect(loadRecalled("pi", "ses-b")).toEqual([]);
    expect(loadRecalled("claude", "ses-a")).toEqual([]);
  });

  it("selects the user's words and everything after them", () => {
    const user = sent("u1", 1);
    const thought: ConversationBlock = { ...sent("a1", 2), role: "assistant", text: "thinking" };
    const reply: ConversationBlock = { ...sent("a2", 3), role: "assistant", text: "done" };
    const next = sent("u2", 4);
    // A rewind takes the point and every turn after it: leaving a later turn behind would leave a
    // reply to a question the reader has just taken back.
    expect(turnOf([user, thought, reply, next], user).map((block) => block.id)).toEqual([
      "u1",
      "a1",
      "a2",
      "u2",
    ]);
    expect(turnOf([user, thought, reply, next], next).map((block) => block.id)).toEqual(["u2"]);
  });

  it("hides the whole turn, including the reply that follows the user's words", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const user = sent("user-1", 1);
    const reply: ConversationBlock = { ...sent("reply-1", 2), role: "assistant", text: "for sure" };
    const recalled = rememberRecalled("opencode", "ses-a", [user, reply]);
    expect(isRecalled(recalled, user)).toBe(true);
    expect(isRecalled(recalled, reply)).toBe(true);
    expect(recalled.map((entry) => entry.id)).toEqual(["user-1", "reply-1"]);
  });

  it("draws the identical words of a repeated persisted send", () => {
    // Two sends of the same words moments apart are two messages, and the store kept the one the
    // reader did not take back. A tombstone names ids, so it cannot swallow the other copy.
    vi.stubGlobal("localStorage", memoryStorage());
    const now = Date.now();
    const first = sent("u-1:0", now - 800);
    const second = sent("u-2:0", now - 400);
    const recalled = rememberRecalled("pi", "ses-a", first);
    expect(isRecalled(recalled, first)).toBe(true);
    expect(isRecalled(recalled, second)).toBe(false);
    // The other way round: taking back the later message leaves the earlier one on screen.
    const later = rememberRecalled("pi", "ses-b", second);
    expect(isRecalled(later, second)).toBe(true);
    expect(isRecalled(later, first)).toBe(false);
  });

  it("does not hide identical words the reader sent much earlier", () => {
    vi.stubGlobal("localStorage", memoryStorage());
    const now = Date.now();
    const recalled = rememberRecalled("claude", "ses-a", sent("user-7", now - 60_000));
    expect(isRecalled(recalled, sent("user-7", now - 60_000))).toBe(true);
    expect(isRecalled(recalled, sent("store-7", now - 60_500))).toBe(false);
    expect(isRecalled(recalled, sent("user-6", now - 600_000))).toBe(false);
  });

  it("draws the same words again when they are sent after the recall", () => {
    // Reported as "撤回再次发 我的输入就没了": a recall puts the words back in the box, and sending
    // them again must draw the new message rather than hide it.
    vi.stubGlobal("localStorage", memoryStorage());
    const now = Date.now();
    const recalled = rememberRecalled("claude", "ses-a", sent("user-7", now - 4000));
    expect(isRecalled(recalled, sent("user-7", now - 4000))).toBe(true);
    expect(isRecalled(recalled, sent("user-9", now + 1000))).toBe(false);
  });

  it("hides an old live tombstone by its own id, not by the words it settled as", () => {
    // A build before this one bridged an optimistic id onto the same words under another id. That
    // record is in readers' browsers, so it is read as it was written - and hides only its id. The
    // agent's echo of the same send, and a durable copy the store kept, are drawn: hiding them is a
    // local lie about a transcript the store still holds.
    const store = memoryStorage();
    vi.stubGlobal("localStorage", store);
    // The storage key is a serialized contract with every tombstone already written.
    store.setItem(
      "verta:chat:recalled-messages",
      JSON.stringify({
        "pi:ses-a": [
          { id: "live:user:1:1", text: "deploy it", atMs: 1_000, recalledAt: 2_000 },
        ],
      }),
    );
    const legacy = loadRecalled("pi", "ses-a");
    expect(legacy.map((entry) => entry.id)).toEqual(["live:user:1:1"]);
    expect(isRecalled(legacy, sent("live:user:1:1", 1_000))).toBe(true);
    // The optimistic block's own echo, under the agent's id and the same words.
    expect(isRecalled(legacy, sent("live:pi:user:2:0", 2_000))).toBe(false);
    // A durable copy written while the send was in flight.
    expect(isRecalled(legacy, sent("u-9:0", 900))).toBe(false);
    expect(isRecalled([], sent("live:pi:user:2:0", 2_000))).toBe(false);
  });

  it("hides a recalled receipt by its own id and leaves the reader's next words", () => {
    // A question's answer is a receipt this pane drew, not a message the store wrote: its words are
    // as short as "yes", so matching them would hide the next thing the reader typed.
    vi.stubGlobal("localStorage", memoryStorage());
    const answered = sent("question-answer:req-1", 1_000, "yes");
    const recalled = rememberRecalled("pi", "ses-a", answered);
    expect(isRecalled(recalled, answered)).toBe(true);
    expect(isRecalled(recalled, sent("u-1:0", 1_200, "yes"))).toBe(false);
  });
});

function answer(id: string, atMs: number, text = "done"): ConversationBlock {
  return { id, role: "assistant", kind: "text", atMs, text, tool: null, raw: null };
}

describe("taking a turn back through the store", () => {
  it("removes the persisted ids of the whole turn once, and reports the store's own count", async () => {
    const remove = vi.fn(async () => ({ removed: 2 }));
    const readLatest = vi.fn(async () => []);
    const user = sent("u1", 1_000);
    const reply = answer("a1", 2_000);
    const attempt = await recallTurn(user, [user, reply], { readLatest, remove });
    expect(remove).toHaveBeenCalledTimes(1);
    expect(remove).toHaveBeenCalledWith(["u1", "a1"]);
    expect(attempt).toEqual({ ok: true, removed: 2, turn: [user, reply] });
    // A persisted anchor needs no extra page read: its ids are already on screen.
    expect(readLatest).not.toHaveBeenCalled();
  });

  it("keeps optimistic ids out of the store call", async () => {
    const remove = vi.fn(async () => ({ removed: 1 }));
    const user = sent("u1", 1_000);
    const queued = sent("live:user:2000:1", 2_000);
    const attempt = await recallTurn(user, [user, queued], {
      readLatest: async () => [],
      remove,
    });
    expect(remove).toHaveBeenCalledWith(["u1"]);
    expect(attempt.ok).toBe(true);
  });

  it("settles nothing until the store answers", async () => {
    let release!: (outcome: { removed: number }) => void;
    const remove = vi.fn(
      () => new Promise<{ removed: number }>((resolve) => { release = resolve; }),
    );
    const user = sent("u1", 1_000);
    const pending = recallTurn(user, [user], { readLatest: async () => [], remove });
    let settled = false;
    void pending.then(() => { settled = true; });
    await Promise.resolve();
    expect(settled).toBe(false);
    release({ removed: 1 });
    expect(await pending).toEqual({ ok: true, removed: 1, turn: [user] });
  });

  it("treats a count that is not a positive whole number as no removal", async () => {
    // The count is the store's own evidence of a durable removal. `NaN <= 0`, `"2" <= 0` and
    // `undefined <= 0` are all false, so a plain guard would report a recall the store never made.
    const user = sent("u1", 1_000);
    const counts: unknown[] = [
      0,
      -1,
      1.5,
      Number.NaN,
      Number.POSITIVE_INFINITY,
      Number.NEGATIVE_INFINITY,
      "2",
      undefined,
      null,
    ];
    for (const removed of counts) {
      const remove = vi.fn(async () => ({ removed }));
      const attempt = await recallTurn(user, [user], { readLatest: async () => [], remove });
      expect(remove).toHaveBeenCalledTimes(1);
      expect(attempt).toEqual({
        ok: false,
        code: "removal-unconfirmed",
        reason: expect.any(String),
      });
    }
  });

  it("surfaces the store's own failure instead of reporting a recall", async () => {
    const user = sent("u1", 1_000);
    const attempt = await recallTurn(user, [user], {
      readLatest: async () => [],
      remove: async () => {
        throw new Error("the session file is locked");
      },
    });
    expect(attempt).toEqual({
      ok: false,
      code: "store-failed",
      reason: "Error: the session file is locked",
    });
  });

  it("refuses a message that is not on the transcript", async () => {
    // A missing anchor used to read as "nothing was on screen before it", which emptied the one
    // guard that excluded an identical message already drawn.
    const absent = sent("u-404", 1_000);
    const remove = vi.fn(async () => ({ removed: 1 }));
    const readLatest = vi.fn(async () => [absent]);
    const attempt = await recallTurn(absent, [sent("u1", 2_000)], { readLatest, remove });
    expect(attempt).toEqual({
      ok: false,
      code: "anchor-absent",
      reason: expect.any(String),
    });
    expect(remove).not.toHaveBeenCalled();
    expect(readLatest).not.toHaveBeenCalled();
  });

  it("refuses a block that is not the reader's own message", async () => {
    const reply = answer("a1", 2_000);
    const remove = vi.fn(async () => ({ removed: 1 }));
    const attempt = await recallTurn(reply, [sent("u1", 1_000), reply], {
      readLatest: async () => [],
      remove,
    });
    expect(attempt).toEqual({
      ok: false,
      code: "anchor-not-user",
      reason: expect.any(String),
    });
    expect(remove).not.toHaveBeenCalled();
  });
});

describe("a live send the store has no id for", () => {
  const live = sent("live:user:5000:1", 5_000, "deploy it");

  /** A store that records every call, so a refusal can be proved to have sent nothing. */
  function spyStore(page: readonly ConversationBlock[]) {
    const readLatest = vi.fn(async () => page);
    const remove = vi.fn(async () => ({ removed: 1 }));
    return { readLatest, remove };
  }

  function expectRefused(attempt: Awaited<ReturnType<typeof recallTurn>>, store: ReturnType<typeof spyStore>) {
    expect(attempt).toEqual({
      ok: false,
      code: "not-yet-stored",
      reason: expect.stringMatching(/retry|refresh/i),
    });
    // Nothing was written to the store, and no page was even read to guess from.
    expect(store.remove).not.toHaveBeenCalled();
    expect(store.readLatest).not.toHaveBeenCalled();
  }

  it("is refused rather than resolved to a later identical send", async () => {
    // The reviewed bug: the real copy had fallen out of the newest page, and a *later* message with
    // the same words was taken for this send - then removed with its whole turn.
    const later = sent("u-20:0", 9_050, "deploy it");
    const store = spyStore([later]);
    expectRefused(await recallTurn(live, [live], store), store);
  });

  it("is refused rather than resolved to an earlier identical send", async () => {
    const earlier = sent("u-8:0", 4_000, "deploy it");
    const store = spyStore([earlier]);
    expectRefused(await recallTurn(live, [live], store), store);
  });

  it("is refused when the newest page does not reach back to the send", async () => {
    const truncated = [answer("a-40:0", 90_000), sent("u-41:0", 91_000, "later words")];
    const store = spyStore(truncated);
    expectRefused(await recallTurn(live, [live], store), store);
  });

  it("is refused rather than choosing between two identical copies", async () => {
    const first = sent("u-8:0", 4_900, "deploy it");
    const second = sent("u-9:0", 5_100, "deploy it");
    const store = spyStore([first, second]);
    expectRefused(await recallTurn(live, [live], store), store);
  });

  it("is refused for a question's answer too", async () => {
    const answered = sent("question-answer:req-1", 5_000, "yes");
    const store = spyStore([sent("u-9:0", 5_100, "yes")]);
    expectRefused(await recallTurn(answered, [answered], store), store);
  });
});
