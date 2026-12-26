import { useEffect, useState } from "react";
import { Spinner } from "@/components/ui/spinner";
import { type MessageKey, useT } from "@/modules/i18n";
import { elapsedLabel } from "./lib/turnTime";

/**
 * What the pane says it is doing, in turn.
 *
 * One phrase per turn would leave a long turn saying "brewing" for five minutes, so the phrase
 * moves on every quarter of a minute. A turn starts at a random one of them: two turns in a row
 * that both said "brewing" would look like the pane had stopped paying attention.
 */
export const BREWING = [
  "chat.brewing.2",
  "chat.brewing.3",
  "chat.brewing.4",
  "chat.brewing.5",
  "chat.brewing.6",
  "chat.brewing.7",
  "chat.brewing.8",
  "chat.brewing.9",
  "chat.brewing.10",
] as const satisfies readonly MessageKey[];
export const BREWING_EVERY_MS = 15_000;

/**
 * The line under a running turn: what it is doing now, and for how long.
 *
 * It keeps its own clock. Read by the pane, a figure that moves every second re-rendered the whole
 * transcript once a second for as long as the turn ran - the turn itself is not polled for
 * anything else. `startedAt` is `null` until the run's own start is recorded, which reads as no
 * time at all rather than as time since the epoch.
 */
export function TurnClock({
  startedAt,
  brewing,
}: {
  startedAt: number | null;
  brewing: number;
}) {
  const t = useT();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, []);
  const elapsedMs = startedAt === null ? 0 : Math.max(0, now - startedAt);
  return (
    <p
      data-chat-turn-clock=""
      className="flex items-center gap-1.5 pt-1 pb-2 text-[11px] font-semibold text-muted-foreground"
    >
      <Spinner aria-label={t("chat.waiting")} className="size-3 text-muted-foreground" />
      <span>
        {t("chat.turnWaiting", {
          phrase: t(
            BREWING[
              (brewing + Math.floor(elapsedMs / BREWING_EVERY_MS)) % BREWING.length
            ] ?? BREWING[0],
          ),
          elapsed: elapsedLabel(elapsedMs),
        })}
      </span>
    </p>
  );
}
