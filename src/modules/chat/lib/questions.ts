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
  // A held `ask_user` call arrives as one request carrying every question, which is what the pane
  // draws as a single card. A dialog the extension opened on its own arrives as one record.
  const card = request.input && typeof request.input === "object" && !Array.isArray(request.input)
    ? (request.input as Record<string, unknown>).questions
    : undefined;
  const inputs = Array.isArray(card)
    ? card
    : Array.isArray(request.input) ? request.input : [request.input];
  const primary = inputs[0] && typeof inputs[0] === "object" ? inputs[0] as Record<string, unknown> : {};
  // A held call's questions have no single title of their own; the card's heading is the first
  // question's, and each question keeps its own field title.
  const title = Array.isArray(card)
    ? ""
    : splitPiTitle(typeof primary.title === "string" ? primary.title : "").question;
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
    // An answer keyed by something the field does not name is not this field's answer. Written as
    // a destructure rather than `Object.hasOwn`: this project's lib target predates it.
    if (field.hidden || !(field.key in answer)) continue;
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

/**
 * One receipt for a run of answers given in the same breath.
 *
 * Pi asks one dialog per question, but its own tool call answers them together - the transcript
 * holds a single `ask_user` result with `Q1/A1, Q2/A2` in it. Claude asks several questions in one
 * card, so it already produces one receipt. Folding pi's consecutive answers here is what makes the
 * two read the same way: one box, one heading, a line per question.
 *
 * Only blocks that are already receipts are folded, and only into the newest one: an answer the
 * reader gave after seeing the agent's next reply belongs to a different exchange.
 */
export function mergeReceipts(blocks: readonly ConversationBlock[]): ConversationBlock[] {
  const merged: ConversationBlock[] = [];
  for (const block of blocks) {
    const previous = merged[merged.length - 1];
    if (
      block.kind !== "question-answer" ||
      previous === undefined ||
      previous.kind !== "question-answer"
    ) {
      merged.push(block);
      continue;
    }
    merged[merged.length - 1] = {
      ...previous,
      // The later block's time keeps the box where the last answer was given.
      atMs: block.atMs,
      text: [previous.text, block.text].filter((line): line is string => Boolean(line)).join("\n"),
    };
  }
  return merged;
}

export function claudeFields(input: unknown): QuestionField[] {
  if (
    !input || typeof input !== "object" || !("questions" in input) || !Array.isArray(input.questions)
  ) {
    return [];
  }
  const questions: unknown[] = input.questions;
  const fields: QuestionField[] = [];
  const titles = new Set<string>();
  for (const question of questions) {
    if (
      !question || typeof question !== "object" || !("question" in question) ||
      typeof question.question !== "string" || !question.question.trim() ||
      !("options" in question) || !Array.isArray(question.options) || question.options.length === 0
    ) {
      return [];
    }
    if (titles.has(question.question)) return [];
    titles.add(question.question);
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

/**
 * dsh's `user-question/ask` card, as the shared question card's fields.
 *
 * The server's own question ids are the field keys, so the answer batch names each question once
 * without a second mapping. Options are answered by label, which is what the server's answer item
 * carries, and anything the reader types rides as custom text.
 */
export function dshQuestionFields(input: unknown): QuestionField[] {
  const questions =
    input && typeof input === "object" && !Array.isArray(input) && "questions" in input
      ? (input as { questions?: unknown }).questions
      : undefined;
  if (!Array.isArray(questions)) return [];
  const fields: QuestionField[] = [];
  for (const question of questions) {
    if (!question || typeof question !== "object") return [];
    const record = question as Record<string, unknown>;
    const id = typeof record.id === "string" ? record.id : "";
    const title = typeof record.question === "string" ? record.question.trim() : "";
    if (!id || !title) return [];
    const options: QuestionOption[] = [];
    if (Array.isArray(record.options)) {
      for (const item of record.options) {
        if (!item || typeof item !== "object") return [];
        const option = item as Record<string, unknown>;
        const label = typeof option.label === "string" ? option.label : "";
        if (!label) return [];
        options.push({
          value: label,
          label,
          description: typeof option.description === "string" ? option.description : undefined,
        });
      }
    }
    fields.push({
      key: id,
      title,
      description: typeof record.detail === "string" ? record.detail : undefined,
      type: record.multiSelect === true ? "multiselect" : "string",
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

/**
 * The answer to a whole card, or nothing at all.
 *
 * A card holding several questions is answered as one thing. Handing the agent a half-filled card
 * is worse than handing it nothing: opencode reads the blank ones as "Unanswered", ends the tool
 * call and asks the rest again, which looks like the question being interrupted and repeated.
 */
export function completeAnswer(
  fields: QuestionField[],
  values: QuestionDraft,
): QuestionAnswer | null {
  // A field the card does not draw is not a question the reader can answer, so it is not asked for
  // and not sent either.
  const asked = fields.filter((field) => !field.hidden);
  if (asked.length === 0) return null;
  const answer = formAnswer(asked, values);
  if (answer === null) return null;
  return asked.every((field) => field.key in answer) ? answer : null;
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
