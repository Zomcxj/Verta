import { createElement } from "react";
import { createRoot } from "react-dom/client";
import { ChatPane } from "@/modules/chat/ChatPane";
import { nativeInvoke, probe } from "./question-native-transport";

const root = createRoot(document.getElementById("root")!);
async function until<T>(read: () => T): Promise<NonNullable<T>> {
  const start = Date.now();
  while (Date.now() - start < 15000) {
    const value = read();
    if (value) return value as NonNullable<T>;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error("Timed out waiting for real ChatPane DOM");
}
function button(text: string) {
  return [...document.querySelectorAll<HTMLButtonElement>("[data-chat-question] button")].find((el) => el.textContent === text && !el.disabled);
}
async function submitQuestion() {
  for (;;) {
    const card = await until(() => document.querySelector<HTMLElement>("[data-chat-question]"));
    const radio = card.querySelector<HTMLInputElement>('input[type="radio"]');
    if (radio && !radio.checked) radio.click();
    for (const checkbox of card.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')) {
      if (!checkbox.checked) checkbox.click();
    }
    const select = card.querySelector<HTMLSelectElement>("select");
    if (select && select.value !== "false") {
      const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set;
      setter?.call(select, "false");
      select.dispatchEvent(new Event("change", { bubbles: true }));
    }
    const action = await until(() => {
      const submit = card.querySelector<HTMLButtonElement>('button[type="submit"]:not(:disabled)');
      if (submit) return submit;
      return [...card.querySelectorAll<HTMLButtonElement>('button[type="button"]')]
        .find((el) => !el.disabled && el.textContent !== "跳过提问") ?? null;
    });
    console.info("[native-chatpane] click", probe.current?.agent, probe.current?.action, action.type, action.textContent);
    action.click();
    if (action.type === "submit") return;
  }
}
async function run() {
  const cases = await nativeInvoke<any[]>("native_harness_cases");
  const outcomes = [];
  for (const item of cases) {
    probe.current = item;
    probe.steps = [];
    probe.replied = false;
    const pendingCommand = item.agent === "codex" ? "native_harness_codex_pending" : "native_harness_pending_count";
    const pendingArgs = item.agent === "codex" ? { sessionId: item.body.sessionId } : { agent: item.agent, sessionId: item.body.sessionId };
    probe.pendingCounts = [await nativeInvoke<number>(pendingCommand, pendingArgs)];
    let checkpointVerified = false;
    const uiEvidence: string[] = [];
    root.render(createElement(ChatPane, {
      key: item.body.sessionId,
      tab: { id: 1, kind: "chat", tool: item.agent, sessionId: item.body.sessionId, title: "Native isolated question", cwd: "isolated-workspace", view: "chat" },
      visible: true, streaming: false, onStreamingChange: () => {}, onStoreMoved: () => {},
    }));
    await until(() => document.querySelector("[data-chat-question]"));
    const multi = item.action === "extension_multi";
    const visibleCards = document.querySelectorAll("[data-chat-question]").length;
    if (visibleCards !== (multi ? 2 : 1)) throw new Error(`Expected ${multi ? 2 : 1} fixture questions, got ${visibleCards}`);
    uiEvidence.push(multi ? "multiple-questions-visible" : "question-visible");
    const skip = item.action.endsWith("skip") || item.action.endsWith("stale") || (item.agent === "opencode" && item.retryOnError);
    if (skip) {
      (await until(() => button("跳过提问"))).click();
    } else if (multi) {
      await submitQuestion();
      await until(() => document.querySelectorAll("[data-chat-question]").length === 1);
      uiEvidence.push("first-card-removed");
      await submitQuestion();
      uiEvidence.push("cards-independent");
    } else {
      if (item.agent === "opencode") {
        await submitQuestion();
      } else {
        await submitQuestion();
      }
    }
    if (item.retryOnError) {
      await until(() => document.querySelector('[data-chat-question] [role="alert"]'));
      await until(() => probe.pendingCounts.length === 2);
      uiEvidence.push("failure-alert-question-retained");
      if (probe.pendingCounts.join() !== "1,1") throw new Error("Failed reply lost pending question");
      if (item.agent !== "opencode") {
        checkpointVerified = await nativeInvoke<boolean>("native_harness_recover", { agent: item.agent, action: item.action });
      }
      if (item.agent === "opencode") {
        (await until(() => button("跳过提问"))).click();
      } else {
        await submitQuestion();
      }
    }
    await until(() => !document.querySelector("[data-chat-question]"));
    await until(() => probe.pendingCounts.length === (multi ? 3 : item.retryOnError ? 3 : 2));
    uiEvidence.push("question-removed");
    const expected = item.action.endsWith("stale") ? "1,1" : item.retryOnError ? "1,1,0" : multi ? "2,1,0" : "1,0";
    if (probe.pendingCounts.join() !== expected) throw new Error(`Unexpected pending counts ${item.action}: ${probe.pendingCounts}; ${JSON.stringify(probe.steps)}`);
    const last = probe.steps.at(-1)!;
    outcomes.push({ ...item, ...last, steps: [...probe.steps], pendingCounts: [...probe.pendingCounts], checkpointVerified, uiEvidence });
    root.render(null);
    await until(() => !document.querySelector("[data-chat-question]"));
  }
  await nativeInvoke("native_harness_finish", { outcomes });
}
run().catch(async (error) => {
  console.error(error);
  await nativeInvoke("native_harness_finish", { outcomes: [{ agent: "harness", action: "ui", command: "", ok: false, value: null, error: String(error) }] });
});
