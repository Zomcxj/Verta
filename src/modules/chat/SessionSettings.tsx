import {
  type ClaudeOptions,
  type ClaudeSettings,
  EFFORT_LEVELS,
  type OpencodeModel,
  type OpencodeSessionModel,
  native,
} from "@/lib/native";
import { useT } from "@/modules/i18n";
import { useEffect, useState } from "react";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

type Props = {
  /** Which protocol the two controls speak: the two agents spell both differently. */
  tool: "claude" | "opencode";
  sessionId: string;
  /** The directory an opencode session lives in; its model catalogue is per directory. */
  cwd?: string;
  /** The model the CLI says it is running, which wins over anything saved. */
  reported: string | undefined;
  /**
   * Whether a turn is in flight.
   *
   * Not a reason to disable the controls: both agents accept a change mid-turn, they just mean
   * different things by it. opencode applies it from the next model call; claude switches model in
   * place but has to restart its process to change effort, which ends the turn it was running.
   */
  running: boolean;
};

/** How a model is named in the opencode list: the provider, then the model. */
function modelLabel(provider: string, model: string): string {
  return `${provider} / ${model}`;
}

/**
 * Which model and how much thinking, for one session.
 *
 * Two agents, two protocols, one pair of controls. opencode answers both from its service and
 * takes the change in place (`/api/session/{id}/model`); claude switches model through a
 * `set_model` control request but has no such channel for effort, so that one restarts its process
 * (`--resume` keeps the conversation).
 *
 * Both start on the reader's own configuration rather than on an empty "follow the settings"
 * option: claude's is read from its settings file, opencode's is what the session already says it
 * is using. A value that is on screen is a value that is true.
 */
export function SessionSettings({ tool, sessionId, cwd, reported, running }: Props) {
  const t = useT();
  return tool === "claude" ? (
    <ClaudeSettingsControls
      sessionId={sessionId}
      reported={reported}
      running={running}
      t={t}
    />
  ) : (
    <OpencodeSettingsControls sessionId={sessionId} cwd={cwd} t={t} />
  );
}

type Labels = ReturnType<typeof useT>;

