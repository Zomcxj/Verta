import { describe, expect, it } from "vitest";
import { optimisticUser } from "./optimistic";

describe("the block for a message just sent", () => {
  it("draws a user text block at the time it was sent", () => {
    expect(optimisticUser("hello", 1_700_000_000_000)).toMatchObject({
      role: "user",
      kind: "text",
      text: "hello",
      atMs: 1_700_000_000_000,
      tool: null,
      raw: null,
    });
  });

  it("gives two messages sent in the same millisecond their own identity", () => {
    // React keys the transcript on this id: two blocks sharing one would collapse into a single
    // row until the store's own copy replaced them.
    const first = optimisticUser("one", 42);
    const second = optimisticUser("one", 42);
    expect(first.id).not.toBe(second.id);
  });

  it("keeps the sent text as written, without trimming or rewriting it", () => {
    const text = "  keep\n\nthe spacing  ";
    expect(optimisticUser(text, 1).text).toBe(text);
  });
});
