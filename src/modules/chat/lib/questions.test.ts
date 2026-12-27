import { describe, expect, it } from "vitest";
import type { QuestionField, QuestionValue } from "@/lib/native";
import { transcriptItems, userQuestions } from "./density";
import { PI_OTHER_OPTION, activeFields, claudeFields, completeAnswer, dshQuestionFields, formAnswer, mergeReceipts, piQuestionForm, questionReceipt } from "./questions";

describe("interactive questions", () => {
  it("does not submit an empty answer when no questions are visible", () => {
    expect(completeAnswer([], new Map())).toBeNull();
    expect(completeAnswer([{ key: "hidden", type: "string", hidden: true }], new Map())).toBeNull();
    const gated: QuestionField[] = [{ key: "detail", type: "string", when: [{ key: "expand", op: "eq", value: true }] }];
    expect(completeAnswer(activeFields(gated, new Map()), new Map())).toBeNull();
  });

  it("shows one Pi question once and keeps the receipt to question plus answer", () => {
    const request = { id: "pi-2", action: "select", resources: ["One", "Two"], message: null, input: { title: "问题一 · 习惯\n\n你写东西时更偏向哪种习惯？" } };
    const form = piQuestionForm(request);
    expect(form).not.toBeNull();
    if (form === null) throw new Error("expected a Pi question form");
    expect(form.title).toBe("你写东西时更偏向哪种习惯？");
    expect(form.fields[0]?.title).toBe(form.title);
    const receipt = questionReceipt(form, { "0": "看情况" }, 100);
    expect(receipt.text ?? "").toContain("你写东西时更偏向哪种习惯？: 看情况");
    expect((receipt.text ?? "").split("你写东西时更偏向哪种习惯？")).toHaveLength(2);
  });

  it("requires an explicit Pi choice and preserves the exact RPC option", () => {
    const request = { id: "pi-1", action: "select", resources: ["Keep changes", "Review first"], message: null, input: { title: "Continue?" } };
    const form = piQuestionForm(request);
    expect(form?.title).toBe("Continue?");
    expect(form?.fields).toMatchObject([{ options: [{ value: "Keep changes", label: "Keep changes" }, { value: "Review first", label: "Review first" }], custom: true }]);
    expect(JSON.stringify(form?.fields)).not.toContain(PI_OTHER_OPTION);
    expect(formAnswer(form?.fields ?? [], new Map())).toBeNull();
    expect(formAnswer(form?.fields ?? [], new Map([["0", "Review first"]]))).toEqual({ "0": "Review first" });
    // A typed custom answer is sent as the select value, so Pi never opens a second input dialog.
    expect(formAnswer(form?.fields ?? [], new Map([["0", "My own answer"]]))).toEqual({ "0": "My own answer" });
    expect(piQuestionForm({ ...request, action: "confirm" })?.fields).toMatchObject([{ type: "boolean", required: true }]);
    expect(piQuestionForm({ ...request, action: "editor", input: { prefill: "first\nsecond" } })?.fields).toMatchObject([{ type: "string", multiline: true, default: "first\nsecond" }]);
    const input = piQuestionForm({ ...request, action: "input" });
    expect(formAnswer(input?.fields ?? [], new Map([["0", "  "]]))).toEqual({ "0": "  " });
  });
  it("shows submitted labels and custom values even with tools hidden, without adding a rail marker", () => {
    const receipt = questionReceipt({ id: "frm_1", title: "Preferences", fields: [
      { key: "pick", title: "Format", type: "string", options: [{ value: "b", label: "Brief" }] },
      { key: "many", title: "Sections", type: "multiselect", options: [{ value: "api", label: "API" }] },
      { key: "hidden", type: "string", hidden: true },
    ] }, { pick: "b", many: ["api", "Appendix"], hidden: "internal" }, 100);
    expect(receipt.text).toBe("Preferences\nFormat: Brief\nSections: API, Appendix");
    const items = transcriptItems([receipt], "hidden");
    expect(items).toHaveLength(1);
    expect(items[0]?.kind).toBe("block");
    expect(userQuestions(items)).toEqual([]);
  });

  it("adapts Claude's choices and keeps the original question order", () => {
    const options = [{ label: "Brief", description: "Short" }, { label: "Detailed" }];
    const fields = claudeFields({ questions: [
      { question: "Which format?", options },
      { question: "Which sections?", multiSelect: true, options },
    ] });
    expect(fields).toMatchObject([
      { key: "0", type: "string", title: "Which format?", required: true, custom: true },
      { key: "1", type: "multiselect", title: "Which sections?", required: true, custom: true },
    ]);
    expect(fields[0]).toHaveProperty("options.0", { label: "Brief", value: "Brief", description: "Short" });
    expect(claudeFields({ questions: [{ question: "Missing choices" }] })).toEqual([]);
  });

  it("refuses Claude questions whose duplicate text cannot be keyed separately", () => {
    const duplicate = { question: "Which format?", options: [{ label: "Brief" }] };
    expect(claudeFields({ questions: [duplicate, duplicate] })).toEqual([]);
  });

  it("answers a card as a whole, so a half-filled card is never sent", () => {
    // opencode reads a blank question as "Unanswered", ends the tool call and asks the rest again;
    // the card must therefore stay open instead of sending the part that is filled in.
    const fields: QuestionField[] = [
      { key: "q0", type: "string", options: [{ label: "前端框架", value: "前端框架" }], custom: true },
      { key: "q1", type: "string", options: [{ label: "出题追问", value: "出题追问" }], custom: true },
    ];
    expect(completeAnswer(fields, new Map([["q0", "前端框架"]]))).toBeNull();
    expect(completeAnswer(fields, new Map())).toBeNull();
    expect(completeAnswer(fields, new Map([["q0", "前端框架"], ["q1", "出题追问"]])))
      .toEqual({ q0: "前端框架", q1: "出题追问" });
    // A question that is off the card is not asked for, and not sent either.
    const paged: QuestionField[] = [...fields, { key: "hidden", type: "number", hidden: true }];
    expect(completeAnswer(paged, new Map([["q0", "前端框架"], ["q1", "出题追问"]])))
      .toEqual({ q0: "前端框架", q1: "出题追问" });
  });

  it("uses option values, preserves false, and omits inactive answers", () => {
    const fields: QuestionField[] = [
      { key: "pick", type: "string", options: [{ label: "Brief", value: "b" }], required: true },
      { key: "many", type: "multiselect", options: [{ label: "One", value: "1" }], required: true },
      { key: "expand", type: "boolean" },
      { key: "details", type: "string", required: true, when: [{ key: "expand", op: "eq", value: true }] },
      { key: "hidden", type: "number", hidden: true, default: 0 },
    ];
    const values = new Map<string, QuestionValue>([
      ["pick", "b"], ["many", ["1"]], ["expand", false], ["details", "stale"], ["hidden", 0],
    ]);
    const active = activeFields(fields, values);
    expect(active.map((field) => field.key)).toEqual(["pick", "many", "expand", "hidden"]);
    expect(formAnswer(active, values)).toEqual({ pick: "b", many: ["1"], expand: false, hidden: 0 });
    expect(formAnswer(active, new Map(values).set("many", []))).toBeNull();
    const expanded = new Map(values).set("expand", true).set("details", " ");
    expect(formAnswer(activeFields(fields, expanded), expanded)).toBeNull();
  });

  it("folds pi's one-dialog-at-a-time answers into the one box claude draws", () => {
    // Pi's own tool result is a single `ask_user` call carrying `Q1/A1, Q2/A2`, so the pane should
    // show one receipt rather than one per dialog it had to draw.
    const first = questionReceipt(
      { id: "pi-a", title: "你更喜欢哪种天气？", fields: [{ key: "0", title: "你更喜欢哪种天气？", type: "string", required: true }] },
      { "0": "晴天（推荐）" },
      100,
    );
    const second = questionReceipt(
      { id: "pi-b", title: "周末你更想怎么度过？", fields: [{ key: "0", title: "周末你更想怎么度过？", type: "string", required: true }] },
      { "0": "出去探险（推荐）" },
      200,
    );
    const merged = mergeReceipts([first, second]);
    expect(merged).toHaveLength(1);
    expect(merged[0]?.text).toBe("你更喜欢哪种天气？: 晴天（推荐）\n周末你更想怎么度过？: 出去探险（推荐）");
    // The box stays where the last answer was given.
    expect(merged[0]?.atMs).toBe(200);
  });

  it("reads a held ask_user call as one card with a field per question", () => {
    // Pi announces the whole call before opening any dialog, so the pane gets every question at
    // once and draws one card - the same shape claude's AskUserQuestion already has.
    const held = {
      id: "ask:call-1",
      action: "select",
      resources: [],
      message: null,
      input: {
        questions: [
          { title: "天气偏好\n\n你更喜欢哪种天气？", method: "select", options: ["晴天", "雨天"] },
          { title: "周末安排\n\n周末更想怎么度过？", method: "select", options: ["出门", "宅家"] },
        ],
      },
    };
    const form = piQuestionForm(held);
    expect(form?.id).toBe("ask:call-1");
    expect(form?.fields).toHaveLength(2);
    expect(form?.fields.map((field) => field.title)).toEqual([
      "你更喜欢哪种天气？",
      "周末更想怎么度过？",
    ]);
    expect(form?.fields[1]).toMatchObject({ options: [{ value: "出门" }, { value: "宅家" }] });
  });

  it("keeps a dialog the extension opened on its own as a single question", () => {
    const dialog = { id: "dialog-1", action: "select", resources: ["One", "Two"], message: null, input: { title: "Continue?" } };
    const form = piQuestionForm(dialog);
    expect(form?.id).toBe("dialog-1");
    expect(form?.fields).toHaveLength(1);
    expect(form?.title).toBe("Continue?");
  });

  it("does not fold an answer across a reply, and leaves other blocks alone", () => {
    const receipt = questionReceipt(
      { id: "pi-a", title: "Continue?", fields: [{ key: "0", title: "Continue?", type: "string", required: true }] },
      { "0": "yes" },
      100,
    );
    const reply = { id: "live:1:text", role: "assistant" as const, kind: "text" as const, atMs: 150, text: "done", tool: null, raw: null };
    const later = questionReceipt(
      { id: "pi-c", title: "And then?", fields: [{ key: "0", title: "And then?", type: "string", required: true }] },
      { "0": "rest" },
      200,
    );
    const merged = mergeReceipts([receipt, reply, later]);
    expect(merged).toHaveLength(3);
    expect(merged.map((block) => block.id)).toEqual([receipt.id, reply.id, later.id]);
  });
});

