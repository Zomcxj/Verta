import {
  type ClaudeOptions,
  type ClaudeSettings,
  type ContextUsage,
  type ConversationPage,
  EFFORT_LEVELS,
  type OpencodeModel,
  type OpencodeSessionModel,
  type PiState,
  native,
} from "@/lib/native";
import { useT } from "@/modules/i18n";
import { useEffect, useState } from "react";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { contextLabel } from "./lib/context";
import { readContextUsage, writeContextUsage } from "./lib/settingsCache";

const PI_EFFORT_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;

type Props = {
  /** Which backend supplies and updates the session settings. */
  tool: "claude" | "opencode" | "pi";
  sessionId: string;
  /** The directory an opencode session lives in; its model catalogue is per directory. */
  cwd?: string;
  /** The model the CLI says it is running, which wins over anything saved. */
  reported: string | undefined;
  piSettings?: ConversationPage["piSettings"];
  /** Reconnect Pi RPC when a hidden terminal view returns to the transcript. */
  visible: boolean;
  /**
   * Whether a turn is in flight.
   *
   * Not a reason to disable the controls: both agents accept a change mid-turn, they just mean
   * different things by it. opencode applies it from the next model call; claude switches model in
   * place but has to restart its process to change effort, which ends the turn it was running.
   */
  running: boolean;
};

function modelLabel(provider: string, model: string): string {
  return `${provider} / ${model}`;
}

function ModelPicker({ model, provider, models, disabled, onPick, label }: {
  model: string;
  provider: string;
  models: { providerID: string; id: string }[];
  disabled?: boolean;
  onPick: (provider: string, model: string) => void;
  label: string;
}) {
  const groups = new Map<string, string[]>();
  for (const item of models) {
    const list = groups.get(item.providerID);
    if (list === undefined) groups.set(item.providerID, [item.id]);
    else list.push(item.id);
  }
  const selected = model ? modelLabel(provider, model) : "";
  return (
    <Select
      value={selected}
      disabled={disabled || models.length === 0}
      onValueChange={(next) => {
        const picked = models.find((item) => modelLabel(item.providerID, item.id) === next);
        if (picked) onPick(picked.providerID, picked.id);
      }}
    >
      <SelectTrigger
        className="h-6 max-w-56 gap-1 rounded-md border-0 bg-transparent px-1 font-mono text-[12px] text-muted-foreground hover:bg-accent/60"
        aria-label={label}
        title={selected || undefined}
      >
        <SelectValue placeholder={label}>{model || undefined}</SelectValue>
      </SelectTrigger>
      <SelectContent
        position="popper"
        side="top"
        align="start"
        className="[&>[data-radix-select-viewport]]:h-auto"
        style={{ maxHeight: "min(22.5rem, var(--radix-select-content-available-height))" }}
      >
        {[...groups].map(([name, list]) => (
          <SelectGroup key={name}>
            <SelectLabel className="px-2 pt-1 pb-0.5 text-[10px] font-normal text-muted-foreground">
              {name}
            </SelectLabel>
            {list.map((id) => (
              <SelectItem key={id} value={modelLabel(name, id)} className="font-mono text-xs">
                {id}
              </SelectItem>
            ))}
          </SelectGroup>
        ))}
      </SelectContent>
    </Select>
  );
}

const effortTriggerClass = "h-6 w-20 gap-1 rounded-md border-0 bg-transparent px-1 font-mono text-[12px] text-muted-foreground hover:bg-accent/60";

