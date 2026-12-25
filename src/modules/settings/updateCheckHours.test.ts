import { describe, expect, it } from "vitest";
import {
  coerceUpdateCheckHours,
  DEFAULT_PREFERENCES,
  UPDATE_CHECK_HOURS,
} from "./store";

describe("coerceUpdateCheckHours", () => {
  it("keeps every interval the settings offer", () => {
    for (const hours of UPDATE_CHECK_HOURS) {
      expect(coerceUpdateCheckHours(hours)).toBe(hours);
    }
  });

  it("draws the default for anything it does not recognise", () => {
    // A hand-edited file, a stray string, zero, or nothing stored at all: an interval nobody
    // offered is a request loop, so the default is the one the check runs on.
    expect(coerceUpdateCheckHours(0)).toBe(DEFAULT_PREFERENCES.updateCheckHours);
    expect(coerceUpdateCheckHours(-6)).toBe(DEFAULT_PREFERENCES.updateCheckHours);
    expect(coerceUpdateCheckHours(5)).toBe(DEFAULT_PREFERENCES.updateCheckHours);
    expect(coerceUpdateCheckHours("6")).toBe(DEFAULT_PREFERENCES.updateCheckHours);
    expect(coerceUpdateCheckHours(undefined)).toBe(
      DEFAULT_PREFERENCES.updateCheckHours,
    );
  });

  it("defaults to six hours", () => {
    expect(DEFAULT_PREFERENCES.updateCheckHours).toBe(6);
    expect(UPDATE_CHECK_HOURS).toEqual([1, 2, 3, 6, 12, 24]);
  });
});
