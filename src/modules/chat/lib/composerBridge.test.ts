import { describe, expect, it } from "vitest";
import { boxDelta, boxLine, rememberBox, takeBox } from "./composerBridge";

const plain = (path: string) => path;

describe("the box across the chat tab's two views", () => {
  it("hands the box over once per switch", () => {
    rememberBox(41, { text: "deploy it", paths: [] });
    expect(takeBox(41)?.text).toBe("deploy it");
    expect(takeBox(41)).toBeNull();
  });

  it("types a line that the agent's prompt can take", () => {
    // A newline would send the first line and leave the rest as a second message nobody wrote.
    const line = boxLine({ text: "look at\n  this", paths: ["C:/a b/c.txt"] }, plain);
    expect(line).toBe("look at this C:/a b/c.txt");
    expect(boxLine({ text: "", paths: [] }, plain)).toBe("");
  });

  it("does not type the same words again on the way back", () => {
    // Reported as "panel写的能同步到cli 但不要每次切换追加": the pane is hidden, not unmounted, so
    // the box kept its words and every switch typed the message into the prompt once more.
    expect(boxDelta("fix the test", "fix the test")).toBe("");
    expect(boxDelta("", "fix the test")).toBe("fix the test");
  });

  it("types only what was added after the last hand-over", () => {
    expect(boxDelta("fix the", "fix the test")).toBe(" test");
  });

  it("leaves a line alone when the terminal already holds more than the box", () => {
    // Words taken back in the box cannot be taken back in the agent's prompt from here; typing the
    // shorter line would put the message there a second time.
    expect(boxDelta("fix the test", "fix the")).toBe("");
    expect(boxDelta("fix the test", "check it")).toBe("");
  });
});