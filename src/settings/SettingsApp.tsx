import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { WindowControls } from "@/components/WindowControls";
import { cn } from "@/lib/utils";
import { USE_CUSTOM_WINDOW_CONTROLS } from "@/lib/platform";
import type { SettingsTab } from "@/modules/settings/openSettingsWindow";
import { usePreferencesStore } from "@/modules/settings/preferences";
import { WindowActivityBridge } from "@/modules/theme";
import {
  InformationCircleIcon,
  KeyboardIcon,
  PaintBoardIcon,
  Settings01Icon,
  SourceCodeIcon,
} from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { type JSX, useEffect, useRef, useState } from "react";
import { AboutSection } from "./sections/AboutSection";
import { EditorSection } from "./sections/EditorSection";
import { type MessageKey, useT } from "@/modules/i18n";
import { WindowVibrancyBridge } from "@/modules/theme";
import { GeneralSection } from "./sections/GeneralSection";
import { SettingsSearch } from "./SettingsSearch";
import { ShortcutsSection } from "./sections/ShortcutsSection";
import { ThemesSection } from "./sections/ThemesSection";

const TABS: {
  id: SettingsTab;
  /** Message key: the tab strip is part of the interface, not content. */
  label: MessageKey;
  icon: typeof Settings01Icon;
  component: () => JSX.Element;
}[] = [
  {
    id: "general",
    label: "settings.general.title",
    icon: Settings01Icon,
    component: GeneralSection,
  },
  {
    id: "editor",
    label: "settings.editor.title",
    icon: SourceCodeIcon,
    component: EditorSection,
  },
  {
    id: "themes",
    label: "settings.themes.title",
    icon: PaintBoardIcon,
    component: ThemesSection,
  },
  {
    id: "shortcuts",
    label: "settings.shortcuts.title",
    icon: KeyboardIcon,
    component: ShortcutsSection,
  },
  {
    id: "about",
    label: "settings.about.title",
    icon: InformationCircleIcon,
    component: AboutSection,
  },
];

const VALID_TABS: SettingsTab[] = [
  "general",
  "editor",
  "themes",
  "shortcuts",
  "models",
  "agents",
  "about",
];

function readInitialTab(): SettingsTab {
  if (typeof window === "undefined") return "general";
  const url = new URL(window.location.href);
  const t = url.searchParams.get("tab");
  // Back-compat: legacy "ai" / "connections" → "models".
  if (t === "ai" || t === "connections") return "models";
  if (t && (VALID_TABS as string[]).includes(t)) return t as SettingsTab;
  return "general";
}

/** Keeps the row in view for as long as the page takes to draw it. */
function reveal(label: string, signal: AbortSignal) {
  const started = performance.now();
  const look = () => {
    if (signal.aborted) return;
    const row = Array.from(document.querySelectorAll<HTMLElement>("[data-setting]")).find(
      (el) => el.dataset.setting === label,
    );
    if (!row) {
      if (performance.now() - started < 4000) requestAnimationFrame(look);
      return;
    }
    row.scrollIntoView?.({ block: "center" });
    row.setAttribute("data-found", "");
    window.setTimeout(() => row.removeAttribute("data-found"), 1800);
  };
  requestAnimationFrame(look);
}

