import type { ContextUsage } from "@/lib/native";

/**
 * A token count the way a reader reads it: 299855 becomes "300K".
 *
 * Rounded rather than exact, because the figure moves with every message and four digits of
 * precision on a number that is only ever an estimate is noise. Under a thousand stays exact: a
 * session that has just started is the one case where the number itself is the point.
 */
export function shortTokens(tokens: number): string {
  if (tokens < 1000) return String(tokens);
  if (tokens < 1_000_000) {
    const thousands = tokens / 1000;
    return `${thousands >= 100 ? Math.round(thousands) : thousands.toFixed(1).replace(/\.0$/, "")}K`;
  }
  return `${(tokens / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
}

/** How full the window is, as a percentage rounded down. `null` when the window is unknown. */
export function contextPercent(usage: ContextUsage): number | null {
  if (usage.window === null || usage.window <= 0) return null;
  return Math.min(100, Math.floor((usage.used / usage.window) * 100));
}

/**
 * The whole reading, in the order it is asked for: used, window, and how full that is.
 *
 * A window the catalogue did not give is left out rather than shown as zero: "300K/0" would be
 * a wrong number where an absent one is the truth. The compact form ("253K/500K 50%") is what the
 * composer has room for beside the effort control.
 */
export function contextLabel(usage: ContextUsage): string {
  const percent = contextPercent(usage);
  if (usage.window === null || percent === null) return shortTokens(usage.used);
  return `${shortTokens(usage.used)}/${shortTokens(usage.window)} ${percent}%`;
}
