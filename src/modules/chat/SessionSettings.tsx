import { EFFORT_LEVELS, type ClaudeOptions, type Effort, native } from "@/lib/native";
import { useT } from "@/modules/i18n";
import { useEffect, useState } from "react";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

/** The value that stands for "whatever your own claude configuration says". */
const UNSET = "unset";

type Props = {
  sessionId: string;
  /** The model the CLI says it is running, which is what the reader sees when one is known. */
  reported: string | undefined;
  disabled: boolean;
};

/**
 * Which model and how much thinking, for one claude session.
 *
 * Two different mechanisms behind one control, because the CLI offers two: a model switch is a
 * control request the running process answers in place, while effort only exists as a start-up
 * flag, so changing it restarts the process (`--resume` keeps the conversation). The pane says so
 * rather than pretending both are the same.
 *
 * The model is a text field, not a list: this machine's claude is pointed at a proxy whose names
 * (`deepseek-v4.1-flash`, `gpt-6.2-sol`) are not the CLI's own aliases, and a fixed list would
 * offer names that do not exist here.
 */
export function SessionSettings({ sessionId, reported, disabled }: Props) {
  const t = useT();
  const [options, setOptions] = useState<ClaudeOptions>({
    model: null,
    effort: null,
  });
  const [model, setModel] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void native
      .claudeOptions(sessionId)
      .then((loaded) => {
        if (cancelled) return;
        setOptions(loaded);
        setModel(loaded.model ?? "");
      })
      .catch(() => {
        // No process and no choice yet: the fields start empty, which is the truth.
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId]);

  // What the CLI reports is the truth about what is running, so it wins over the saved choice.
  const shownModel = reported ?? options.model ?? "";

  return (
    <div className="flex min-w-0 flex-1 items-center gap-1.5 text-[10px]">
      <span className="shrink-0 text-muted-foreground">{t("chat.model")}</span>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          const wanted = model.trim();
          if (wanted === "" || wanted === shownModel) return;
          setError(null);
          void native.claudeSetModel(sessionId, wanted).catch((failure: unknown) => {
            setError(String(failure));
          });
        }}
      >
        <input
          value={model}
          disabled={disabled}
          placeholder={shownModel || t("chat.modelPlaceholder")}
          aria-label={t("chat.model")}
          onChange={(event) => setModel(event.target.value)}
          onBlur={(event) => {
            const wanted = event.target.value.trim();
            if (wanted === "" || wanted === shownModel) return;
            setError(null);
            void native.claudeSetModel(sessionId, wanted).catch((failure: unknown) => {
              setError(String(failure));
            });
          }}
          className="h-5 w-36 rounded border border-border/60 bg-card px-1.5 font-mono outline-none focus:border-ring disabled:opacity-50"
        />
      </form>
      <span className="shrink-0 text-muted-foreground">{t("chat.effort")}</span>
      <Select
        value={options.effort ?? UNSET}
        disabled={disabled}
        onValueChange={(value) => {
          setError(null);
          const effort = value === UNSET ? null : (value as Effort);
          void native
            .claudeSetEffort(sessionId, effort ?? "")
            .then(() => setOptions((current) => ({ ...current, effort })))
            .catch((failure: unknown) => setError(String(failure)));
        }}
      >
        <SelectTrigger
          className="h-5 w-24 text-[10px]"
          aria-label={t("chat.effort")}
          title={t("chat.effortHint")}
        >
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={UNSET} className="text-xs">
            {t("chat.effortDefault")}
          </SelectItem>
          {EFFORT_LEVELS.map((level) => (
            <SelectItem key={level} value={level} className="text-xs">
              {level}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {error === null ? null : (
        <span className="max-w-40 truncate text-destructive" title={error}>
          {error}
        </span>
      )}
    </div>
  );
}
