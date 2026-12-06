import { useT } from "@/modules/i18n";
import type { ChatView } from "@/modules/tabs";

/**
 * The button that switches one chat tab between its transcript and its terminal.
 *
 * It names the surface it will show, not the one on screen: a button labelled with where you
 * already are reads as a status, and the reader clicks it to find out what happens.
 */
export function ChatViewToggle({
  view,
  onToggle,
}: {
  view: ChatView;
  onToggle: () => void;
}) {
  const t = useT();
  return (
    <button
      type="button"
      data-chat-view-toggle={view}
      title={view === "chat" ? t("chat.terminalView") : t("chat.chatView")}
      onClick={onToggle}
      className="inline-flex h-[18px] shrink-0 items-center justify-center rounded border border-border/60 px-1.5 py-0 font-mono text-[10px] leading-none text-muted-foreground hover:bg-accent/40"
    >
      {view === "chat" ? t("chat.terminalView") : t("chat.chatView")}
    </button>
  );
}