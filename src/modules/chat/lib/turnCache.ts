import { clearLastTurn } from "./turnLog";
import { clearWatched } from "./turnWatch";

export function clearTurnStatsAfterRecall(
  succeeded: boolean,
  tool: string,
  sessionId: string,
  clearDisplay: () => void,
  reload: () => void,
): void {
  if (!succeeded) return;
  clearDisplay();
  clearLastTurn(tool, sessionId);
  clearWatched(tool, sessionId);
  reload();
}
