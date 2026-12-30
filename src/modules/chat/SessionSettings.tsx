import {
  type ClaudeOptions,
  type ClaudeSettings,
  type ContextUsage,
  type ConversationPage,
  EFFORT_LEVELS,
  type OpencodeAgent,
  type OpencodeModel,
  type OpencodeSessionModel,
  type PiState,
  type CodexState,
  type DshModel,
  type DshState,
  type ZcodeState,
  native,
} from "@/lib/native";
import { cn } from "@/lib/utils";
import { useT, type MessageKey } from "@/modules/i18n";
import { usePreferencesStore } from "@/modules/settings/preferences";
import { useEffect, useRef, useState } from "react";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { contextLabel, contextPercent } from "./lib/context";
import { createContextUsageEpoch, readContextUsage, writeContextUsage } from "./lib/settingsCache";
import type { ChatTool } from "./lib/tools";

/**
 * The levels the effort bar offers.
 *
 * Asked for as "不要off low 就四档": the ladder pi accepts is longer (off, minimal, low, medium,
 * high, xhigh, max), and four stops is what the reader wants to move between. A session that is
 * already sitting on one of the dropped levels keeps it as a stop of its own - the bar has to show
 * the truth about the session it belongs to, and a level that cannot be shown reads as the wrong one.
 */
const PI_EFFORT_LEVELS = ["medium", "high", "xhigh", "max"] as const;

