/**
 * Whether cutting `text` at `index` would split a surrogate pair, leaving half a
 * character at either side of the cut.
 */
export function splitsSurrogatePair(text: string, index: number): boolean {
  return (text.codePointAt(index - 1) ?? 0) > 0xffff;
}

/** The last `limit` units of `text`, moved forward off a split surrogate pair. */
export function newestText(text: string, limit: number): string {
  const start = Math.max(0, text.length - limit);
  return text.slice(splitsSurrogatePair(text, start) ? start + 1 : start);
}
