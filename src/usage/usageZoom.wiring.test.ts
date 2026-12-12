import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The usage window's own scale.
 *
 * Reported as "用量悬浮窗的字体大小也要跟随设置缩放调整 包括图标": the window drew every number, mark and
 * label at 1x whatever the interface scale was, because it is a webview of its own - the preference
 * store starts empty in each one, and only the panel window ever hydrated it.
 *
 * Read as text, the way the other wiring tests in this directory do: this repository renders no
 * components.
 */
const app = readFileSync(new URL("./UsageApp.tsx", import.meta.url), "utf8");
const entry = readFileSync(new URL("./main.tsx", import.meta.url), "utf8");

describe("the usage window follows the interface scale", () => {
  it("hydrates the preference store in its own webview", () => {
    // Without this the store keeps its defaults and `useZoom` sees `hydrated: false` forever.
    expect(entry).toContain("usePreferencesStore.getState().init()");
  });

  it("applies the scale to the window's contents, marks and all", () => {
    expect(app).toContain("useZoom()");
    expect(app).toContain('className="zoom-content flex flex-col"');
    // Fonts and icons follow because `zoom` scales the whole box, not just its text.
    expect(app).toContain("calc(100vh / var(--app-zoom, 1))");
  });
});