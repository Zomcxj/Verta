import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The context reading in the composer's control strip.
 *
 * Asked for as "上下文改成圆环 鼠标放上去显示具体的占用". Read as text, the way the other wiring tests
 * here do: there is no component rendering.
 */
const settings = readFileSync(
  new URL("./SessionSettings.tsx", import.meta.url),
  "utf8",
);
const select = readFileSync(
  new URL("../../components/ui/select.tsx", import.meta.url),
  "utf8",
);

/** The ContextUsageLabel body, up to the next top-level function. */
function ringBody(): string {
  const start = settings.indexOf("function ContextUsageLabel(");
  return settings.slice(start, settings.indexOf("function ", start + 10));
}

/** The source inside TooltipTrigger, before the tooltip content. */
function ringTrigger(): string {
  const ring = ringBody();
  const start = ring.indexOf("<TooltipTrigger");
  const end = ring.indexOf("<TooltipContent");
  return start === -1 || end === -1 ? "" : ring.slice(start, end);
}

/** The ContextUsageChip body, up to the next top-level function. */
function chipBody(): string {
  const start = settings.indexOf("function ContextUsageChip(");
  return settings.slice(start, settings.indexOf("function ", start + 10));
}

describe("the context ring", () => {
  it("is a ring whose arc is how full the window is", () => {
    const ring = ringBody();
    expect(ring).toContain("strokeDasharray");
    expect(ring).toContain("contextPercent(usage)");
    // The figure is a text node in the popup only, never inside the trigger itself.
    expect(ringTrigger()).not.toMatch(/>\s*\{label\}\s*</);
  });

  it("keeps the figure one hover away in the shared tooltip", () => {
    const ring = ringBody();
    const trigger = ringTrigger();
    // A themed custom popup, because the browser's native title bubble ignores the app theme.
    expect(ring).not.toContain("title={label}");
    expect(ring).toContain("<TooltipContent");
    expect(ring).toContain('side="top"');
    expect(ring).toContain("sideOffset={6}");
    expect(ring).toContain("data-chat-context-tooltip");
    // The number is the same single label, rendered inside the content.
    expect(ring.slice(ring.indexOf("<TooltipContent"))).toContain("{label}");
    expect(ring).toContain("contextLabel(usage)");
    // Keyboard reachable through a real button, not a noninteractive span with a tab index.
    expect(trigger).toContain("TooltipTrigger asChild");
    expect(trigger).toContain("<button");
    expect(trigger).toContain('type="button"');
    expect(trigger).not.toContain('role="img"');
    expect(trigger).toContain("aria-label={label}");
    expect(trigger).toContain("data-chat-context={label}");
  });

  it("shouts only when the window is nearly full", () => {
    const start = settings.indexOf("function ContextUsageLabel(");
    const ring = settings.slice(start, settings.indexOf("function ", start + 10));
    expect(ring).toContain('percent >= 80');
    expect(ring).toContain("text-destructive");
  });

  it("asks nothing while the pane is hidden", () => {
    // Every chat tab stays mounted behind the active one, so an ungated poll is one store read per
    // tab every ten or thirty seconds - a transcript scan for claude, a service call for opencode -
    // for a number nobody is looking at.
    const chip = chipBody();
    expect(chip).toContain("if (!visible) return;");
    expect(chip).toMatch(/\}, \[sessionId, tool, running, visible\]\);/);
    expect(settings.match(/<ContextUsageChip[^>]*visible=\{visible\}/g)?.length).toBe(2);
  });

  it("gives a select one down arrow, not two", () => {
    // Asked for as "模型右侧只要一个向下的箭头": the trigger drew the sort glyph (arrows both ways).
    expect(select).toContain("ArrowDown01Icon");
    expect(select).not.toContain("UnfoldMoreIcon");
  });
});
