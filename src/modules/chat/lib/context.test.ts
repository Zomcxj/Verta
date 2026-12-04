import { describe, expect, it } from "vitest";
import { contextLabel, contextPercent, shortTokens } from "./context";

describe("shortTokens", () => {
  it("keeps a small figure exact and rounds a large one", () => {
    expect(shortTokens(0)).toBe("0");
    expect(shortTokens(842)).toBe("842");
    // 299855 is a real figure from this machine's opencode store.
    expect(shortTokens(299855)).toBe("300K");
    expect(shortTokens(12_400)).toBe("12.4K");
    expect(shortTokens(1_500_000)).toBe("1.5M");
  });
});

describe("contextLabel", () => {
  it("says used, window and how full, in that order", () => {
    expect(contextLabel({ used: 299_855, window: 500_000, model: "m" })).toBe(
      "300K / 500K · 59%",
    );
  });

  it("leaves the window out rather than inventing one", () => {
    // A catalogue that does not say is not a window of zero.
    expect(contextLabel({ used: 299_855, window: null, model: "m" })).toBe("300K");
  });

  it("never reads past full", () => {
    expect(contextPercent({ used: 900_000, window: 500_000, model: null })).toBe(100);
  });
});
