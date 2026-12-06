import { useEffect, useId, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { QuestionAnswer, QuestionField, QuestionValue, SessionForm } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { activeFields, formAnswer, type QuestionDraft } from "./lib/questions";

export function QuestionCard({ form, onReply, continueValue, focusText }: {
  form: SessionForm;
  onReply: (answer: QuestionAnswer | null) => Promise<void>;
  continueValue?: string;
  focusText?: boolean;
}) {
  const t = useT();
  const heading = useId();
  const formRef = useRef<HTMLFormElement>(null);
  useEffect(() => {
    if (focusText) formRef.current?.querySelector<HTMLElement>('input[type="text"], textarea')?.focus();
  }, [focusText]);
  const [values, setValues] = useState<QuestionDraft>(() => new Map(
    form.fields.map((field) => [field.key, "default" in field ? field.default : undefined]),
  ));
  const [busy, setBusy] = useState<"submit" | "skip" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const active = activeFields(form.fields, values);
  const unsupported = form.fields.length === 0 || active.some((field) => field.type === "external");
  const answer = unsupported ? null : formAnswer(active, values);

  const reply = async (response: QuestionAnswer | null) => {
    if (busy !== null) return;
    setBusy(response === null ? "skip" : "submit");
    setError(null);
    try {
      await onReply(response);
    } catch (failure: unknown) {
      setError(String(failure));
    } finally {
      setBusy(null);
    }
  };

  return (
    <form
      ref={formRef}
      data-chat-question=""
      aria-labelledby={heading}
      aria-busy={busy !== null}
      className="grid gap-2.5 rounded-lg border border-border bg-card px-3 py-2.5 text-xs"
      onSubmit={(event) => {
        event.preventDefault();
        if (answer !== null) void reply(answer);
      }}
    >
      <h2 id={heading} className="break-words font-semibold" aria-live="polite">
        {form.title || t("chat.questionTitle")}
      </h2>
      {unsupported ? (
        <p className="text-muted-foreground">{t("chat.questionUnsupported")}</p>
      ) : active.filter((field) => !field.hidden).map((field) => (
        <QuestionInput
          key={field.key}
          field={field}
          hideLegend={Boolean(form.title && field.title?.trim() === form.title.trim())}
          value={values.get(field.key)}
          onChange={(value) => setValues((current) => new Map(current).set(field.key, value))}
          disabled={busy !== null}
        />
      ))}
      {error !== null ? (
        <p role="alert" className="break-words text-destructive">{t("chat.permissionFailed", { error })}</p>
      ) : null}
      <div className="flex flex-wrap justify-end gap-1.5">
        <Button type="button" size="xs" variant="ghost" disabled={busy !== null} onClick={() => void reply(null)}>
          {busy === "skip" ? t("chat.questionSubmitting") : t("chat.questionSkip")}
        </Button>
        <Button type="submit" size="xs" disabled={answer === null || busy !== null}>
          {busy === "submit" ? t("chat.questionSubmitting") : continueValue !== undefined && answer?.answer === continueValue ? t("chat.questionContinue") : t("chat.questionSubmit")}
        </Button>
      </div>
    </form>
  );
}

type FieldProps = {
  field: QuestionField;
  value: QuestionValue | undefined;
  onChange: (value: QuestionValue | undefined) => void;
};

function QuestionInput({ field, value, onChange, disabled, hideLegend }: FieldProps & { disabled: boolean; hideLegend: boolean }) {
  const t = useT();
  const id = useId();
  const title = field.title || field.key;
  const detail = field.description ? `${id}-description` : undefined;
  const numeric = field.type === "number" || field.type === "integer";
  if (field.type === "external") return null;

  return (
    <fieldset disabled={disabled} aria-describedby={detail} className="grid min-w-0 gap-1">
      <legend className={hideLegend ? "sr-only" : "break-words text-xs font-medium"}>{title}</legend>
      {detail ? <p id={detail} className="break-words text-muted-foreground">{field.description}</p> : null}
      {field.type === "multiselect" || (field.type === "string" && field.options?.length) ? (
        <ChoiceInput field={field} value={value} onChange={onChange} />
      ) : field.type === "boolean" ? (
        <select
          aria-label={title}
          className="h-7 w-fit rounded border border-border bg-background px-2"
          value={typeof value === "boolean" ? String(value) : ""}
          onChange={(event) => {
            const selected = event.currentTarget.value;
            onChange(selected === "" ? undefined : selected === "true");
          }}
        >
          <option value="" disabled={field.required}>{t("chat.questionNoChoice")}</option>
          <option value="true">{t("chat.questionYes")}</option>
          <option value="false">{t("chat.questionNo")}</option>
        </select>
      ) : field.type === "string" && field.multiline ? (
        <textarea
          aria-label={title}
          className="min-h-20 w-full resize-y rounded-md border border-input bg-background px-2 py-1 text-xs"
          value={typeof value === "string" ? value : ""}
          placeholder={field.placeholder}
          onChange={(event) => onChange(event.currentTarget.value)}
        />
      ) : (
        <Input
          aria-label={title}
          className="h-7 rounded-md text-xs"
          type={numeric ? "number" : "text"}
          value={typeof value === "string" || typeof value === "number" ? value : ""}
          placeholder={field.type === "string" ? field.placeholder : undefined}
          min={numeric ? field.minimum : undefined}
          max={numeric ? field.maximum : undefined}
          step={field.type === "number" ? "any" : undefined}
          required={field.required}
          onChange={(event) => {
            const input = event.currentTarget;
            onChange(numeric ? (Number.isFinite(input.valueAsNumber) ? input.valueAsNumber : undefined) : input.value);
          }}
        />
      )}
    </fieldset>
  );
}

function ChoiceInput({ field, value, onChange }: FieldProps & {
  field: Extract<QuestionField, { type: "string" | "multiselect" }>;
}) {
  const t = useT();
  const name = useId();
  const multiple = field.type === "multiselect";
  const options = field.options ?? [];
  const selected = Array.isArray(value) ? value : typeof value === "string" ? [value] : [];
  const [custom, setCustom] = useState(() => selected.find((choice) =>
    !options.some((option) => option.value === choice),
  ) ?? "");
  const [checked, setChecked] = useState(() => selected.filter((choice) =>
    options.some((option) => option.value === choice),
  ));

  return (
    <div className="grid gap-1">
      {options.map((option) => (
        <label key={option.value} className="flex min-w-0 cursor-pointer items-start gap-2 rounded-md px-1.5 py-1 hover:bg-accent/60 has-checked:bg-accent">
          <input
            name={name}
            type={multiple ? "checkbox" : "radio"}
            className="mt-0.5 shrink-0 accent-primary"
            checked={(multiple ? checked : selected).includes(option.value)}
            onChange={(event) => {
              if (multiple) {
                const choices = event.currentTarget.checked
                  ? [...checked, option.value]
                  : checked.filter((choice) => choice !== option.value);
                setChecked(choices);
                onChange([...new Set([...choices, ... (custom.trim() ? [custom.trim()] : [])])]);
              } else {
                setCustom("");
                onChange(option.value);
              }
            }}
          />
          <span className="min-w-0 break-words">
            {option.label}
            {option.description ? <span className="block text-muted-foreground">{option.description}</span> : null}
          </span>
        </label>
      ))}
      {!multiple && !field.required && selected.length > 0 ? (
        <Button type="button" size="xs" variant="ghost" className="w-fit" onClick={() => {
          setCustom("");
          onChange(undefined);
        }}>
          {t("chat.questionNoChoice")}
        </Button>
      ) : null}
      {field.custom ? (
        <Input
          aria-label={t("chat.questionCustom")}
          placeholder={t("chat.questionCustom")}
          className="h-7 rounded-md text-xs"
          value={custom}
          onChange={(event) => {
            const next = event.currentTarget.value;
            setCustom(next);
            if (multiple) {
              onChange([...new Set(next.trim() ? [...checked, next.trim()] : checked)]);
            } else {
              onChange(next.trim() || undefined);
            }
          }}
        />
      ) : null}
    </div>
  );
}
