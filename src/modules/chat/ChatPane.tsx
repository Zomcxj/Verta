import { useT } from "@/modules/i18n";
import type { ChatTab } from "@/modules/tabs";

type Props = {
  tab: ChatTab;
  /** False when another tab is on screen; the pane stays mounted so its place survives. */
  visible: boolean;
};

/**
 * One stored session as a transcript.
 *
 * The transcript itself arrives in the next step of this feature; what this step proves is the
 * way in - the row action, the tab, and the restore - so the pane names the session it was
 * opened for and nothing more.
 */
export function ChatPane({ tab }: Props) {
  const t = useT();
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="shrink-0 border-b border-border/60 px-3 py-1.5 text-xs text-muted-foreground">
        {tab.title}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-3 py-2 text-xs text-muted-foreground">
        {t("chat.opening")}
      </div>
    </div>
  );
}
