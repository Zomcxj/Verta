import { cn } from "@/lib/utils";
import type { ChatTab, Tab } from "@/modules/tabs";
import { ChatPane } from "./ChatPane";

type Props = {
  tabs: Tab[];
  activeId: number;
  /** Switch one chat tab between its transcript and its terminal. */
  onToggleView: (tabId: number) => void;
  /** A pane reports whether a reply is streaming, so the switch can refuse while it is. */
  onStreamingChange: (tabId: number, streaming: boolean) => void;
  /** A pane changed the session's own store, so the terminal behind it has to read it again. */
  onStoreMoved: (tabId: number) => void;
};

/**
 * One layer per chat tab, the way the editor and notes stacks keep theirs: every pane stays
 * mounted and only the active one is on screen, so scrolling and a half-written draft survive
 * a switch to another tab and back.
 */
export function ChatStack({
  tabs,
  activeId,
  onToggleView,
  onStreamingChange,
  onStoreMoved,
}: Props) {
  const chats = tabs.filter((t): t is ChatTab => t.kind === "chat" && !t.cold);
  if (chats.length === 0) return null;
  return (
    <div className="relative h-full w-full">
      {chats.map((tab) => {
        // A chat tab in its terminal view is drawn by the terminal layer instead.
        const visible = tab.id === activeId && tab.view !== "terminal";
        return (
          <div
            key={tab.id}
            className={cn(
              "absolute inset-0",
              !visible && "invisible pointer-events-none",
            )}
            aria-hidden={!visible}
          >
            <ChatPane
              tab={tab}
              visible={visible}
              streaming={tab.streaming === true}
              onToggleView={() => onToggleView(tab.id)}
              onStreamingChange={(streaming) =>
                onStreamingChange(tab.id, streaming)
              }
              onStoreMoved={() => onStoreMoved(tab.id)}
            />
          </div>
        );
      })}
    </div>
  );
}
