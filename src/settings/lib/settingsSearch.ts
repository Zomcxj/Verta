import type { MessageKey } from "@/modules/i18n";

/** The settings pages the sidebar lists, in the order it lists them. */
export type SearchPage = "general" | "editor" | "themes" | "shortcuts" | "about";

export type SettingsSearchItem = {
  /** Identifies the row; a page id for the page itself. */
  id: string;
  page: SearchPage;
  label: string;
  description?: string;
};

/**
 * Every row of the settings window, in sidebar order.
 *
 * The labels are message keys rather than text: the catalog is rebuilt from
 * the current language, so a switch between Chinese and English is searchable
 * under either. Icons and components stay in `SettingsApp` - this is only what
 * a person can type to find something.
 *
 * `description` is the key for the row's second line when it has one; it is
 * matched too, which is how "回滚" finds the scrollback row.
 */
const ROWS: readonly { page: SearchPage; title: MessageKey; description?: MessageKey }[] = [
  { page: "general", title: "settings.general.title", description: "settings.general.description" },
  { page: "general", title: "settings.language.title", description: "settings.language.description" },
  { page: "general", title: "settings.shell.title", description: "settings.shell.hint" },
  { page: "general", title: "settings.scrollback.title", description: "settings.scrollback.description" },
  { page: "general", title: "settings.fontFamily.title", description: "settings.fontFamily.description" },
  { page: "general", title: "settings.fontSize.title", description: "settings.fontSize.description" },
  { page: "general", title: "settings.fontWeight.title", description: "settings.fontWeight.description" },
  { page: "general", title: "settings.letterSpacing.title", description: "settings.letterSpacing.description" },
  { page: "general", title: "settings.cursorStyle.title", description: "settings.cursorStyle.description" },
  { page: "general", title: "settings.cursorBlink.title", description: "settings.cursorBlink.description" },
  { page: "general", title: "settings.terminalRenderer.title", description: "settings.terminalRenderer.description" },
  { page: "general", title: "settings.screenReader.title", description: "settings.screenReader.description" },
  { page: "general", title: "settings.restoreTabs.title", description: "settings.restoreTabs.description" },
  { page: "general", title: "settings.sessionListDensity.title", description: "settings.sessionListDensity.description" },
  { page: "general", title: "settings.showHidden.title", description: "settings.showHidden.description" },
  { page: "general", title: "settings.gitDecorations.title", description: "settings.gitDecorations.description" },
  { page: "general", title: "settings.stateColours.title", description: "settings.stateColours.description" },
  { page: "general", title: "settings.confirmKill.title", description: "settings.confirmKill.description" },
  { page: "general", title: "settings.closeToTray.title", description: "settings.closeToTray.description" },
  { page: "general", title: "settings.taskbarFlash.title", description: "settings.taskbarFlash.description" },
  { page: "general", title: "settings.desktopNotifications.title", description: "settings.desktopNotifications.description" },
  { page: "general", title: "settings.wslEnabled.title", description: "settings.wslEnabled.description" },
  { page: "general", title: "settings.wslShutdown.title", description: "settings.wslShutdown.description" },
  { page: "editor", title: "settings.editor.title", description: "settings.editor.description" },
  { page: "editor", title: "settings.editor.fontSize.title", description: "settings.editor.fontSize.description" },
  { page: "editor", title: "settings.editor.vim.title", description: "settings.editor.vim.description" },
  { page: "editor", title: "settings.editor.wrap.title", description: "settings.editor.wrap.description" },
  { page: "editor", title: "settings.editor.wrapColumn.title", description: "settings.editor.wrapColumn.description" },
  { page: "editor", title: "settings.editor.autoSave.title", description: "settings.editor.autoSave.description" },
  { page: "editor", title: "settings.editor.autoSaveDelay.title", description: "settings.editor.autoSaveDelay.description" },
  { page: "editor", title: "settings.editor.formatOnSave.title", description: "settings.editor.formatOnSave.description" },
  { page: "editor", title: "settings.editor.formatter.title", description: "settings.editor.formatter.description" },
  { page: "editor", title: "settings.editor.customCommand.title", description: "settings.editor.customCommand.description" },
  { page: "editor", title: "settings.editor.overrides.title", description: "settings.editor.overrides.description" },
  { page: "editor", title: "settings.lsp.servers" },
  { page: "themes", title: "settings.themes.title", description: "settings.themes.description" },
  { page: "themes", title: "settings.themes.vibrancy.title", description: "settings.themes.vibrancy.description" },
  { page: "themes", title: "settings.themes.mica.title", description: "settings.themes.mica.description" },
  { page: "themes", title: "settings.boundless.title", description: "settings.boundless.description" },
  { page: "themes", title: "settings.shape.title" },
  { page: "themes", title: "settings.themes.editorTheme.title", description: "settings.themes.editorTheme.description" },
  { page: "themes", title: "settings.themes.transition.title", description: "settings.themes.transition.description" },
  { page: "shortcuts", title: "settings.shortcuts.title", description: "settings.shortcuts.description" },
  { page: "about", title: "settings.about.title" },
];

/** The page entries, so a page itself can be searched for by name. */
const PAGES: readonly SearchPage[] = ["general", "editor", "themes", "shortcuts", "about"];

const PAGE_TITLE: Record<SearchPage, MessageKey> = {
  general: "settings.general.title",
  editor: "settings.editor.title",
  themes: "settings.themes.title",
  shortcuts: "settings.shortcuts.title",
  about: "settings.about.title",
};

function split(value: string): string[] {
  return value
    .toLowerCase()
    .split(/[^\p{L}\p{N}]+/u)
    .filter(Boolean);
}

function score(item: SettingsSearchItem, tokens: readonly string[]): number {
  const label = item.label.toLowerCase();
  const all = `${label} ${(item.description ?? "").toLowerCase()}`;
  let total = 0;
  for (const token of tokens) {
    const at = label.indexOf(token);
    if (at === 0) total += 12;
    else if (at > 0) total += 6;
    else if (all.includes(token)) total += 2;
    else return 0;
  }
  // An exact match of the whole query is what the person typed in full.
  return label === tokens.join(" ") ? total + 20 : total;
}

/**
 * Finds the settings rows whose label or description has every word typed.
 *
 * A row that matches on words in any order is returned; nothing is returned
 * for a blank query, because a list of every setting would only hide the page.
 */
export function searchSettings(
  query: string,
  translate: (key: MessageKey) => string,
  limit = 12,
): SettingsSearchItem[] {
  const tokens = split(query);
  if (tokens.length === 0) return [];

  const items: SettingsSearchItem[] = [
    ...ROWS.map((row) => ({
      id: row.title,
      page: row.page,
      label: translate(row.title),
      description: row.description ? translate(row.description) : undefined,
    })),
    ...PAGES.map((page) => ({
      id: page,
      page,
      label: translate(PAGE_TITLE[page]),
      description: undefined,
    })),
  ];

  return items
    .map((item) => ({ item, points: score(item, tokens) }))
    .filter(({ points }) => points > 0)
    .sort((a, b) => b.points - a.points)
    .slice(0, limit)
    .map(({ item }) => item);
}
