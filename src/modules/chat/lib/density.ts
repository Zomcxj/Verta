/**
 * How much of a turn's machinery is on screen.
 *
 * A transcript is mostly the reader's words and the answer; the thoughts and the tool calls
 * between them are what made the answer, and how much of that to show is a reading preference,
 * not a property of the session. `collapsed` keeps one grey line per call, `hidden` drops them
 * entirely for someone reading the conversation, `expanded` opens every one of them at once.
 */
export type Density = "collapsed" | "hidden" | "expanded";

/** Where the choice is kept. One preference for every pane: it is about how the reader reads. */
const KEY = "verta.chat.density";

const ORDER: Density[] = ["collapsed", "hidden", "expanded"];

function isDensity(value: unknown): value is Density {
  return value === "collapsed" || value === "hidden" || value === "expanded";
}

export function loadDensity(): Density {
  try {
    const saved = window.localStorage.getItem(KEY);
    return isDensity(saved) ? saved : "collapsed";
  } catch {
    // No storage (or it refused): the default is a working pane, not an error.
    return "collapsed";
  }
}

export function saveDensity(density: Density): void {
  try {
    window.localStorage.setItem(KEY, density);
  } catch {
    // A preference that cannot be stored still applies until the pane is closed.
  }
}

/** The next mode in the cycle, so one button covers all three. */
export function nextDensity(current: Density): Density {
  const index = ORDER.indexOf(current);
  return ORDER[(index + 1) % ORDER.length] ?? "collapsed";
}
