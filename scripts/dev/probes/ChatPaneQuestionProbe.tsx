import { createElement } from "react";
import { createRoot } from "react-dom/client";
import { ChatPane } from "@/modules/chat/ChatPane";

const tool = new URLSearchParams(location.search).get("tool") as "codex" | "claude" | "opencode";
createRoot(document.getElementById("root")!).render(createElement(ChatPane, {
  tab: { id: 1, kind: "chat", tool, sessionId: `isolated-${tool}`, title: "Isolated questions", cwd: "isolated-workspace", view: "chat" },
  visible: true, streaming: false, onStreamingChange: () => {}, onStoreMoved: () => {},
}));