/** claude: the models the reader's picker names, and the CLI's own effort levels. */
function ClaudeSettingsControls({
  sessionId,
  reported,
  running,
  t,
}: {
  sessionId: string;
  reported: string | undefined;
  running: boolean;
  t: Labels;
}) {
  const [settings, setSettings] = useState<ClaudeSettings | null>(null);
  const [chosen, setChosen] = useState<ClaudeOptions>({ model: null, effort: null });
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void Promise.all([
      native.claudeSettings(),
      native.claudeOptions(sessionId),
    ])
      .then(([own, session]) => {
        if (cancelled) return;
        setSettings(own);
        setChosen(session);
      })
      .catch(() => {
        // No settings file and no process: the CLI's own levels are still worth offering.
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId]);

  // What the CLI reports is the truth about what is running; the saved choice fills the gap.
  const model = reported ?? chosen.model ?? settings?.model ?? "";
  const effort = chosen.effort ?? settings?.effort ?? "";
  const models = settings?.models ?? [];
  const efforts = settings?.efforts ?? [...EFFORT_LEVELS];

  return (
    <>
      <Select
        value={model}
        disabled={models.length === 0}
        onValueChange={(next) => {
          setError(null);
          setChosen((current) => ({ ...current, model: next }));
          void native
            .claudeSetModel(sessionId, next)
            .catch((failure: unknown) => setError(String(failure)));
        }}
      >
        <SelectTrigger
          className="h-6 max-w-44 gap-1 rounded-md border-0 bg-transparent px-1 font-mono text-[11px] text-muted-foreground hover:bg-accent/60"
          aria-label={t("chat.model")}
        >
          <SelectValue placeholder={model || t("chat.model")} />
        </SelectTrigger>
        <SelectContent side="top" align="start">
          {(models.includes(model) || model === "" ? models : [model, ...models]).map(
            (name) => (
              <SelectItem key={name} value={name} className="font-mono text-xs">
                {name}
              </SelectItem>
            ),
          )}
        </SelectContent>
      </Select>
      <Select
        value={effort}
        disabled={effort === ""}
        onValueChange={(next) => {
          setError(null);
          setChosen((current) => ({ ...current, effort: next }));
          void native
            .claudeSetEffort(sessionId, next)
            .catch((failure: unknown) => setError(String(failure)));
        }}
      >
        <SelectTrigger
          className="h-6 w-20 gap-1 rounded-md border-0 bg-transparent px-1 text-[11px] text-muted-foreground capitalize hover:bg-accent/60"
          aria-label={t("chat.effort")}
          title={running ? t("chat.effortRestarts") : t("chat.effortHint")}
        >
          <SelectValue />
        </SelectTrigger>
        <SelectContent side="top" align="start">
          {efforts.map((level) => (
            <SelectItem key={level} value={level} className="text-xs capitalize">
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
    </>
  );
}

/** opencode: both controls come from the service, and both are changed through it. */
function OpencodeSettingsControls({
  sessionId,
  cwd,
  t,
}: {
  sessionId: string;
  cwd?: string;
  t: Labels;
}) {
  const [current, setCurrent] = useState<OpencodeSessionModel | null>(null);
  const [models, setModels] = useState<OpencodeModel[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      // The directory decides which models exist, and a chat tab does not always carry one: the
      // session itself knows it, so ask the service rather than guessing.
      const directory = cwd ?? (await native.chatDirectory(sessionId));
      if (cancelled) return;
      const [session, catalogue] = await Promise.all([
        native.chatModel(sessionId, directory),
        native.chatModels(directory),
      ]);
      if (cancelled) return;
      setCurrent(session);
      setModels(catalogue);
    })().catch(() => {
      // No service is a state the composer already explains; the controls stay empty.
    });
    return () => {
      cancelled = true;
    };
  }, [cwd, sessionId]);

  const provider = current?.providerID ?? "";
  const model = current?.model ?? "";
  const variant = current?.variant ?? "";
  // The variants belong to the model, so they come from the catalogue entry for it.
  const variants =
    models.find((item) => item.id === model && item.providerID === provider)?.variants ??
    current?.variants ??
    [];

  const apply = (next: {
    provider?: string;
    model?: string;
    variant?: string;
  }) => {
    const wanted = {
      provider: next.provider ?? provider,
      model: next.model ?? model,
      variant: next.variant ?? variant,
    };
    if (wanted.provider === "" || wanted.model === "") return;
    setError(null);
    setCurrent((seen) =>
      seen === null
        ? seen
        : {
            ...seen,
            providerID: wanted.provider,
            model: wanted.model,
            variant: wanted.variant,
            variants: next.model === undefined ? seen.variants : [],
          },
    );
    void native
      .chatSetModel(
        sessionId,
        wanted.provider,
        wanted.model,
        wanted.variant === "" ? null : wanted.variant,
      )
      .catch((failure: unknown) => setError(String(failure)));
  };

  return (
    <>
      <Select
        value={model === "" ? "" : modelLabel(provider, model)}
        disabled={models.length === 0}
        onValueChange={(next) => {
          const picked = models.find(
            (item) => modelLabel(item.providerID, item.id) === next,
          );
          if (picked === undefined) return;
          // A model with variants starts on its first one; the old variant may not exist on it.
          apply({
            provider: picked.providerID,
            model: picked.id,
            variant: picked.variants[0] ?? "",
          });
        }}
      >
        <SelectTrigger
          className="h-6 max-w-56 gap-1 rounded-md border-0 bg-transparent px-1 font-mono text-[11px] text-muted-foreground hover:bg-accent/60"
          aria-label={t("chat.model")}
        >
          <SelectValue placeholder={t("chat.model")} />
        </SelectTrigger>
        <SelectContent side="top" align="start">
          {models.map((item) => (
            <SelectItem
              key={`${item.providerID}/${item.id}`}
              value={modelLabel(item.providerID, item.id)}
              className="font-mono text-xs"
            >
              {modelLabel(item.providerID, item.id)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Select
        value={variant}
        disabled={variants.length === 0}
        onValueChange={(next) => apply({ variant: next })}
      >
        <SelectTrigger
          className="h-6 w-20 gap-1 rounded-md border-0 bg-transparent px-1 text-[11px] text-muted-foreground capitalize hover:bg-accent/60"
          aria-label={t("chat.effort")}
        >
          <SelectValue placeholder={t("chat.effort")} />
        </SelectTrigger>
        <SelectContent side="top" align="start">
          {variants.map((level) => (
            <SelectItem key={level} value={level} className="text-xs capitalize">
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
    </>
  );
}
