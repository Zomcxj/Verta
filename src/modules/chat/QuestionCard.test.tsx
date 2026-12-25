import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { QuestionCard } from "./QuestionCard";
import type { SessionForm } from "@/lib/native";

function form(fields: SessionForm["fields"]): SessionForm {
  return { id: "form-1", title: "Agent 有问题需要你回答", fields };
}

const twoQuestions: SessionForm["fields"] = [
  { key: "0", title: "你更喜欢哪种天气？", type: "string", required: true, options: [{ value: "晴天", label: "晴天" }, { value: "雨天", label: "雨天" }] },
  { key: "1", title: "周末你更想怎么度过？", type: "string", required: true, options: [{ value: "出门", label: "出门" }, { value: "宅家", label: "宅家" }] },
];

function html(value: SessionForm) {
  return renderToString(
    createElement(QuestionCard, { form: value, onReply: async () => {} }),
  );
}

describe("question card", () => {
  it("disables empty invisible forms while leaving skip available", () => {
    for (const fields of [[], [{ key: "hidden", type: "string" as const, hidden: true }], [{ key: "detail", type: "string" as const, when: [{ key: "expand", op: "eq" as const, value: true }] }]]) {
      const out = html(form(fields));
      expect(out).toMatch(/<button[^>]*\sdisabled=""[^>]*>提交答案/);
      expect(out).toMatch(/<button(?![^>]*\sdisabled=)[^>]*>跳过提问/);
      expect(out).toContain("此类提问暂时无法在对话面板中回答。");
    }
  });

  it("masks a secret custom answer even when the question has options", () => {
    const out = html(form([{
      key: "token", title: "Token", type: "string", secret: true, custom: true,
      options: [{ value: "skip", label: "Skip" }],
    }]));
    const customInput = out.match(/<input[^>]*placeholder="自定义答案"[^>]*>/)?.[0] ?? "";
    expect(customInput).toContain('type="password"');
  });

  it("does not reveal a multiline secret in a textarea", () => {
    const out = html(form([{ key: "secret", type: "string", secret: true, multiline: true }]));
    expect(out).not.toContain("<textarea");
    expect(out).toContain('type="password"');
  });
  it("shows one question at a time with the arrows to move between them", () => {
    const out = html(form(twoQuestions));
    // The first question is on screen; the second is not drawn until the arrow is pressed.
    expect(out).toContain("你更喜欢哪种天气？");
    expect(out).not.toContain("周末你更想怎么度过？");
    expect(out).toContain("第 1 / 2 题");
    expect(out).toContain("下一题");
    expect(out).toContain("上一题");
    // The last step is the one that submits; an earlier step must not offer to.
    expect(out).not.toContain("提交答案");
  });

  it("keeps a single question as the whole card, with no paging", () => {
    const first = twoQuestions[0];
    if (first === undefined) throw new Error("expected a question field");
    const out = html(form([first]));
    expect(out).toContain("你更喜欢哪种天气？");
    expect(out).not.toContain("第 1 / 1 题");
    expect(out).not.toContain("下一题");
    expect(out).not.toContain("上一题");
    expect(out).toContain("提交答案");
  });

  it("will not submit a question that was left blank", () => {
    // opencode's own questions carry no `required` flag, and a blank answer reaches the agent as
    // "Unanswered": it ends the tool call and asks the same thing again. Submitting must wait.
    const opencode: SessionForm["fields"] = [
      { key: "q0", title: "学习方向", type: "string", options: [{ value: "前端框架", label: "前端框架" }], custom: true },
    ];
    const out = html(form(opencode));
    expect(out).toContain("学习方向");
    expect(out).toMatch(/<button[^>]*disabled[^>]*>提交答案/);
  });

  it("offers the custom answer as one more option, with a control of its own", () => {
    // Reported as "把自定义回答左侧增加按钮选项": the custom field was a bare input under the
    // choices, which read as a note rather than as something you can pick. It is picked before it
    // is typed in - a field that answers the question on every keystroke is not an option.
    const opencode: SessionForm["fields"] = [
      { key: "q0", title: "学习方向", type: "string", options: [{ value: "前端框架", label: "前端框架" }], custom: true },
    ];
    const out = html(form(opencode));
    // A real radio, so the mark is there the moment it is clicked; nothing is picked yet.
    const customRadio = out.match(/<input[^>]*type="radio"[^>]*aria-label="自定义答案"[^>]*>/)?.[0] ?? "";
    expect(customRadio).not.toBe("");
    expect(customRadio).not.toContain("checked");
    // And the field is dead until it is picked, so no stray keystroke answers the question.
    const customInput = out.match(/<input[^>]*placeholder="自定义答案"[^>]*>/)?.[0] ?? "";
    expect(customInput).toContain("disabled");
    // Reported as "oc点击多一个不选择选项 删除": a choice nothing can answer is not offered.
    expect(out).not.toContain("不选择");
  });
});
