import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const pane = readFileSync(new URL("./ChatPane.tsx", import.meta.url), "utf8");
const settings = readFileSync(new URL("./SessionSettings.tsx", import.meta.url), "utf8");
const status = readFileSync(new URL("./SessionStatus.tsx", import.meta.url), "utf8");
const composer = readFileSync(new URL("./Composer.tsx", import.meta.url), "utf8");

describe("chat typography", () => {
  it("follows the configured terminal font family", () => {
    expect(pane).toContain("useTerminalFont");
    expect(pane).toMatch(/fontFamily:\s*terminalFont\.fontFamily/);
    expect(pane).toMatch(/"--font-mono":\s*terminalFont\.fontFamily/);
  });

  it("keeps the model row one size smaller than the 13px transcript and uses 11px shell chips", () => {
    expect(settings.match(/text-\[12px\]/g)?.length).toBeGreaterThanOrEqual(3);
    expect(status).toContain('composerChipClass = "shrink-0 rounded bg-foreground/5 px-1.5 py-0.5 text-[11px]');
    expect(status).toContain('className="flex min-w-0 items-center gap-2 px-1 py-0.5 text-[11px]');
  });

  it("sets every chip of the composer's control row in one size", () => {
    // A held-back message and the running work are two counts side by side at the box's top-left,
    // and they read as one row: one size, one weight, one colour. The stash count was set a step
    // larger and read as a different kind of control.
    expect(status).toContain('composerChipClass = "shrink-0 rounded bg-foreground/5 px-1.5 py-0.5 text-[11px]');
    expect(composer).toContain('data-chat-stash-toggle=""');
    expect(composer).toContain("className={composerChipClass}");
  });
});
