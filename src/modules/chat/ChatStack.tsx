import { cn } from "@/lib/utils";
import type { ChatTab, Tab } from "@/modules/tabs";
import { ChatPane } from "./ChatPane";

type Props = {
  tabs: Tab[];
  activeId: number;
};

/**
 * One layer per chat tab, the way the editor and notes stacks keep theirs: every pane stays
 * mounted and only the active one is on screen, so scrolling and a half-written draft survive
 * a switch to another tab and back.
 */
export function ChatStack({ tabs, activeId }: Props) {
  const chats = tabs.filter((t): t is ChatTab => t.kind === "chat" && !t.cold);
  if (chats.length === 0) return null;
  return (
    <div className="relative h-full w-full">
      {chats.map((tab) => {
        const visible = tab.id === activeId;
        return (
          <div
            key={tab.id}
            className={cn(
              "absolute inset-0",
              !visible && "invisible pointer-events-none",
            )}
            aria-hidden={!visible}
          >
            <ChatPane tab={tab} visible={visible} />
          </div>
        );
      })}
    </div>
  );
}
