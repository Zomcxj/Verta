import { createElement } from "react";
import { createRoot } from "react-dom/client";
import { QuestionCard } from "@/modules/chat/QuestionCard";

declare global {
  interface Window {
    replies: unknown[];
  }
}

window.replies = [];
createRoot(document.getElementById("root")!).render(
  createElement(QuestionCard, {
    form: {
      id: "isolated",
      title: "Choice",
      fields: [{
        key: "pick",
        type: "string",
        required: true,
        custom: true,
        options: [{ value: "A", label: "A" }],
      }],
    },
    onReply: async (answer) => {
      window.replies.push(answer);
    },
  }),
);
