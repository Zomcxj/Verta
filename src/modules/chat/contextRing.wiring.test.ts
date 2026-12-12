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

describe("the context ring", () => {
  it("is a ring whose arc is how full the window is", () => {
    const start = settings.indexOf("function ContextUsageLabel(");
    const ring = settings.slice(start, settings.indexOf("function ", start + 10));
    expect(ring).toContain("strokeDasharray");
    expect(ring).toContain("contextPercent(usage)");
    expect(ring).not.toContain("{label}\n");
  });

  it("keeps the figure one hover away", () => {
    const start = settings.indexOf("function ContextUsageLabel(");
    const ring = settings.slice(start, settings.indexOf("function ", start + 10));
    expect(ring).toContain("title={label}");
    expect(ring).toContain("data-chat-context={label}");
  });

  it("shouts only when the window is nearly full", () => {
    const start = settings.indexOf("function ContextUsageLabel(");
    const ring = settings.slice(start, settings.indexOf("function ", start + 10));
    expect(ring).toContain('percent >= 80');
    expect(ring).toContain("text-destructive");
  });

  it("gives a select one down arrow, not two", () => {
    // Asked for as "模型右侧只要一个向下的箭头": the trigger drew the sort glyph (arrows both ways).
    expect(select).toContain("ArrowDown01Icon");
    expect(select).not.toContain("UnfoldMoreIcon");
  });
});
