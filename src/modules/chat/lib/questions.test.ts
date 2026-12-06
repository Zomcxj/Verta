import { describe, expect, it } from "vitest";
import type { QuestionField, QuestionValue } from "@/lib/native";
import { transcriptItems, userQuestions } from "./density";
import { activeFields, claudeFields, formAnswer, questionReceipt } from "./questions";

describe("interactive questions", () => {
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
