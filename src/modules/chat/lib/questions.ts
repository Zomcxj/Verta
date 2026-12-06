import type { ConversationBlock, QuestionAnswer, QuestionField, QuestionOption, QuestionValue, SessionForm } from "@/lib/native";

export type QuestionDraft = ReadonlyMap<string, QuestionValue | undefined>;

export const CLAUDE_QUESTION_TOOL = "AskUserQuestion";

export function questionReceipt(form: SessionForm, answer: QuestionAnswer, atMs: number): ConversationBlock {
  const lines = form.title ? [form.title] : [];
  for (const field of form.fields) {
    if (field.hidden || !Object.prototype.hasOwnProperty.call(answer, field.key)) continue;
    const value = answer[field.key];
    const options = "options" in field ? field.options : undefined;
    const values = Array.isArray(value) ? value : [value];
    const labels = values.map((item) => options?.find((option) => option.value === item)?.label ?? String(item));
    lines.push(`${field.title || field.key}: ${labels.join(", ")}`);
  }
  return {
    id: `question-answer:${form.id}`,
    role: "user",
    kind: "question-answer",
    atMs,
    text: lines.join("\n"),
    tool: null,
    raw: null,
  };
}

export function claudeFields(input: unknown): QuestionField[] {
  if (
    !input || typeof input !== "object" || !("questions" in input) || !Array.isArray(input.questions)
  ) {
    return [];
  }
  const questions: unknown[] = input.questions;
  const fields: QuestionField[] = [];
  for (const question of questions) {
    if (
      !question || typeof question !== "object" || !("question" in question) ||
      typeof question.question !== "string" || !question.question.trim() ||
      !("options" in question) || !Array.isArray(question.options) || question.options.length === 0
    ) {
      return [];
    }
    const options: QuestionOption[] = [];
    const entries: unknown[] = question.options;
    for (const item of entries) {
      if (!item || typeof item !== "object" || !("label" in item) || typeof item.label !== "string" || !item.label.trim()) {
        return [];
      }
      options.push({
        value: item.label,
        label: item.label,
        description: "description" in item && typeof item.description === "string" ? item.description : undefined,
      });
    }
    fields.push({
      key: String(fields.length),
      title: question.question,
      type: "multiSelect" in question && question.multiSelect === true ? "multiselect" : "string",
      options,
      required: true,
      custom: true,
    });
  }
  return fields;
}

export function activeFields(fields: QuestionField[], values: QuestionDraft): QuestionField[] {
  return fields.filter((field) => field.when?.every(({ key, op, value }) => {
    const matches = values.get(key) === value;
    return op === "eq" ? matches : !matches;
  }) ?? true);
}

export function formAnswer(fields: QuestionField[], values: QuestionDraft): QuestionAnswer | null {
  const answers: [string, QuestionValue][] = [];
  for (const field of fields) {
    if (field.type === "external") return null;
    const value = values.get(field.key);
    if (value === undefined || (typeof value === "string" && value.trim() === "")) {
      if (field.required) return null;
      continue;
    }
    if (field.type === "multiselect" && Array.isArray(value)) {
      if (!field.required && value.length === 0) continue;
      if (value.length < (field.minItems ?? (field.required ? 1 : 0)) || value.length > (field.maxItems ?? Infinity)) {
        return null;
      }
    }
    answers.push([field.key, value]);
  }
  return Object.fromEntries(answers);
}
