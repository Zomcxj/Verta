import { describe, expect, it } from "vitest";
import type { QuestionField, QuestionValue } from "@/lib/native";
import { transcriptItems, userQuestions } from "./density";
import { PI_OTHER_OPTION, activeFields, claudeFields, formAnswer, piQuestionForm, questionReceipt } from "./questions";

describe("interactive questions", () => {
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
});
