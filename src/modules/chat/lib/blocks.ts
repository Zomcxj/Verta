import type { ConversationBlock } from "@/lib/native";

/** How much of a block's first line is worth showing while it is collapsed. */
const SUMMARY_CHARS = 120;

/**
 * The most of a tool's input or output that is put into the document.
 *
 * A tool part can carry a whole skill document or a file dump; the pane shows what the tool
 * said, not a copy of everything it read. Truncation is announced, never silent.
 */
const TOOL_TEXT_CHARS = 20_000;

/**
 * The first line of `text`, cut to `max` characters.
 *
 * Counted in code points, the way `clampForDisplay` cuts: a cut between the halves of a surrogate
 * pair would leave a broken character at the end of the summary.
 */
function firstLine(
  text: string | null | undefined,
  max = SUMMARY_CHARS,
): string {
  if (!text) return "";
  const line = text.split("\n").find((candidate) => candidate.trim() !== "") ?? "";
  const trimmed = line.trim();
  const points = Array.from(trimmed);
  return points.length > max ? `${points.slice(0, max).join("")}…` : trimmed;
}

/**
 * The one line a block shows while it is collapsed.
 *
 * No labels here: the caller knows the language, this only knows the block.
 */
export function chatBlockSummary(block: ConversationBlock): string {
  if (block.kind === "tool") {
    const tool = block.tool;
    if (!tool) return "";
    return tool.status ? `${tool.name} · ${tool.status}` : tool.name;
  }
  if (block.kind === "unknown") return firstLine(block.raw);
  return firstLine(block.text);
}

/** JSON text pretty-printed for reading, or the text unchanged when it is not JSON. */
export function prettyJson(text: string | null): string | null {
  if (!text) return null;
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/**
 * `text` cut to `max` characters, saying whether it was.
 *
 * Counted in code points: a cut in the middle of a surrogate pair would put a broken
 * character in the document.
 */
export function clampForDisplay(
  text: string,
  max = TOOL_TEXT_CHARS,
): { text: string; truncated: boolean } {
  const points = Array.from(text);
  if (points.length <= max) return { text, truncated: false };
  return { text: points.slice(0, max).join(""), truncated: true };
}