function EffortPicker({ value, levels, disabled, hint, onPick }: {
  value: string;
  levels: readonly string[];
  disabled?: boolean;
  hint?: string;
  onPick: (level: string) => void;
}) {
  const t = useT();
  return (
    <Select value={value} disabled={disabled || levels.length === 0} onValueChange={onPick}>
      <SelectTrigger className={effortTriggerClass} aria-label={t("chat.effort")} title={hint}>
        <SelectValue placeholder={t("chat.effort")}>{value ? value.toLowerCase() : undefined}</SelectValue>
      </SelectTrigger>
      <SelectContent side="top" align="start">
        {levels.map((level) => (
          <SelectItem key={level} value={level} className="text-xs">
            {level.toLowerCase()}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** Shared controls fed by each agent's own protocol. */
export function SessionSettings({ tool, sessionId, cwd, reported, running, piSettings, visible }: Props) {
  const t = useT();
  return tool === "claude" ? (
    <ClaudeSettingsControls
      sessionId={sessionId}
      reported={reported}
      running={running}
      t={t}
    />
  ) : tool === "pi" ? (
    <PiSettings sessionId={sessionId} cwd={cwd} saved={piSettings} visible={visible} t={t} />
  ) : (
    <OpencodeSettingsControls
      sessionId={sessionId}
      cwd={cwd}
      running={running}
      t={t}
    />
  );
}

function piUsage(state: PiState | null): ContextUsage | null {
  const tokens = state?.contextUsage?.tokens;
  if (tokens == null) return null;
  return { used: tokens, window: state?.contextUsage?.contextWindow ?? null, model: state?.model?.id ?? null };
}

function PiSettings({ sessionId, cwd, saved, visible, t }: { sessionId: string; cwd?: string; saved?: ConversationPage["piSettings"]; visible: boolean; t: Labels }) {
  const [state, setState] = useState<PiState | null>(null);
  const [usage, setUsage] = useState<ContextUsage | null>(() => readContextUsage("pi", sessionId));
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    if (!cwd || !visible) return;
    let cancelled = false;
    const accept = (next: PiState) => {
      if (cancelled) return;
      setState(next);
      const fresh = piUsage(next);
      if (fresh !== null) {
        writeContextUsage("pi", sessionId, fresh);
        setUsage(fresh);
      }
    };
    void native.piState(sessionId, cwd).then(accept).catch((failure: unknown) => {
      if (!cancelled) setError(String(failure));
    });
    return () => { cancelled = true; };
  }, [cwd, sessionId, visible]);
  const modelId = state?.model?.id ?? saved?.model ?? "";
  const provider = state?.model?.provider ?? saved?.provider ?? "";
  // The saved choice is enough to make the picker usable while RPC is still starting.
  const models = state?.models.map(({ provider, id }) => ({ providerID: provider, id })) ??
    (modelId ? [{ providerID: provider || "pi", id: modelId }] : []);
  const hasSaved = Boolean(saved?.model || saved?.thinkingLevel);
  const loading = Boolean(cwd) && !hasSaved && state === null && error === null;
  const update = async (change: () => Promise<void>) => {
    if (!cwd || saving) return;
    setSaving(true);
    setError(null);
    try {
      await change();
      acceptState(await native.piState(sessionId, cwd));
    } catch (failure) {
      setError(String(failure));
    } finally {
      setSaving(false);
    }
  };
  function acceptState(next: PiState) {
    setState(next);
    const fresh = piUsage(next);
    if (fresh !== null) {
      writeContextUsage("pi", sessionId, fresh);
      setUsage(fresh);
    }
  }
  return (
    <>
      <ModelPicker
        model={modelId}
        provider={provider}
        models={models}
        disabled={saving}
        label={t("chat.model")}
        onPick={(provider, id) => void update(() => native.piSetModel(sessionId, provider, id))}
      />
      <EffortPicker
        value={state?.thinkingLevel ?? saved?.thinkingLevel ?? ""}
        levels={PI_EFFORT_LEVELS}
        disabled={saving}
        onPick={(level) => void update(() => native.piSetThinking(sessionId, level))}
      />
      {usage !== null ? <ContextUsageLabel usage={usage} /> : null}
      {loading ? <span role="status" className="text-muted-foreground">{t("chat.piLoading")}</span> : null}
      {error === null ? null : <span role="alert" className="max-w-full break-words text-destructive">{error}</span>}
    </>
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
    let attempts = 0;
    let timer: number | null = null;
    const load = () => {
      attempts += 1;
      void Promise.all([native.claudeSettings(), native.claudeOptions(sessionId)])
        .then(([own, session]) => {
          if (cancelled) return;
          setSettings(own);
          setChosen(session);
        })
        .catch(() => {
          // A cold start can find the CLI's files still being written; ask again a few times.
          if (cancelled || attempts >= 5) return;
          timer = window.setTimeout(load, attempts * 1200);
        });
    };
    load();
    return () => {
      cancelled = true;
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [sessionId]);

  // What the CLI reports is the truth about what is running; the saved choice fills the gap.
  const model = reported ?? chosen.model ?? settings?.model ?? "";
  const effort = chosen.effort ?? settings?.effort ?? "";
  const models = settings?.models ?? [];
  const modelIds = models.includes(model) || model === "" ? models : [model, ...models];
  const efforts = settings?.efforts ?? [...EFFORT_LEVELS];

  return (
    <>
      <ModelPicker
        model={model}
        provider="Claude Code"
        models={modelIds.map((id) => ({ providerID: "Claude Code", id }))}
        label={t("chat.model")}
        onPick={(_provider, next) => {
          setError(null);
          setChosen((current) => ({ ...current, model: next }));
          void native
            .claudeSetModel(sessionId, next)
            .catch((failure: unknown) => setError(String(failure)));
        }}
      />
      <EffortPicker
        value={effort}
        levels={efforts}
        hint={running ? t("chat.effortRestarts") : t("chat.effortHint")}
        onPick={(next) => {
          setError(null);
          setChosen((current) => ({ ...current, effort: next }));
          void native
            .claudeSetEffort(sessionId, next)
            .catch((failure: unknown) => setError(String(failure)));
        }}
      />
      <ContextUsageChip sessionId={sessionId} tool="claude" running={running} />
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
  running,
  t,
}: {
  sessionId: string;
  cwd?: string;
  running: boolean;
  t: Labels;
}) {
  const [current, setCurrent] = useState<OpencodeSessionModel | null>(null);
  const [models, setModels] = useState<OpencodeModel[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    let attempts = 0;
    let timer: number | null = null;
    const load = () => {
      attempts += 1;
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
        // The service is not up yet on a cold start; ask again instead of leaving the row empty.
        if (cancelled || attempts >= 5) return;
        timer = window.setTimeout(load, attempts * 1200);
      });
    };
    load();
    return () => {
      cancelled = true;
      if (timer !== null) window.clearTimeout(timer);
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
      <ModelPicker
        model={model}
        provider={provider}
        models={models}
        label={t("chat.model")}
        onPick={(providerID, id) => {
          const picked = models.find(
            (item) => item.providerID === providerID && item.id === id,
          );
          if (picked === undefined) return;
          // A model with variants starts on its first one; the old variant may not exist on it.
          apply({
            provider: picked.providerID,
            model: picked.id,
            variant: picked.variants[0] ?? "",
          });
        }}
      />
      <EffortPicker
        value={variant}
        levels={variants}
        onPick={(next) => apply({ variant: next })}
      />
      <ContextUsageChip sessionId={sessionId} tool="opencode" running={running} />
      {error === null ? null : (
        <span className="max-w-40 truncate text-destructive" title={error}>
          {error}
        </span>
      )}
    </>
  );
}

/**
 * How full the model's window is, read from the service.
 *
 * The number moves with every message, so it is read when the pane opens, when a turn ends and on
 * a slow timer in between - a turn can last minutes, and a reading that only updates at its end
 * would be stale exactly while it is most interesting. A service that cannot answer (stopped, or a
 * session it no longer knows) leaves the chip out rather than showing a made-up number.
 */
function ContextUsageChip({
  sessionId,
  tool,
  running,
}: {
  sessionId: string;
  tool: "opencode" | "claude";
  running: boolean;
}) {
  const [usage, setUsage] = useState<ContextUsage | null>(() => readContextUsage(tool, sessionId));

  useEffect(() => {
    let cancelled = false;
    const read = () => {
      void native
        .chatContext(sessionId, tool)
        .then((value) => {
          if (cancelled || value === null) return;
          writeContextUsage(tool, sessionId, value);
          setUsage(value);
        })
        .catch(() => {
          // No service, no reading: the chip simply is not there.
        });
    };
    read();
    // A running turn moves the number; a resting one does not, so the slow timer is enough then.
    const timer = window.setInterval(read, running ? 10_000 : 30_000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [sessionId, tool, running]);

  return usage === null ? null : <ContextUsageLabel usage={usage} />;
}

function ContextUsageLabel({ usage }: { usage: ContextUsage }) {
  const t = useT();
  const label = contextLabel(usage);
  return (
    <span
      data-chat-context={label}
      title={t("chat.contextHint")}
      className="shrink-0 font-mono text-[12px] text-muted-foreground"
    >
      {label}
    </span>
  );
}
