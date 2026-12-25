import { Search01Icon } from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { IS_MAC } from "@/lib/platform";
import { type MessageKey, useT } from "@/modules/i18n";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  type SettingsSearchItem,
  searchSettings,
} from "./lib/settingsSearch";

type Props = {
  /** Whether the field takes focus when the window opens. */
  autoFocus?: boolean;
  query: string;
  onQuery: (query: string) => void;
  onChoose: (item: SettingsSearchItem) => void;
  /** Shown when a query matches nothing. */
  emptyLabel: string;
};

/**
 * The field in the settings header.
 *
 * Its results replace the page below while something is typed. `/` focuses
 * the field from anywhere in the window (and so does the platform's
 * find shortcut), the way the command palette is opened in the main window.
 */
export function SettingsSearch({
  autoFocus = false,
  query,
  onQuery,
  onChoose,
  emptyLabel,
}: Props) {
  const t = useT();
  const input = useRef<HTMLInputElement>(null);
  const [active, setActive] = useState(0);
  const items = useMemo(() => searchSettings(query, t), [query, t]);
  const current = Math.min(active, Math.max(0, items.length - 1));

  useEffect(() => {
    if (autoFocus) input.current?.focus();
  }, [autoFocus]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const typing =
        !!target && target.matches("input, textarea, [contenteditable]");
      const slash =
        event.key === "/" && !typing && !event.metaKey && !event.ctrlKey;
      const find =
        event.key.toLowerCase() === "f" && (IS_MAC ? event.metaKey : event.ctrlKey);
      if (!slash && !find) return;
      event.preventDefault();
      input.current?.focus();
      input.current?.select();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const onKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing) return;
    const count = items.length;
    if (event.key === "Escape" && query !== "") {
      event.preventDefault();
      onQuery("");
    } else if (event.key === "ArrowDown" && count > 0) {
      event.preventDefault();
      setActive((current + 1) % count);
    } else if (event.key === "ArrowUp" && count > 0) {
      event.preventDefault();
      setActive((current + count - 1) % count);
    } else if (event.key === "Enter" && count > 0) {
      event.preventDefault();
      onChoose(items[current]);
    } else {
      return;
    }
    document
      .getElementById(`settings-result-${current}`)
      ?.scrollIntoView?.({ block: "nearest" });
  };

  const open = query.trim() !== "";

  return (
    <>
      <div className="relative w-full max-w-80">
        <HugeiconsIcon
          icon={Search01Icon}
          size={13}
          strokeWidth={1.75}
          className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted-foreground"
        />
        <input
          ref={input}
          type="text"
          role="combobox"
          aria-label={t("settings.search.placeholder")}
          aria-expanded={open}
          aria-controls="settings-results"
          aria-autocomplete="list"
          aria-activedescendant={
            open && items.length > 0 ? `settings-result-${current}` : undefined
          }
          autoComplete="off"
          spellCheck={false}
          placeholder={t("settings.search.placeholder")}
          value={query}
          onFocus={() => setActive(0)}
          onChange={(event) => {
            setActive(0);
            onQuery(event.currentTarget.value);
          }}
          onKeyDown={onKeyDown}
          className="h-8 w-full rounded-3xl border border-transparent bg-input/50 pr-3 pl-8 text-[12.5px] outline-none transition-[color,box-shadow] placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/30"
        />
      </div>

      {open ? (
        <div className="absolute inset-x-0 top-11 bottom-0 z-10 overflow-y-auto bg-background px-8 pt-6 pb-7">
          <div className="mx-auto w-full max-w-160">
            {items.length === 0 ? (
              <p role="status" className="text-[12.5px] text-muted-foreground">
                {emptyLabel.replace("{query}", query.trim())}
              </p>
            ) : (
              <div
                id="settings-results"
                role="listbox"
                aria-label={t("settings.search.results")}
                className="divide-y divide-border/50 overflow-hidden rounded-lg border border-border/60 bg-card/60"
              >
                {items.map((item, index) => (
                  <button
                    key={`${item.page}:${item.id}`}
                    type="button"
                    id={`settings-result-${index}`}
                    role="option"
                    aria-selected={index === current}
                    onMouseMove={() => setActive(index)}
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => onChoose(item)}
                    className="flex min-h-11 w-full items-center justify-between gap-5 px-3.5 py-2 text-left aria-selected:bg-accent/60"
                  >
                    <span className="min-w-0">
                      <span className="block text-[13px] font-medium">
                        {item.label}
                      </span>
                      {item.description ? (
                        <span className="block truncate text-[11.5px] text-muted-foreground">
                          {item.description}
                        </span>
                      ) : null}
                    </span>
                    <span className="shrink-0 text-[11.5px] text-muted-foreground">
                      {item.id === item.page
                        ? t("settings.search.page")
                        : t(PAGE_TITLE_OF[item.page])}
                    </span>
                  </button>
                ))}
              </div>
            )}
          </div>
        </div>
      ) : null}
    </>
  );
}

const PAGE_TITLE_OF: Record<SettingsSearchItem["page"], MessageKey> = {
  general: "settings.general.title",
  editor: "settings.editor.title",
  themes: "settings.themes.title",
  shortcuts: "settings.shortcuts.title",
  about: "settings.about.title",
};
