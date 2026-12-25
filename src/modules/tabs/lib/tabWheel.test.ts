import { describe, expect, it } from "vitest";
import { tabWheelPixels } from "./tabWheel";

const event = (over: Partial<Parameters<typeof tabWheelPixels>[0]>) => ({
  deltaMode: 0,
  deltaX: 0,
  deltaY: 0,
  ctrlKey: false,
  metaKey: false,
  ...over,
});

describe("tabWheelPixels", () => {
  it("maps pixel and line deltas", () => {
    expect(tabWheelPixels(event({ deltaY: 40 }), 500)).toBe(40);
    expect(tabWheelPixels(event({ deltaMode: 1, deltaY: 3 }), 500)).toBe(48);
    expect(tabWheelPixels(event({ deltaMode: 2, deltaY: 1 }), 500)).toBe(500);
  });

  it("ignores zoom and horizontal gestures", () => {
    expect(tabWheelPixels(event({ deltaY: 40, ctrlKey: true }), 500)).toBe(0);
    expect(tabWheelPixels(event({ deltaY: 40, metaKey: true }), 500)).toBe(0);
    expect(tabWheelPixels(event({ deltaX: 60, deltaY: 10 }), 500)).toBe(0);
  });

  it("returns zero for a delta that is not a number", () => {
    expect(tabWheelPixels(event({ deltaY: Number.NaN }), 500)).toBe(0);
  });
});
