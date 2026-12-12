import {
  AiBrowserIcon,
  ChatGptIcon,
  ClaudeIcon,
  GoogleGeminiIcon,
  Grok02Icon,
} from "@hugeicons/core-free-icons";
import { HugeiconsIcon, type IconSvgElement } from "@hugeicons/react";
import dshMark from "@/assets/agents/dsh.png";
import opencodeMark from "@/assets/agents/opencode.png";
import piMark from "@/assets/agents/pi.png";
import workbuddyMark from "@/assets/agents/workbuddy.png";
import zcodeMark from "@/assets/agents/zcode.png";

/**
 * The agents whose own mark is shipped with the app, as PNGs under `src/assets/agents`.
 *
 * These are the products' own icons - each one is the tile the tool ships for itself, in its own
 * colours - rather than a drawing that resembles them. That matters in the one place several agents
 * are listed together: a launcher full of look-alike glyphs cannot be read at a glance, and a brand
 * mark can.
 *
 * Imported rather than referenced as `/agents/<name>.png` from `public`: an import is what makes a
 * replaced tile show up in the running window. Measured after Pi's mark went from the white glyph to
 * the coloured one: the file on disk and the one the dev server served were the new tile, while the
 * pane kept drawing the old one, because a URL that never changes is a URL the webview is right to
 * reuse. Vite gives an imported asset a URL of its own and hot-replaces the component, so the picture
 * follows the file.
 *
 * `pi` is matched by name, not as a substring: "copilot" and "api" are not pi. The rest are matched
 * loosely because their names appear with suffixes in the stores ("dsh-desktop",
 * "workbuddy-ai").
 */
const AGENT_MARKS: { match?: string[]; exact?: string; src: string }[] = [
  { exact: "pi", src: piMark },
  { match: ["opencode"], src: opencodeMark },
  { match: ["zcode"], src: zcodeMark },
  { match: ["workbuddy", "codebuddy"], src: workbuddyMark },
  { match: ["dsh", "deepseek"], src: dshMark },
];

/** The shipped mark this agent is drawn with, if the app ships one. */
export function agentMark(agent: string): string | null {
  const a = agent.trim().toLowerCase();
  for (const { match, exact, src } of AGENT_MARKS) {
    if (exact && a === exact) return src;
    if (match?.some((name) => a.includes(name))) return src;
  }
  return null;
}

function iconFor(agent: string): IconSvgElement {
  const a = agent.toLowerCase();
  if (a.includes("claude")) return ClaudeIcon;
  if (a.includes("gemini")) return GoogleGeminiIcon;
  if (a.includes("grok")) return Grok02Icon;
  if (a.includes("codex") || a.includes("gpt") || a.includes("openai"))
    return ChatGptIcon;
  return AiBrowserIcon;
}

/**
 * The colour an agent is known by, whether its mark is drawn or shipped.
 *
 * Claude Code's mark is drawn rather than shipped, and it is drawn in the agent's own clay: the
 * session list, the usage window's chips and its agent table all show it next to other agents' marks
 * and a grey one reads as "no agent" rather than "Claude Code". One table rather than a colour per
 * call site - three answers to "what colour is Claude Code" would be three wrong ones.
 */
const AGENT_COLORS: { match: string[]; color: string }[] = [
  { match: ["claude"], color: "#D97757" },
  { match: ["opencode"], color: "#22C55E" },
  { match: ["zcode"], color: "#2563EB" },
  { match: ["workbuddy", "codebuddy"], color: "#F59E0B" },
  { match: ["dsh", "deepseek"], color: "#06B6D4" },
  { match: ["gemini"], color: "#4285F4" },
  { match: ["grok"], color: "#64748B" },
  { match: ["codex", "gpt", "openai"], color: "#10A37F" },
];

/** `pi` is its own name rather than a substring: "copilot" and "api" are not pi. */
const PI_COLOR = "#A855F7";

/**
 * Agents whose drawn mark carries no colour of its own and is drawn in the theme's ink.
 *
 * Codex's mark is OpenAI's flower, which the product itself draws in white; a coloured one reads as a
 * different product beside the shipped marks. Ink rather than a literal `#FFF`: the theme's
 * foreground is white on the dark window and near-black on the light one, so the mark stays legible
 * either way. The chart keeps its own hue below - a white series is not a colour a legend can name.
 */
const INK_MARKS: string[] = ["codex", "gpt", "openai"];

/** An agent this table has never heard of still gets a colour, so it is not the odd grey one out. */
const FALLBACK_COLOR = "#0EA5E9";

/** The colour this agent's drawn mark takes. */
export function agentColor(agent: string): string {
  const a = agent.trim().toLowerCase();
  if (a === "pi") return PI_COLOR;
  for (const { match, color } of AGENT_COLORS) {
    if (match.some((name) => a.includes(name))) return color;
  }
  return FALLBACK_COLOR;
}

/**
 * The colour a mark is actually painted with: the agent's own, or the theme's ink for the marks that
 * have no colour of their own.
 */
export function agentInkColor(agent: string): string {
  const a = agent.trim().toLowerCase();
  if (INK_MARKS.some((name) => a.includes(name))) return "var(--foreground)";
  return agentColor(agent);
}

export function AgentIcon({
  agent,
  size = 15,
  className,
}: {
  agent: string;
  size?: number;
  className?: string;
}) {
  if (agent.toLowerCase().includes("verta")) {
    return (
      <img
        src="/logo.png"
        alt=""
        width={size}
        height={size}
        className={className}
        style={{ width: size, height: size }}
      />
    );
  }
  const mark = agentMark(agent);
  if (mark) {
    return (
      <img
        src={mark}
        alt=""
        width={size}
        height={size}
        className={className}
        style={{ width: size, height: size }}
      />
    );
  }
  return (
    <HugeiconsIcon
      icon={iconFor(agent)}
      size={size}
      strokeWidth={1.75}
      className={className}
      // Inline, not the `color` attribute: call sites pass `text-muted-foreground` and a class beats
      // an attribute, which is why these marks used to come out grey while the shipped ones did not.
      style={{ color: agentInkColor(agent) }}
    />
  );
}
