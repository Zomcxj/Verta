import { lazy, Suspense } from "react";
import type { ComponentProps } from "react";
import type { ChatStack as ChatStackType } from "@/modules/chat/ChatStack";

const ChatStackInner = lazy(() =>
  import("@/modules/chat/ChatStack").then((m) => ({ default: m.ChatStack })),
);

type Props = ComponentProps<typeof ChatStackType>;

export function ChatStack(props: Props) {
  if (!props.tabs.some((tab) => tab.kind === "chat" && !tab.cold)) return null;
  return (
    <Suspense fallback={null}>
      <ChatStackInner {...props} />
    </Suspense>
  );
}