describe("dshQuestionFields", () => {
  it("maps a dsh question card onto the shared fields", () => {
    const fields = dshQuestionFields({
      questions: [
        { id: "one", question: "which?", header: "pick", detail: "pick one",
          options: [{ label: "A", description: "first" }, { label: "B" }] },
        { id: "two", question: "how many?", multiSelect: true,
          options: [{ label: "1" }, { label: "2" }] },
      ],
    });
    expect(fields).toHaveLength(2);
    expect(fields[0]).toMatchObject({
      key: "one", title: "which?", description: "pick one", type: "string", required: true, custom: true,
    });
    const first = fields[0];
    if (first === undefined || first.type !== "string") throw new Error("expected a string field");
    expect(first.options).toEqual([
      { value: "A", label: "A", description: "first" },
      { value: "B", label: "B", description: undefined },
    ]);
    expect(fields[1]).toMatchObject({ key: "two", type: "multiselect", required: true });
  });

  it("refuses a card with no question or no id", () => {
    expect(dshQuestionFields({ questions: [] })).toEqual([]);
    expect(dshQuestionFields({ questions: [{ question: "no id", options: [{ label: "A" }] }] })).toEqual([]);
    expect(dshQuestionFields({ questions: [{ id: "x", question: "" }] })).toEqual([]);
    expect(dshQuestionFields(null)).toEqual([]);
  });
});
