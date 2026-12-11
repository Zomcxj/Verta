import { useT } from "@/modules/i18n";
import type { ChatView } from "@/modules/tabs";

/**
 * The button that switches one chat tab between its transcript and its terminal.
 *
 * It names the surface on screen - the reader asked for the mode they are in, not the one the
 * button would move to - and the tooltip names what clicking it does.
 */
export function ChatViewToggle({
  view,
  onToggle,
}: {
  view: ChatView;
  onToggle: () => void;
}) {
  const t = useT();
  const here = view === "chat" ? t("chat.chatView") : t("chat.terminalView");
  const next = view === "chat" ? t("chat.terminalView") : t("chat.chatView");
  return (
    <button
      type="button"
      data-chat-view-toggle={view}
      title={next}
      onClick={onToggle}
      className="inline-flex h-[18px] shrink-0 items-center justify-center rounded border border-border/60 px-1.5 py-0 font-mono text-[10px] leading-none text-muted-foreground hover:bg-accent/40"
    >
      {here}
    </button>
  );
}
