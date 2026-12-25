import type { MessageKey } from "@/modules/i18n";
import type { ShortcutId } from "@/modules/shortcuts";
import type { TerminalIcon } from "@hugeicons/core-free-icons";

type PaletteIcon = typeof TerminalIcon;

export type PaletteItem = {
  id: string;
  /** Message key, resolved where the row is drawn. */
  title: MessageKey;
  /** Message key of the section heading this row belongs to. */
  group: MessageKey;
  keywords?: string[];
  icon?: PaletteIcon;
  iconUrl?: string;
  shortcutId?: ShortcutId;
  trailing?: string;
  disabledReason?: MessageKey;
  run: () => void;
};

export type PaletteMode = "commands" | "files" | "history" | "content" | "help";

/** What a query without a sigil means. */
export type PaletteBase = "commands" | "files";
export type PaletteInitialMode = PaletteBase | "content";

/** How to open a file picked in the palette. */
export type OpenFileTarget = {
  line?: number;
  column?: number;
  /** Mod+Enter. Hosts without side-by-side editors treat it as a plain open. */
  side?: boolean;
};