type Props = {
  /** Which backend supplies and updates the session settings. */
  tool: ChatTool;
  sessionId: string;
  /** The directory an opencode session lives in; its model catalogue is per directory. */
  cwd?: string;
  /** The model the CLI says it is running, which wins over anything saved. */
  reported: string | undefined;
  piSettings?: ConversationPage["piSettings"];
  /** A completed recall closed Pi RPC; re-read only after its transcript rewrite finishes. */
  piStateVersion?: number;
  codexStateVersion?: number;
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
  /**
   * Tell the app that the terminal behind this pane is now out of date.
   *
   * claude reads its permission mode once, when a process comes up, and the terminal is a second
   * process on the same session: a mode switched here leaves that one running in the old mode until
   * it is started again.
   */
  onTerminalStale?: () => void;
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
  // The dropdown is portalled out of the pane, so it does not inherit the terminal font the
  // transcript is drawn in; it has to be handed the same family and size or the list looks like a
  // different app from the box it opens from. The preference is read directly rather than through
  // the resolved theme font, so a test does not need a ThemeProvider to render the picker.
  const fontFamily = usePreferencesStore((state) => state.terminalFontFamily);
  const fontSize = usePreferencesStore((state) => state.terminalFontSize);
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
        style={{
          maxHeight: "min(22.5rem, var(--radix-select-content-available-height))",
          fontFamily,
          fontSize,
        }}
      >
        {[...groups].map(([name, list]) => (
          <SelectGroup key={name}>
            <SelectLabel className="px-2 pt-1 pb-0.5 text-[10px] font-normal text-muted-foreground">
              {name}
            </SelectLabel>
            {list.map((id) => (
              <SelectItem key={id} value={modelLabel(name, id)} className="text-[12px]">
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

/**
 * One tint per level, cool to hot.
 *
 * Asked for as "不同等级色彩不同": the level is an axis, so its position has to be readable from
 * the bar itself. The palette runs from grey (off) through blue and green to amber and salmon, and
 * the top level is not in it - that one is drawn as a shifting gradient.
 */
const EFFORT_TINTS = [
  "#6B7280",
  "#4D9ABF",
  "#38BDF8",
  "#34D399",
  "#F1BE58",
  "#F0916A",
  "#F0637A",
] as const;

function effortTint(index: number): string {
  return EFFORT_TINTS[Math.min(Math.max(index, 0), EFFORT_TINTS.length - 1)] ?? "#6B7280";
}

/**
 * The effort level: a word until it is opened, then a bar to drag.
 *
 * Asked for as "effort改成点击后有一个拖动条 不要常驻减少渲染": the axis is worth showing while it is
 * being set, and worth nothing the rest of the time - a bar in the control strip redraws its fill on
 * every re-render of a pane that re-renders on every streamed token. So the trigger is the level
 * itself, and the track is mounted only while the panel is open.
 *
 * Nothing is sent until the pointer is released: claude restarts its process to change effort,
 * which ends the turn it was running, so a drag across five levels must not fire five of those.
 */
function EffortPicker({ value, levels, disabled, hint, onPick }: {
  value: string;
  levels: readonly string[];
  disabled?: boolean;
  hint?: string;
  onPick: (level: string) => void;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [dragging, setDragging] = useState<number | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const trackRef = useRef<HTMLDivElement | null>(null);
  // A level the list does not offer still has to be visible: it is where the session actually is.
  const stops = value !== "" && !levels.includes(value) ? [value, ...levels] : levels;
  const last = Math.max(0, stops.length - 1);
  const committed = Math.max(0, stops.indexOf(value));
  const shown = dragging ?? committed;
  const atTop = last > 0 && shown === last;
  const fill = stops.length === 0 ? 0 : ((shown + 1) / stops.length) * 100;

  // The panel is not a modal: a press anywhere else, or Escape, puts it away.
  useEffect(() => {
    if (!open) return;
    const onDown = (event: PointerEvent) => {
      if (rootRef.current?.contains(event.target as Node)) return;
      setOpen(false);
      setDragging(null);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      setDragging(null);
    };
    document.addEventListener("pointerdown", onDown, true);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown, true);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  /** Which level the pointer is over, as an index. */
  const levelAt = (clientX: number): number => {
    const rect = trackRef.current?.getBoundingClientRect();
    if (rect === undefined || rect.width === 0 || stops.length < 2) return 0;
    const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    return Math.round(ratio * last);
  };

  const pick = (index: number) => {
    const next = stops[index];
    setOpen(false);
    setDragging(null);
    if (next !== undefined && next !== value) onPick(next);
  };

  return (
    <div ref={rootRef} className="relative flex h-6 shrink-0 items-center">
      <button
        type="button"
        disabled={disabled || stops.length === 0}
        aria-label={t("chat.effort")}
        aria-expanded={open}
        title={hint ?? t("chat.effort")}
        onClick={() => {
          setDragging(null);
          setOpen((current) => !current);
        }}
        // Centred, and as wide as "medium" whatever it currently says: the strip is a row of
        // controls beside a model name that must not shift every time the level changes
        // ("effort居中显示 以medium宽度占位").
        className="inline-flex h-6 w-14 shrink-0 items-center justify-center rounded-md border-0 bg-transparent px-1 text-center font-mono text-[12px] text-muted-foreground hover:bg-accent/60 disabled:cursor-not-allowed disabled:opacity-50"
      >
        {stops[shown]?.toLowerCase() ?? t("chat.effort")}
      </button>
      {open ? (
        <div className="absolute bottom-full left-0 z-30 mb-1 rounded-md border border-border bg-popover p-2 shadow-lg">
          <div
            ref={trackRef}
            role="slider"
            tabIndex={0}
            aria-label={t("chat.effort")}
            aria-valuemin={0}
            aria-valuemax={last}
            aria-valuenow={shown}
            aria-valuetext={stops[shown]?.toLowerCase()}
            onPointerDown={(event) => {
              event.preventDefault();
              event.currentTarget.focus();
              event.currentTarget.setPointerCapture(event.pointerId);
              setDragging(levelAt(event.clientX));
            }}
            onPointerMove={(event) => {
              if (dragging === null) return;
              setDragging(levelAt(event.clientX));
            }}
            onPointerUp={(event) => {
              if (dragging === null) return;
              pick(levelAt(event.clientX));
            }}
            onPointerCancel={() => setDragging(null)}
            onKeyDown={(event) => {
              if (event.key === "ArrowLeft" || event.key === "ArrowDown") {
                event.preventDefault();
                pick(Math.max(0, committed - 1));
              } else if (event.key === "ArrowRight" || event.key === "ArrowUp") {
                event.preventDefault();
                pick(Math.min(last, committed + 1));
              } else if (event.key === "Home") {
                event.preventDefault();
                pick(0);
              } else if (event.key === "End") {
                event.preventDefault();
                pick(last);
              }
            }}
            className="relative h-5 w-48 cursor-pointer touch-none rounded-full outline-none focus-visible:ring-2 focus-visible:ring-primary/40"
          >
            <span className="absolute inset-x-0 top-1/2 h-1.5 -translate-y-1/2 rounded-full bg-foreground/10" />
            <span
              className={cn(
                "absolute top-1/2 left-0 h-1.5 -translate-y-1/2 rounded-full transition-[width,background-color] duration-150",
                atTop && "verta-effort-max",
              )}
              style={{
                width: `${fill}%`,
                backgroundColor: atTop ? undefined : effortTint(shown),
              }}
            />
            <span
              className="absolute top-1/2 size-2 -translate-x-1/2 -translate-y-1/2 rounded-full ring-2 ring-background transition-[left,background-color,box-shadow] duration-150"
              style={{
                left: `${fill}%`,
                backgroundColor: effortTint(shown),
                boxShadow: atTop ? "0 0 6px rgba(240,145,106,0.85)" : undefined,
              }}
            />
          </div>
          <div className="mt-1 flex justify-between font-mono text-[10px] text-muted-foreground">
            <span>{stops[0]?.toLowerCase()}</span>
            <span>{stops[last]?.toLowerCase()}</span>
          </div>
        </div>
      ) : null}
    </div>
  );
}

/**
 * claude's own permission modes.
 *
 * The CLI takes these in place, so this is a switch and not a restart: "plan" reads and proposes,
 * "bypassPermissions" stops asking. `auto` is offered because the CLI has it, and it is the only
 * one whose availability depends on the model - the CLI refuses it rather than this pane hiding it.
 */
function PermissionPicker({ value, disabled, onPick }: {
  value: string;
  disabled?: boolean;
  onPick: (mode: string) => void;
}) {
  const t = useT();
  const modes = ["default", "plan", "acceptEdits", "auto", "dontAsk", "bypassPermissions"] as const;
  const label = (mode: string) => t(`chat.permission.${mode}` as MessageKey);
  return (
    <Select value={value} disabled={disabled} onValueChange={onPick}>
      <SelectTrigger
        className={effortTriggerClass}
        aria-label={t("chat.permission")}
        title={t("chat.permissionHint")}
      >
        <SelectValue placeholder={t("chat.permission")}>{label(value)}</SelectValue>
      </SelectTrigger>
      <SelectContent side="top" align="start">
        {modes.map((mode) => (
          <SelectItem key={mode} value={mode} className="text-xs">
            {label(mode)}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/**
 * The agent opencode runs the session as.
 *
 * Its "plan mode" is not a mode but an agent: `plan` is a read-only one that proposes, `build` is
 * the one that acts. Switching is the service's own call, and it takes effect from the next model
 * call, so nothing is restarted.
 */
function AgentPicker({ value, agents, disabled, onPick }: {
  value: string;
  agents: OpencodeAgent[];
  disabled?: boolean;
  onPick: (agent: string) => void;
}) {
  const t = useT();
  const current = agents.find((agent) => agent.id === value);
  return (
    <Select value={value} disabled={disabled || agents.length === 0} onValueChange={onPick}>
      <SelectTrigger
        className={effortTriggerClass}
        aria-label={t("chat.agent")}
        title={current?.description ?? undefined}
      >
        <SelectValue placeholder={t("chat.agent")}>{current?.name ?? value}</SelectValue>
      </SelectTrigger>
      <SelectContent side="top" align="start">
        {agents.map((agent) => (
          <SelectItem key={agent.id} value={agent.id} className="text-xs">
            {agent.name ?? agent.id}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** Shared controls fed by each agent's own protocol. */
export function SessionSettings({ tool, sessionId, cwd, reported, running, piSettings, piStateVersion = 0, codexStateVersion = 0, visible, onTerminalStale }: Props) {
  const t = useT();
  return tool === "claude" ? (
    <ClaudeSettingsControls
      sessionId={sessionId}
      reported={reported}
      running={running}
      visible={visible}
      onTerminalStale={onTerminalStale}
      t={t}
    />
  ) : tool === "pi" ? (
    <PiSettings sessionId={sessionId} cwd={cwd} saved={piSettings} visible={visible} refreshVersion={piStateVersion} t={t} />
  ) : tool === "codex" ? (
    <CodexSettings sessionId={sessionId} cwd={cwd} visible={visible} running={running} refreshVersion={codexStateVersion} t={t} />
  ) : tool === "opencode" ? (
    <OpencodeSettingsControls
      sessionId={sessionId}
      cwd={cwd}
      visible={visible}
      running={running}
      t={t}
    />
  ) : tool === "dsh" ? (
    <DshSettings sessionId={sessionId} visible={visible} running={running} t={t} />
  ) : tool === "zcode" ? (
    <ZcodeSettings sessionId={sessionId} visible={visible} running={running} t={t} />
  ) : null;
}

function piUsage(state: PiState | null): ContextUsage | null {
  const tokens = state?.contextUsage?.tokens;
  if (tokens == null) return null;
  return { used: tokens, window: state?.contextUsage?.contextWindow ?? null, model: state?.model?.id ?? null };
}

function PiSettings({ sessionId, cwd, saved, visible, refreshVersion, t }: { sessionId: string; cwd?: string; saved?: ConversationPage["piSettings"]; visible: boolean; refreshVersion: number; t: Labels }) {
  const [state, setState] = useState<PiState | null>(null);
  const [usage, setUsage] = useState<ContextUsage | null>(() => readContextUsage("pi", sessionId));
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  // biome-ignore lint/correctness/useExhaustiveDependencies: A successful recall must refresh RPC state even when the session identity is unchanged.
  useEffect(() => {
    if (!cwd || !visible) return;
    let cancelled = false;
    const accept = (next: PiState) => {
      if (cancelled) return;
      setState(next);
      setError(null);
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
  }, [cwd, sessionId, visible, refreshVersion]);
  const modelId = state?.model?.id ?? saved?.model ?? "";
  const provider = state?.model?.provider ?? saved?.provider ?? "";
  // The saved choice is enough to make the picker usable while RPC is still starting.
  const models = state?.models.map(({ provider, id }) => ({ providerID: provider, id })) ??
    (modelId ? [{ providerID: provider || "pi", id: modelId }] : []);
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
      {error === null ? null : <span role="alert" className="max-w-full break-words text-destructive">{error}</span>}
    </>
  );
}

type Labels = ReturnType<typeof useT>;

/**
 * dsh's settings.
 *
 * dsh has no model setter on its wire: the route is fixed for the lifetime of one runtime, and
 * changing it means restarting the runtime on the same session id (`dsh_set_route`), which is what
 * the Desktop app does too. The picker offers the built-in DeepSeek routes plus whatever the
 * user's Desktop profile declares; the effort bar follows the levels the chosen model declares,
 * and the permission preset is shown as the runtime last reported it.
 */
function DshSettings({ sessionId, visible, running, t }: { sessionId: string; visible: boolean; running: boolean; t: Labels }) {
  const [state, setState] = useState<DshState | null>(null);
  const [models, setModels] = useState<DshModel[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  // biome-ignore lint/correctness/useExhaustiveDependencies: A turn starting or ending moves what the runtime reports, so the read follows it.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    void native
      .dshState(sessionId)
      .then((next) => {
        if (cancelled) return;
        setState(next);
        setError(null);
      })
      .catch((failure: unknown) => {
        if (!cancelled) setError(String(failure));
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, visible, running]);
  // The catalogue is the same for every tab, so it is read once when the strip first shows.
  useEffect(() => {
    if (!visible || models.length > 0) return;
    let cancelled = false;
    void native
      .dshModels()
      .then((next) => {
        if (!cancelled) setModels(next);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [visible, models.length]);

  const provider = state?.provider ?? "";
  const model = state?.model ?? "";
  const picked = models.find((entry) => entry.provider === provider && entry.model === model);
  const efforts = picked?.efforts ?? [];
  const pickerModels = models.map((entry) => ({ providerID: entry.provider, id: entry.model }));
  if (model && !pickerModels.some((entry) => entry.providerID === provider && entry.id === model)) {
    pickerModels.unshift({ providerID: provider || "dsh", id: model });
  }

  const setRoute = async (nextProvider: string, nextModel: string, nextEffort: string | null) => {
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      setState(await native.dshSetRoute(sessionId, nextProvider, nextModel, nextEffort ?? undefined));
    } catch (failure) {
      setError(String(failure));
    } finally {
      setSaving(false);
    }
  };

  const usage = state?.contextUsage ?? null;
  return (
    <>
      <ModelPicker
        model={model}
        provider={provider}
        models={pickerModels}
        disabled={saving || pickerModels.length === 0}
        label={t("chat.model")}
        onPick={(nextProvider, nextModel) => {
          // The effort carries over only when the new model declares it: a level another model
          // offers is not a level this one has.
          const next = models.find((entry) => entry.provider === nextProvider && entry.model === nextModel);
          const effort = state?.effort && next?.efforts.includes(state.effort) ? state.effort : null;
          void setRoute(nextProvider, nextModel, effort);
        }}
      />
      <EffortPicker
        value={state?.effort ?? ""}
        levels={efforts}
        disabled={saving}
        hint={t("chat.effort")}
        onPick={(effort) => {
          if (provider !== "" && model !== "") void setRoute(provider, model, effort);
        }}
      />
      {state?.permission ? <span className="shrink-0 text-[11px] text-muted-foreground">{state.permission}</span> : null}
      {usage !== null ? <ContextUsageLabel usage={usage} /> : null}
      {error === null ? null : <span role="alert" className="max-w-full break-words text-destructive">{error}</span>}
    </>
  );
}

function ZcodeSettings({ sessionId, visible, running, t }: { sessionId: string; visible: boolean; running: boolean; t: Labels }) {
  const [state, setState] = useState<ZcodeState | null>(null);
  const [error, setError] = useState<string | null>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: A turn starting or ending moves what the runtime reports, so the read follows it.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    void native
      .zcodeState(sessionId)
      .then((next) => {
        if (cancelled) return;
        setState(next);
        setError(null);
      })
      .catch((failure: unknown) => {
        if (!cancelled) setError(String(failure));
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, visible, running]);
  const usage = state?.contextUsage ?? null;
  const percent = usage === null ? null : contextPercent(usage);
  return (
    <div className="flex min-w-0 items-center gap-1.5 text-[11px] text-muted-foreground">
      <span className="truncate" title={state?.provider ?? undefined}>
        {state?.model ?? t("chat.zcodeModelUnknown")}
      </span>
      {state?.effort ? <span className="shrink-0">{state.effort}</span> : null}
      {usage !== null && percent !== null ? (
        <span className="shrink-0">{contextLabel(usage)}</span>
      ) : null}
      {error === null ? null : <span role="alert" className="max-w-full break-words text-destructive">{error}</span>}
    </div>
  );
}

function CodexSettings({ sessionId, cwd, visible, running, refreshVersion, t }: { sessionId: string; cwd?: string; visible: boolean; running: boolean; refreshVersion: number; t: Labels }) {
  const [state, setState] = useState<CodexState | null>(null);
  const [usage, setUsage] = useState<ContextUsage | null>(() => readContextUsage("codex", sessionId));
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const usageEpoch = useRef(createContextUsageEpoch());
  const seenRefreshVersion = useRef(refreshVersion);
  const latestRefreshVersion = useRef(refreshVersion);
  latestRefreshVersion.current = refreshVersion;
  useEffect(() => {
    if (!cwd || !visible) return;
    let cancelled = false;
    let timer: number | undefined;
    if (refreshVersion !== seenRefreshVersion.current) {
      seenRefreshVersion.current = refreshVersion;
      usageEpoch.current.invalidate();
      writeContextUsage("codex", sessionId, null);
      setUsage(null);
    }
    const load = () => {
      const epoch = usageEpoch.current.capture();
      void native.codexState(sessionId, cwd).then((next) => {
        if (cancelled || refreshVersion !== latestRefreshVersion.current || !usageEpoch.current.isCurrent(epoch)) return;
        setState(next);
        setError(next.catalogueError);
        setUsage(next.contextUsage);
        writeContextUsage("codex", sessionId, next.contextUsage);
      }).catch((failure: unknown) => { if (!cancelled) setError(String(failure)); })
        .finally(() => { if (!cancelled && running) timer = window.setTimeout(load, 4_000); });
    };
    load();
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [cwd, running, sessionId, visible, refreshVersion]);
  const model = state?.model ?? "";
  const selected = state?.models.find((entry) => entry.model === model);
  const choices = (state?.models ?? []).filter((entry) => !entry.hidden);
  const models = choices.map((entry) => ({ providerID: "Codex", id: entry.model }));
  if (model && !models.some((entry) => entry.id === model)) models.unshift({ providerID: "Codex", id: model });
  const change = async (nextModel: string, nextEffort: string | null) => {
    setSaving(true);
    setError(null);
    try {
      await native.codexSetOptions(sessionId, nextModel, nextEffort);
      if (cwd) setState(await native.codexState(sessionId, cwd));
    } catch (failure) { setError(String(failure)); }
    finally { setSaving(false); }
  };
  return (
    <>
      <ModelPicker model={model} provider="Codex" models={models} disabled={saving} label={t("chat.model")}
        onPick={(_provider, next) => void change(next, choices.find((entry) => entry.model === next)?.defaultReasoningEffort ?? null)} />
      <EffortPicker value={state?.effort ?? ""} levels={selected?.supportedReasoningEfforts.map((entry) => entry.reasoningEffort) ?? []}
        disabled={saving} hint={t("chat.codexEffortHint")} onPick={(effort) => void change(model, effort)} />
      {usage ? <ContextUsageLabel usage={usage} /> : null}
      {error ? <span role="alert" className="max-w-full break-words text-destructive">{error}</span> : null}
    </>
  );
}

/** claude: the models the reader's picker names, and the CLI's own effort levels. */
function ClaudeSettingsControls({
  sessionId,
  reported,
  running,
  visible,
  onTerminalStale,
  t,
}: {
  sessionId: string;
  reported: string | undefined;
  running: boolean;
  visible: boolean;
  onTerminalStale?: () => void;
  t: Labels;
}) {
  const [settings, setSettings] = useState<ClaudeSettings | null>(null);
  const [chosen, setChosen] = useState<ClaudeOptions>({ model: null, effort: null, permission: null });
  /** The mode the running process reports; `null` when no process is up for the session. */
  const [live, setLive] = useState<string | null>(null);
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

  // The CLI answers a mode request on its own stream, not to this command, and it answers with
  // the mode it actually took: asking again every second or so is what keeps this picker honest.
  // A hidden pane asks nothing - the picker is not on screen, and the poll is one IPC per second
  // per tab.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    let timer: number | null = null;
    const ask = () => {
      void native
        .claudeState(sessionId)
        .then((state) => {
          if (!cancelled) setLive(state.permission ?? null);
        })
        .catch(() => undefined)
        .finally(() => {
          if (!cancelled) timer = window.setTimeout(ask, 1_500);
        });
    };
    ask();
    return () => {
      cancelled = true;
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [sessionId, visible]);

  // What the CLI reports is the truth about what is running; the saved choice fills the gap.
  const model = reported ?? chosen.model ?? settings?.model ?? "";
  const effort = chosen.effort ?? settings?.effort ?? "";
  const models = settings?.models ?? [];
  const modelIds = models.includes(model) || model === "" ? models : [model, ...models];
  const efforts = settings?.efforts ?? [...EFFORT_LEVELS];

  return (
    <>
      <PermissionPicker
        // A running process reports the mode it is in - which is not always the one asked for -
        // and that is what the picker shows; the saved choice fills the gap while nothing runs.
        value={live ?? chosen.permission ?? "default"}
        onPick={(mode) => {
          setError(null);
          setChosen((current) => ({ ...current, permission: mode }));
          void native
            .claudeSetPermission(sessionId, mode)
            // The terminal behind this pane is a second process on the same session, and a claude
            // process keeps the mode it started with: the app starts it again in this one, the way
            // a recall already does after it rewrites the session.
            .then(() => onTerminalStale?.())
            .catch((failure: unknown) => setError(String(failure)));
        }}
      />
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
      <ContextUsageChip sessionId={sessionId} tool="claude" running={running} visible={visible} />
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
  visible,
  running,
  t,
}: {
  sessionId: string;
  cwd?: string;
  visible: boolean;
  running: boolean;
  t: Labels;
}) {
  const [current, setCurrent] = useState<OpencodeSessionModel | null>(null);
  const [models, setModels] = useState<OpencodeModel[]>([]);
  const [agents, setAgents] = useState<OpencodeAgent[]>([]);
  const [agent, setAgent] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    // A hidden pane asks nothing: every chat tab stays mounted behind the active one, and this
    // loader retries a cold service every 1.5 s for up to half a minute, all of it for pickers
    // nobody can see. Becoming visible reloads.
    if (!visible) return;
    let cancelled = false;
    let attempts = 0;
    let timer: number | null = null;
    const load = () => {
      if (cancelled) return;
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
        // An empty catalogue is a service still coming up, not a directory without models: ask
        // again instead of leaving the pickers disabled for the rest of the pane's life.
        if (catalogue.length === 0) throw new Error("no models yet");
        setCurrent(session);
        setModels(catalogue);
        // The agent list is asked for on its own: a service that cannot answer it must not leave
        // the model and effort pickers empty as well.
        void native
          .chatAgents(sessionId)
          .then((choices) => {
            if (cancelled) return;
            setAgents(choices.agents);
            setAgent(choices.agent ?? "");
          })
          .catch(() => undefined);
      })().catch(() => {
        // The service is not up yet on a cold start: ask again, but give up after half a minute
        // so a session the service has forgotten does not poll forever.
        if (cancelled || attempts >= 20) return;
        timer = window.setTimeout(load, 1_500);
      });
    };
    load();
    return () => {
      cancelled = true;
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [cwd, sessionId, visible]);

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
      <AgentPicker
        value={agent}
        agents={agents}
        onPick={(next) => {
          setError(null);
          setAgent(next);
          void native
            .chatSetAgent(sessionId, next)
            .catch((failure: unknown) => setError(String(failure)));
        }}
      />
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
      <ContextUsageChip sessionId={sessionId} tool="opencode" running={running} visible={visible} />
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
  visible,
}: {
  sessionId: string;
  tool: "opencode" | "claude";
  running: boolean;
  visible: boolean;
}) {
  const [usage, setUsage] = useState<ContextUsage | null>(() => readContextUsage(tool, sessionId));

  useEffect(() => {
    // A hidden pane asks nothing: every chat tab stays mounted behind the active one, and this
    // reading is a store read per tab (a transcript scan for claude, a service call for opencode)
    // every ten or thirty seconds for a number nobody is looking at. Becoming visible reads again.
    if (!visible) return;
    let cancelled = false;
    const read = () => {
      void native
        .chatContext(sessionId, tool)
        .then((value) => {
          if (cancelled || value === null) return;
          writeContextUsage(tool, sessionId, value);
          // The same reading comes back on most polls; keeping the object keeps the ring still.
          setUsage((current) =>
            current !== null &&
            current.used === value.used &&
            current.window === value.window &&
            current.model === value.model
              ? current
              : value,
          );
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
  }, [sessionId, tool, running, visible]);

  return usage === null ? null : <ContextUsageLabel usage={usage} />;
}

/**
 * How full the window is, as a ring.
 *
 * Asked for as "上下文改成圆环 鼠标放上去显示具体的占用": the number was the widest thing in a row of
 * small controls, and it is read at a glance only for "how close to the limit" - which is a length
 * of arc, not a figure. The figure is one hover away in a themed popup, not the browser's native
 * title bubble, which ignores the app's theme and surface styling.
 */
function ContextUsageLabel({ usage }: { usage: ContextUsage }) {
  const label = contextLabel(usage);
  const percent = contextPercent(usage) ?? 0;
  const radius = 5.5;
  const circumference = 2 * Math.PI * radius;
  const arc = (Math.min(100, percent) / 100) * circumference;
  // Three bands, not a gradient: near the limit is the one thing the ring has to shout.
  const tone =
    percent >= 80
      ? "text-destructive"
      : percent >= 50
        ? "text-amber-400"
        : "text-muted-foreground";
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          data-chat-context={label}
          data-chat-context-percent={percent}
          aria-label={label}
          className={cn(
            "grid size-4 shrink-0 place-items-center rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring",
            tone,
          )}
        >
          <svg viewBox="0 0 14 14" className="size-4 -rotate-90" aria-hidden="true">
            <circle
              cx="7"
              cy="7"
              r={radius}
              fill="none"
              stroke="currentColor"
              strokeOpacity="0.18"
              strokeWidth="1.6"
            />
            <circle
              cx="7"
              cy="7"
              r={radius}
              fill="none"
              stroke="currentColor"
              strokeWidth="1.6"
              strokeLinecap="round"
              strokeDasharray={`${arc} ${circumference}`}
            />
          </svg>
        </button>
      </TooltipTrigger>
      <TooltipContent
        side="top"
        sideOffset={6}
        data-chat-context-tooltip
        className="verta-float verta-float-mask rounded-lg border border-border/70 bg-popover px-2.5 py-1.5 text-[11px] font-medium text-popover-foreground tabular-nums shadow-lg"
      >
        {label}
      </TooltipContent>
    </Tooltip>
  );
}
