import { describe, expect, it } from "vitest";
import { elapsedLabel, turnRate } from "./turnTime";

describe("a turn's clock", () => {
  it("counts seconds, then minutes with seconds, then hours", () => {
    // Under a minute the tenth is kept: 3.4 s and 3.9 s are different waits.
    expect(elapsedLabel(0)).toBe("0.0s");
    expect(elapsedLabel(3_400)).toBe("3.4s");
    expect(elapsedLabel(45_400)).toBe("45.4s");
    expect(elapsedLabel(59_960)).toBe("60.0s");
    expect(elapsedLabel(122_000)).toBe("2m 2s");
    expect(elapsedLabel(3_725_000)).toBe("1h 2m 5s");
    // A clock that went backwards is not a negative duration.
    expect(elapsedLabel(-5_000)).toBe("0.0s");
  });

  it("reports a rate whenever the store gave a figure", () => {
    expect(turnRate(1_220, 122_000)).toBe(10);
    // No usage from the store: the pane says nothing rather than a made-up speed.
    expect(turnRate(0, 122_000)).toBeNull();
    // A short window is still a window: the CLI divides by it, and hiding it made a turn line
    // lose its rate while the one above it kept one.
    expect(turnRate(9, 200)).toBe(45);
    expect(turnRate(3, 0)).toBeNull();
  });
});
