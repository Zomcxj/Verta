import type { ConversationBlock } from "@/lib/native";
import { useEffect, useState } from "react";

/**
 * How much of a turn's machinery is on screen.
 *
 * A transcript is mostly the reader's words and the answer; the thoughts and the tool calls
 * between them are what made the answer, and how much of that to show is a reading preference,
 * not a property of the session. `collapsed` keeps one grey line per call, `hidden` folds them
 * into one summary line per run, `expanded` opens every one of them at once.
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

/** Share changes across panes without a module-local store that HMR can duplicate. */
const DENSITY_EVENT = "verta:chat-density";

/** Store `density` and tell every pane. */
export function setDensity(density: Density): void {
  saveDensity(density);
  try {
    window.dispatchEvent(new Event(DENSITY_EVENT));
  } catch {
    // No window: the value is stored, and the next pane to mount reads it.
  }
}

/** Follow the density while this pane is open; returns the unsubscribe. */
export function onDensityChange(listener: () => void): () => void {
  try {
    window.addEventListener(DENSITY_EVENT, listener);
    return () => window.removeEventListener(DENSITY_EVENT, listener);
  } catch {
    return () => {};
  }
}

/** The next mode, announced: what the tab menu's one item does. */
export function cycleDensity(): void {
  setDensity(nextDensity(loadDensity()));
}

/** Subscribe the menu label as well as the transcript; opening a menu does not re-render its owner. */
export function useDensity(): Density {
  const [density, setDensityState] = useState(loadDensity);
  useEffect(() => onDensityChange(() => setDensityState(loadDensity())), []);
  return density;
}

/**
 * One thing the transcript draws: a block, or machinery folded under a single line.
 *
 * `hidden` used to drop thoughts and tool calls outright, which left a turn that was mostly work
 * with no trace of it - the answer appeared out of nothing. opencode's own transcript folds the
 * same work into one line (`+ 27 commands, 17 thoughts`), so this does too: a run of machinery
 * between two pieces of prose becomes one summary item that can be opened again.
 */
export type TranscriptItem =
  | { kind: "block"; key: string; block: ConversationBlock }
  | {
      kind: "machinery";
      key: string;
      /** Tool calls by name, in the order they first appear, so the line says what kind of work. */
      tools: { name: string; count: number }[];
      thoughts: number;
      /** What the line stands for, so one run can be opened without opening every other one. */
      blocks: ConversationBlock[];
    };

const MACHINERY: ReadonlySet<string> = new Set(["reasoning", "tool"]);

export function transcriptItems(
  blocks: readonly ConversationBlock[],
  density: Density,
): TranscriptItem[] {
  if (density !== "hidden") {
    return blocks.map((block) => ({ kind: "block", key: block.id, block }));
  }
  const items: TranscriptItem[] = [];
  let thoughts = 0;
  let start = "";
  const tools = new Map<string, number>();
  let held: ConversationBlock[] = [];
  const flush = () => {
    if (thoughts + tools.size === 0) return;
    items.push({
      kind: "machinery",
      key: `machinery:${start}`,
      tools: [...tools].map(([name, count]) => ({ name, count })),
      thoughts,
      blocks: held,
    });
    thoughts = 0;
    tools.clear();
    held = [];
    start = "";
  };
  for (const block of blocks) {
    if (MACHINERY.has(block.kind)) {
      if (start === "") start = block.id;
      held.push(block);
      if (block.kind === "tool") {
        const name = block.tool?.name ?? "tool";
        tools.set(name, (tools.get(name) ?? 0) + 1);
      } else {
        thoughts += 1;
      }
      continue;
    }
    flush();
    items.push({ kind: "block", key: block.id, block });
  }
  flush();
  return items;
}

/** One of the reader's own messages, and where it sits in what the transcript draws. */
export type TranscriptQuestion = {
  key: string;
  /** Index into `TranscriptItem[]`, so a click can scroll the virtualizer to it. */
  index: number;
  text: string;
};

export function questionText(block: ConversationBlock): string {
  return block.role === "user" && block.kind === "text" ? (block.text ?? "").trim() : "";
}

/**
 * The reader's own messages, for the rail that jumps back to one.
 *
 * A long session is read from the bottom, and "where was that question I asked" is the one thing
 * a transcript of thousands of lines cannot answer by scrolling. A message that carried only a
 * file has no words to name it, so it gets no tick.
 */
export function userQuestions(
  items: readonly TranscriptItem[],
): TranscriptQuestion[] {
  const questions: TranscriptQuestion[] = [];
  items.forEach((item, index) => {
    if (item.kind !== "block") return;
    const text = questionText(item.block);
    if (text === "") return;
    questions.push({ key: item.key, index, text });
  });
  return questions;
}
