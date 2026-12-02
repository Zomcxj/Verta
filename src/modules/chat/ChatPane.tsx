import { native, type ConversationBlock } from "@/lib/native";
import { useT } from "@/modules/i18n";
import type { ChatTab } from "@/modules/tabs";
import { useEffect, useState } from "react";
import { BlockView } from "./BlockView";

type Props = {
  tab: ChatTab;
  /** False when another tab is on screen; the pane stays mounted so its place survives. */
  visible: boolean;
};

/**
 * One stored session as a transcript.
 *
 * The read is deferred until the pane is first shown: a chat tab restored at launch is not
 * worth a query on a store nobody has asked to see yet.
 */
export function ChatPane({ tab, visible }: Props) {
  const t = useT();
  const [blocks, setBlocks] = useState<ConversationBlock[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [reading, setReading] = useState(true);

  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    setReading(true);
    native
      .agentConversation(tab.tool, tab.sessionId)
      .then((page) => {
        if (cancelled) return;
        setBlocks(page.blocks);
        setError(null);
      })
      .catch((failure: unknown) => {
        if (cancelled) return;
        setError(String(failure));
      })
      .finally(() => {
        if (!cancelled) setReading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [visible, tab.tool, tab.sessionId]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="shrink-0 truncate border-b border-border/60 px-3 py-1.5 text-xs text-muted-foreground">
        {tab.title}
      </div>
      <div className="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto px-3 py-2">
        {error ? (
          <p className="text-xs text-destructive">
            {t("chat.loadFailed", { error })}
          </p>
        ) : blocks.length === 0 ? (
          <p className="text-xs text-muted-foreground">
            {reading ? t("chat.opening") : t("chat.empty")}
          </p>
        ) : (
          blocks.map((block) => <BlockView key={block.id} block={block} />)
        )}
      </div>
    </div>
  );
}