export function SettingsApp() {
  // Named `tr` because the tab map below already uses `t` for the tab.
  const tr = useT();
  const [active, setActive] = useState<SettingsTab>(readInitialTab);
  const [query, setQuery] = useState("");
  const init = usePreferencesStore((s) => s.init);
  const ActiveSection = TABS.find((t) => t.id === active)?.component;
  const main = useRef<HTMLElement>(null);
  const looking = useRef<AbortController | null>(null);

  useEffect(() => {
    void init();
  }, [init]);

  // The window title is interface text, so it comes from the message table: it follows the
  // language, and it is the name alt-tab shows. settings.html carries a neutral title for
  // the moment before this runs. The settings window is allowed to set its own title
  // (capabilities/default.json), unlike the screenshot overlay.
  useEffect(() => {
    const title = tr("settings.windowTitle");
    document.title = title;
    void getCurrentWebviewWindow()
      .setTitle(title)
      .catch(() => {});
  }, [tr]);

  useEffect(() => {
    const apply = (detail: string) => {
      if (detail === "ai" || detail === "connections") {
        setActive("models");
        return;
      }
      if ((VALID_TABS as string[]).includes(detail)) {
        setActive(detail as SettingsTab);
      }
    };
    const unlistenPromise = getCurrentWebviewWindow().listen<string>(
      "verta:settings-tab",
      (e) => apply(e.payload),
    );
    return () => {
      void unlistenPromise.then((un) => un());
    };
  }, []);

  // A page starts at its top, as a fresh page would: otherwise the scroll of
  // the one before it carries over.
  // biome-ignore lint/correctness/useExhaustiveDependencies: resetting on the page change is the point.
  useEffect(() => {
    if (main.current) main.current.scrollTop = 0;
  }, [active]);

  useEffect(() => () => looking.current?.abort(), []);

  const open = (tab: SettingsTab, label?: string) => {
    looking.current?.abort();
    setActive(tab);
    setQuery("");
    if (!label) return;
    const controller = new AbortController();
    looking.current = controller;
    reveal(label, controller.signal);
  };

  // Unread "models" / "agents" tabs have no section on this fork; leave the
  // sidebar selection on General rather than an empty panel.
  const selected = TABS.some((t) => t.id === active) ? active : "general";
  const searching = query.trim() !== "";

  return (
    <div className="settings-shell flex h-screen overflow-hidden bg-background text-foreground select-none">
      {/* The settings window is a separate window and has to set up the theme's window
          backdrop material itself: acrylic (or Mica) applies per window that requests
          it, so switching it on in the main window does not affect this one. */}
      <WindowVibrancyBridge />

      <aside
        className={cn(
          "flex w-[156px] shrink-0 flex-col overflow-hidden border-r border-border/60 bg-card/60",
          // The sidebar starts under the drag bar, lining up with the window
          // controls on the right.
          "pt-11",
        )}
      >
        <Tabs
          value={selected}
          onValueChange={(v) => {
            looking.current?.abort();
            setQuery("");
            setActive(v as SettingsTab);
          }}
          orientation="vertical"
          className="flex min-h-0 flex-1 flex-col gap-0"
        >
          <TabsList
            aria-label={tr("settings.windowTitle")}
            className="flex min-h-0 flex-1 flex-col items-stretch justify-start gap-0.5 overflow-y-auto rounded-none bg-transparent px-2 pt-3 pb-4 [scrollbar-width:thin]"
          >
            {TABS.map((t) => (
              <TabsTrigger
                key={t.id}
                value={t.id}
                className="h-8 w-full flex-none shrink-0 justify-start gap-2.5 rounded-lg px-2.5 text-left text-[13px] text-muted-foreground transition-colors outline-none hover:bg-accent/50 hover:text-foreground focus-visible:ring-3 focus-visible:ring-ring/30 data-active:bg-accent data-active:font-medium data-active:text-foreground [&_svg]:size-4"
              >
                <HugeiconsIcon
                  icon={t.icon}
                  size={15}
                  strokeWidth={1.75}
                  className="shrink-0"
                />
                <span className="truncate">{tr(t.label)}</span>
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
      </aside>

      <div className="relative flex min-w-0 flex-1 flex-col">
        <header
          data-tauri-drag-region
          className="flex h-11 shrink-0 items-center border-b border-border/60 bg-card/60"
        >
          <div
            data-tauri-drag-region
            className="flex min-w-0 flex-1 justify-center px-8"
          >
            <SettingsSearch
              query={query}
              onQuery={setQuery}
              onChoose={(item) =>
                open(item.page, item.id === item.page ? undefined : item.label)
              }
              emptyLabel={tr("settings.search.empty")}
            />
          </div>
          {USE_CUSTOM_WINDOW_CONTROLS && <WindowControls closeOnly />}
        </header>

        <main
          ref={main}
          inert={searching}
          className="min-h-0 flex-1 overflow-y-auto px-8 pt-6 pb-10 [-ms-overflow-style:none] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        >
          <div className="mx-auto w-full max-w-160">
            <div
              key={selected}
              className="[&_[data-found]]:rounded-lg [&_[data-found]]:bg-accent/60"
            >
              {ActiveSection && <ActiveSection />}
            </div>
          </div>
        </main>
      </div>

      <WindowActivityBridge />
    </div>
  );
}
