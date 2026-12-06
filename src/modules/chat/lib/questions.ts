import type { ConversationBlock, PermissionRequest, QuestionAnswer, QuestionField, QuestionOption, QuestionValue, SessionForm } from "@/lib/native";

export type QuestionDraft = ReadonlyMap<string, QuestionValue | undefined>;

export const CLAUDE_QUESTION_TOOL = "AskUserQuestion";
export const PI_OTHER_OPTION = "Other (type your answer)";

/** Pi's dialog title is `header\n\nquestion`; the card and receipt use the question itself. */
function splitPiTitle(raw: string): { header: string; question: string } {
  const [header = "", ...rest] = raw.split(/\n{2,}/);
  const question = rest.join("\n\n").trim() || header.trim();
  return { header: header.trim(), question };
}

export function piQuestionForm(request: PermissionRequest): SessionForm | null {
  const inputs = Array.isArray(request.input) ? request.input : [request.input];
  const primary = inputs[0] && typeof inputs[0] === "object" ? inputs[0] as Record<string, unknown> : {};
  const title = splitPiTitle(typeof primary.title === "string" ? primary.title : "").question;
  const fields: QuestionField[] = inputs.flatMap((input, index): QuestionField[] => {
    const record = input && typeof input === "object" ? input as Record<string, unknown> : {};
    const questionTitle = splitPiTitle(typeof record.title === "string" ? record.title : "").question;
    const fieldTitle = questionTitle || title;
    const field = { key: String(index), title: fieldTitle || undefined, description: typeof record.message === "string" && record.message !== fieldTitle ? record.message : undefined };
    const method = typeof record.method === "string" ? record.method : request.action;
    const options = Array.isArray(record.options)
      ? record.options
      : index === 0 && request.resources.length > 0 ? request.resources : [];
    switch (method) {
      case "select": {
        const choices = [...new Set(options)]
          .filter((item): item is string => typeof item === "string" && item !== PI_OTHER_OPTION)
          .map((value) => ({ value, label: value }));
        // Pi's extension adds an "Other" choice followed by a second input dialog. The shared
        // question card already has an inline custom answer, so send that text as the select value
        // and the extension returns it without ever opening the follow-up dialog.
        return [{
          ...field, type: "string" as const, required: true,
          options: choices, custom: true,
        }];
      }
      case "confirm":
        return [{ ...field, type: "boolean" as const, required: true }];
      case "input":
      case "editor":
        return [{
          ...field, type: "string" as const, multiline: method === "editor", allowBlank: true,
          default: typeof record.prefill === "string" ? record.prefill : "",
          placeholder: typeof record.placeholder === "string" ? record.placeholder : undefined,
        }];
      default:
        return [];
    }
  });
  return fields.length > 0 ? { id: request.id, title, fields } : null;
}

export function questionReceipt(form: SessionForm, answer: QuestionAnswer, atMs: number): ConversationBlock {
  const lines: string[] = [];
  for (const field of form.fields) {
    if (field.hidden || !Object.prototype.hasOwnProperty.call(answer, field.key)) continue;
    const value = answer[field.key];
    const options = "options" in field ? field.options : undefined;
    const values = Array.isArray(value) ? value : [value];
    const labels = values.map((item) => options?.find((option) => option.value === item)?.label ?? String(item));
    const label = field.title || field.key;
    // Pi's card title and field title are the same question; writing both would duplicate it.
    if (form.title && label !== form.title && !lines.includes(form.title)) lines.push(form.title);
    lines.push(`${label}: ${labels.join(", ")}`);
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
    if (value === undefined || (typeof value === "string" && value.trim() === "" && !(field.type === "string" && field.allowBlank))) {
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
