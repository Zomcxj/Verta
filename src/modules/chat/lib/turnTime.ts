/**
 * How long something took: seconds, then minutes with seconds, then hours with both.
 *
 * The units are the same in both languages (`s`, `m`, `h`), like the `tok/s` beside them, so a
 * reader switching language does not have to re-read a number to know what it measures.
 */
export function elapsedLabel(ms: number): string {
  const seconds = Math.max(0, ms / 1000);
  // Under a minute the tenth matters: a turn that took 3.4 s and one that took 3.9 s are different
  // waits, and rounding both to `3s` threw that away. Above it, seconds are noise beside minutes.
  if (seconds < 60) return `${(Math.round(seconds * 10) / 10).toFixed(1)}s`;
  const whole = Math.round(seconds);
  const hours = Math.floor(whole / 3600);
  const minutes = Math.floor((whole % 3600) / 60);
  const rest = whole % 60;
  if (hours > 0) return `${hours}h ${minutes}m ${rest}s`;
  return `${minutes}m ${rest}s`;
}

/**
 * Tokens per second over the stretch the model spent writing.
 *
 * `null` when the store gave no figure, or when the turn was too short for a rate to mean
 * anything: a rounding of one token over 200 ms says more about the clock than about the model.
 */
export function turnRate(tokens: number, ms: number): number | null {
  // A floor on the window was hiding real figures: a short answer written in 200 ms is 45 tok/s,
  // and the CLI prints it, while this returned nothing and the line looked broken next to the
  // turn above it that did show one. Only a missing window or a zero count has no rate.
  if (tokens <= 0 || ms <= 0) return null;
  return Math.round((tokens / ms) * 1000);
}
