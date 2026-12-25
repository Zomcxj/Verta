import { IS_WINDOWS } from "@/lib/platform";
import { quoteShellArg } from "@/lib/shellQuote";

// Quote only when needed, so a clean path stays verbatim for bracketed paste
// (Claude resolves an image path to "[Image #N]"); spaced/special paths quote.
const SAFE_PATH = /^[A-Za-z0-9_@%+=:,./\\-]+$/;

/**
 * A dropped path has to reach the shell as one literal argument. Windows gets the same single-quoted
 * literal every other Windows path gets (`quoteShellArg`): PowerShell is the default shell there and
 * expands `$` and the backtick inside double quotes, which a dropped `$(Get-Date).txt` would run.
 */
export function quoteShellPath(
  path: string,
  windows: boolean = IS_WINDOWS,
): string {
  if (SAFE_PATH.test(path)) return path;
  return quoteShellArg(path, windows);
}

export function formatDroppedPaths(
  paths: string[],
  windows: boolean = IS_WINDOWS,
): string {
  return `${paths.map((path) => quoteShellPath(path, windows)).join(" ")} `;
}
