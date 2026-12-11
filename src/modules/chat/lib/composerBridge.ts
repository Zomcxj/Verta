/**
 * What is in the box, kept where the app can reach it when the view is switched.
 *
 * The two views of a chat tab share one session: the transcript is this app's own reading of the
 * store, and the terminal is a second process on it. A message half-written in one of them is
 * still a message the reader meant to send, so switching over hands it across instead of dropping
 * it - and it is handed over *once*, because the box it was typed in is no longer on screen.
 *
 * A plain map, not React state: it is written on every keystroke and read at the moment of the
 * switch, so re-rendering the app for it would be work nobody sees.
 */
export type BoxContent = {
  text: string;
  /** Paths of the files and folders attached to the message, in the order they were added. */
  paths: string[];
};

const boxes = new Map<number, BoxContent>();

export function rememberBox(tabId: number, content: BoxContent): void {
  if (content.text.trim() === "" && content.paths.length === 0) {
    boxes.delete(tabId);
    return;
  }
  boxes.set(tabId, content);
}

/** Take what the box holds, leaving it empty: the hand-over happens once. */
export function takeBox(tabId: number): BoxContent | null {
  const content = boxes.get(tabId) ?? null;
  boxes.delete(tabId);
  return content;
}

/**
 * The line to type into a terminal for this box.
 *
 * The agent's own prompt takes one line, so the words are flattened: a newline would send the first
 * line and leave the rest as a second message the reader never wrote. Attached paths come along as
 * they are, quoted for the shell the terminal runs.
 */
export function boxLine(content: BoxContent, quote: (path: string) => string): string {
  const text = content.text.replace(/\s*\n+\s*/g, " ").trim();
  const paths = content.paths.map(quote).join(" ");
  return [text, paths].filter((part) => part !== "").join(" ");
}
