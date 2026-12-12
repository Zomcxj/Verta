import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The effort control, as a bar rather than a menu.
 *
 * Asked for as "effort改成横线进度条拉动 不同等级色彩不同 max最炫". Read as text, the way the other
 * wiring tests here read this repository: there is no component rendering.
 */
const settings = readFileSync(
  new URL("./SessionSettings.tsx", import.meta.url),
  "utf8",
);
const css = readFileSync(
  new URL("../../styles/globals.css", import.meta.url),
  "utf8",
);

/** Just the picker: the next component down is a real dropdown, and its `<Select` is not this one. */
const bar = (() => {
  const start = settings.indexOf("function EffortPicker(");
  const end = settings.indexOf("function PermissionPicker(");
  return settings.slice(start, end);
})();

describe("the effort bar", () => {
  it("offers four stops, and keeps one the session is already on", () => {
    // Asked for as "不要off low 就四档".
    expect(settings).toContain(
      'const PI_EFFORT_LEVELS = ["medium", "high", "xhigh", "max"] as const;',
    );
    expect(bar).toContain("value !== \"\" && !levels.includes(value) ? [value, ...levels] : levels");
  });

  it("is a slider on one track, not a dropdown of words", () => {
    expect(bar).toContain('role="slider"');
    expect(bar).toContain("aria-valuenow={shown}");
    expect(bar).toContain("onPointerDown");
    expect(bar).not.toContain("<Select");
  });

  it("sits centred in the width of \"medium\"", () => {
    // Asked for as "effort居中显示 以medium宽度占位": the strip must not shift when the level's name
    // changes length.
    expect(bar).toContain("w-14 shrink-0 items-center justify-center");
    expect(bar).toContain("text-center font-mono text-[12px]");
  });

  it("names the level the drag is over, not the last one sent", () => {
    // Asked for as "根据拖动自己显示切换": the label is the preview; only the release sends.
    expect(bar).toContain("{stops[shown]?.toLowerCase()");
  });

  it("takes its stops from the tool, so none becomes unreachable", () => {
    // Pi's ladder is off, minimal, low, medium, high, xhigh, max. A bar of fixed stops would leave
    // `minimal` unpickable and mislabel a session sitting on it.
    expect(bar).toContain("stops.length === 0 ? 0 : ((shown + 1) / stops.length) * 100");
    expect(bar).toContain("stops[index]");
  });

  it("opens from the level, and mounts the track only while it is open", () => {
    // Asked for as "effort改成点击后有一个拖动条 不要常驻减少渲染": a bar in the control strip redraws
    // on every re-render of a pane that re-renders on every streamed token.
    expect(bar).toContain("aria-expanded={open}");
    const gate = bar.indexOf("{open ? (");
    expect(gate).toBeGreaterThan(-1);
    expect(bar.indexOf('role="slider"')).toBeGreaterThan(gate);
  });

  it("moves by dragging and by the arrow keys", () => {
    expect(bar).toContain("setPointerCapture");
    expect(bar).toContain('event.key === "ArrowRight"');
    expect(bar).toContain('event.key === "Home"');
  });

  it("sends nothing until the pointer is released", () => {
    // claude restarts its process to change effort, which ends the running turn: a drag across
    // five levels must not fire five of those.
    const up = bar.indexOf("onPointerUp");
    expect(bar.slice(bar.indexOf("onPointerMove"), up)).not.toContain("onPick(");
    expect(bar.slice(up)).toContain("pick(levelAt(event.clientX))");
  });

  it("gives every level its own tint and draws the top one loudest", () => {
    expect(settings).toContain("EFFORT_TINTS");
    expect(settings).toContain('atTop && "verta-effort-max"');
    expect(css).toContain(".verta-effort-max");
    expect(css).toContain("@keyframes verta-effort-shift");
    // A reader who asked for less motion still gets the colour, just not the movement.
    expect(css).toMatch(/prefers-reduced-motion: reduce[\s\S]*\.verta-effort-max \{\s*animation: none;/);
  });
});
