import { existsSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The chat tab's view switch.
 *
 * Read as text, the way the other wiring tests read this repository: there is no component rendering
 * here, and the question is which guard the handler asks and where the control lives.
 */
const app = readFileSync(new URL("../App.tsx", import.meta.url), "utf8");
const rules = readFileSync(
  new URL("../../modules/chat/lib/viewMode.ts", import.meta.url),
  "utf8",
);
const stack = readFileSync(
  new URL("../../modules/chat/ChatStack.tsx", import.meta.url),
  "utf8",
);
const surface = readFileSync(new URL("./WorkspaceSurface.tsx", import.meta.url), "utf8");
const chatPane = readFileSync(
  new URL("../../modules/chat/ChatPane.tsx", import.meta.url),
  "utf8",
);
const composer = readFileSync(
  new URL("../../modules/chat/Composer.tsx", import.meta.url),
  "utf8",
);
const chip = readFileSync(new URL("../../modules/tabs/TabChip.tsx", import.meta.url), "utf8");
const bar = readFileSync(new URL("../../modules/tabs/TabBar.tsx", import.meta.url), "utf8");
const header = readFileSync(
  new URL("../../modules/header/Header.tsx", import.meta.url),
  "utf8",
);
const density = readFileSync(
  new URL("../../modules/chat/lib/density.ts", import.meta.url),
  "utf8",
);

describe("the chat tab's view switch", () => {
  it("removes the retired overlay toggle and its unused labels", () => {
    expect(existsSync(new URL("../../modules/chat/components/ChatViewToggle.tsx", import.meta.url))).toBe(false);
    const messages = readFileSync(new URL("../../modules/i18n/messages.ts", import.meta.url), "utf8");
    expect(messages).not.toContain('"chat.chatView"');
    expect(messages).not.toContain('"chat.terminalView"');
  });

  it("leaves rename and close-tab off a tab that stands for a session", () => {
    // Asked for as "不要重命名 会话标签不支持 终端才支持 也不要关闭标签页": a session tab is named by its
    // session, and it closes the way every other tab does - from its chip.
    expect(chip).toContain(
      'const shellTab = tab.kind === "terminal" && tab.sessionId === undefined;',
    );
    expect(chip).toContain("{shellTab ? (");
    expect(chip).toContain("{tab.kind === \"chat\" ? (");
  });

  it("gives both kinds of tab the same menu order", () => {
    // Asked for with two screenshots: "请同步顺序". One layout - what this tab can do, then the way
    // to its other surface, then the close group - and 工具 is where a terminal's rename/close sit.
    const renameAt = chip.indexOf('onSelect={() => onRenameStart(tab.id)}');
    const closeAt = chip.indexOf('onSelect={() => onClose(tab.id)}');
    const densityAt = chip.indexOf('onSelect={() => cycleDensity()}');
    const switchAt = chip.indexOf('onSelect={() => onToggleView(tab.id)}');
    const rightAt = chip.indexOf('onSelect={() => onCloseTabsToRight(tab.id)}');
    expect(Math.min(renameAt, densityAt)).toBeGreaterThan(-1);
    expect(renameAt).toBeLessThan(closeAt);
    // Everything that belongs to this tab comes before the switch...
    expect(Math.max(renameAt, closeAt, densityAt)).toBeLessThan(switchAt);
    // ...and the switch before the close group.
    expect(switchAt).toBeLessThan(rightAt);
    // One separator after the tab's own group, not one inside it.
    const group = chip.slice(Math.min(renameAt, densityAt), switchAt);
    expect(group.match(/<ContextMenuSeparator \/>/g)?.length).toBe(1);
  });

  it("asks the rule module rather than testing the tab itself", () => {
    expect(app).toContain("blockedReason({ streaming: tab.streaming === true }, target)");
    expect(app).toContain("nextView(tab.view)");
  });

  it("never refuses to come back to the transcript", () => {
    // Reported as "切到终端就切不回来了". The switch back was refused while the pane had a
    // foreground process, which is every moment the resumed agent is running, so the reader could
    // not leave the terminal until they killed it.
    expect(rules).toMatch(/export function canSwitchToChat\(\): boolean \{\s*return true;/);
    expect(app).not.toContain("canSwitchToChat(");
  });

  it("draws one surface at a time, and hides the pane behind the transcript", () => {
    expect(stack).toContain('tab.id === activeId && tab.view !== "terminal"');
  });

  it("keeps the way back on every chat tab, including Pi's terminal view", () => {
    // Reported as "pi 从终端切到面板再切到终端，切换按钮就消失了": the button was deliberately
    // hidden for Pi, so the second terminal switch had no way back - and then the chip in the CLI
    // view was asked to go too ("cli下右上角的cli模式删除"). The way back is the tab's own menu now.
    expect(surface).not.toContain('activeTab.view === "terminal"');
    expect(surface).not.toContain("ChatViewToggle");
    expect(chip).toContain("onToggleView !== undefined");
    expect(chip).toContain("ComputerTerminal02Icon");
  });

  it("offers the switch on the tab's context menu, naming the surface it moves to", () => {
    // Asked for as "panel模型切换放到标签右击中选择切换": the pane's header held only this control
    // and the density one, and the row is gone.
    expect(chip).toContain("onToggleView !== undefined");
    expect(chip).toContain('tr("tabs.switchToTerminal")');
    expect(chip).toContain('tr("tabs.switchToChat")');
    // The handler has to reach the strip: App → Header → TabBar → TabChip.
    expect(app).toContain("onToggleChatView={switchTabView}");
    expect(header).toContain("onToggleChatView={onToggleChatView}");
    expect(bar).toContain("onToggleView={onToggleChatView}");
  });

  it("leaves no header row above the transcript", () => {
    // Asked for as "顶部那行删除". The title still names the tab, and the density control moved into
    // the box's bottom row.
    expect(chatPane).not.toContain("ChatViewToggle");
    expect(chatPane).not.toContain("data-chat-density");
    expect(chatPane).not.toContain("border-b border-border/60 px-3 py-1.5");
  });

  it("puts the density control on the tab's menu too, and leaves the box to the message", () => {
    // Asked for as "工具这个也放在标签右击中切换": the chip left the composer with the header row.
    expect(composer).not.toContain("data-chat-density");
    expect(chatPane).not.toContain("data-chat-density");
    expect(chip).toContain("onSelect={() => cycleDensity()}");
    expect(chip).toContain("chat.density.");
    expect(chip).toContain("useDensity()");
    // The one store the panes read, so the menu and the transcript cannot disagree.
    expect(density).toContain("export function cycleDensity");
  });

  it("draws stash as an icon rather than a word", () => {
    // Asked for as "输入框把stash改成图标". The word read as a second Send button.
    expect(composer).toContain('title={t("chat.stash")}');
    expect(composer).toContain("Archive01Icon");
    // No stash label is drawn as text any more; the title and the accessible name carry it.
    expect(composer).not.toMatch(/>\s*\{t\("chat\.stash"\)\}\s*</);
  });

  it("puts a copy button right of the stash icon, copying the box itself", () => {
    // Asked for as "stash图标右侧增加一个复制按钮用于复制输入框内容".
    const stashAt = composer.indexOf("Archive01Icon");
    const copyAt = composer.indexOf("Copy01Icon");
    expect(stashAt).toBeGreaterThan(-1);
    expect(copyAt).toBeGreaterThan(stashAt);
    expect(composer).toContain("navigator.clipboard");
    expect(composer).toContain("writeText(text)");
    expect(composer).toContain('showHint("copied")');
  });

  it("offers the way from a terminal session into a panel of its own, from the same menu", () => {
    // A terminal session has no transcript yet; opening one is the same move from the other side,
    // so it is the same menu entry - and the chip that used to sit over the CLI view is gone.
    expect(chip).toContain('tab.kind === "terminal"');
    expect(chip).toContain("const agent = tabAgentIcon(tab)");
    expect(chip).toContain("isChatTool(agent)");
    expect(app).toContain("switchTabView");
    expect(surface).not.toContain("onOpenTerminalAsChat");
  });
});
