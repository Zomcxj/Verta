import { copyToClipboard } from "@/lib/clipboard";
import { useT } from "@/modules/i18n";
import type { ChatTool } from "@/modules/chat/lib/tools";
import { useCallback, useEffect, useRef, useState } from "react";
import { draftKey, isDraftSaveShortcut, loadDraft, saveDraft } from "./lib/drafts";

type Props = {
  tool: ChatTool;
  sessionId: string;
  /** Sends the text; absent for a tool this pane cannot send to yet. */
  onSend?: (text: string) => Promise<void>;
  /** Present while a turn is running: the primary button stops it instead of sending. */
  onStop?: () => Promise<void>;
  /** Why sending is unavailable, shown as the disabled button's own explanation. */
  unavailable?: string | null;
};

/** How long "saved" or "copied" stays up. */
const HINT_MS = 2000;

/**
 * The box under the transcript.
 *
 * A message typed here goes through the service that owns the session, so the pane never writes
 * the store. The draft is kept per session and saved on `Ctrl+S`: a half-written thought outlives
 * the tab, the window and a send that failed.
 */
export function Composer({ tool, sessionId, onSend, onStop, unavailable }: Props) {
  const t = useT();
  const key = draftKey(tool, sessionId);
  const [text, setText] = useState(() => loadDraft(key));
  const [hint, setHint] = useState<"none" | "saved" | "copied">("none");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const timer = useRef<number | null>(null);

  const showHint = useCallback((next: "saved" | "copied") => {
    setHint(next);
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => {
      timer.current = null;
      setHint("none");
    }, HINT_MS);
  }, []);

  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );

  const keep = useCallback(() => {
    saveDraft(key, text);
    showHint("saved");
  }, [key, text, showHint]);

  const copy = useCallback(() => {
    void copyToClipboard(text).then(
      () => showHint("copied"),
      // A clipboard the webview refuses loses the copy, not the draft.
      () => undefined,
    );
  }, [text, showHint]);

  const send = useCallback(() => {
    const outgoing = text.trim();
    if (onSend === undefined || outgoing === "" || busy) return;
    setBusy(true);
    setError(null);
    void onSend(outgoing)
      .then(() => {
        // The draft is only cleared once the service has taken the message: a send that failed
        // must leave the reader's words where they were.
        saveDraft(key, "");
        setText("");
      })
      .catch((failure: unknown) => {
        setError(String(failure));
      })
      .finally(() => {
        setBusy(false);
      });
  }, [busy, key, onSend, text]);

  const stop = useCallback(() => {
    if (onStop === undefined || busy) return;
    setBusy(true);
    setError(null);
    void onStop()
      .catch((failure: unknown) => {
        setError(String(failure));
      })
      .finally(() => {
        setBusy(false);
      });
  }, [busy, onStop]);

  const canSend = onSend !== undefined && text.trim() !== "" && !busy;
  const primary = onStop === undefined ? "send" : "stop";

  return (
    <div className="shrink-0 border-t border-border/60 px-3 py-2">
      <textarea
        value={text}
        rows={2}
        placeholder={t("chat.draftPlaceholder")}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={(event) => {
          if (isDraftSaveShortcut(event)) {
            event.preventDefault();
            keep();
            return;
          }
          if (event.key !== "Enter" || event.shiftKey) return;
          if (onSend === undefined) return;
          event.preventDefault();
          send();
        }}
        className="w-full resize-none rounded-md border border-border/60 bg-card px-2 py-1.5 text-xs outline-none focus:border-ring"
      />
      {error === null ? null : (
        <p className="mt-1 text-[10px] text-destructive">
          {t("chat.sendFailed", { error })}
        </p>
      )}
      <div className="mt-1 flex items-center gap-2 text-[10px]">
        <span className="text-muted-foreground">
          {hint === "saved"
            ? t("chat.draftSaved")
            : hint === "copied"
              ? t("chat.draftCopied")
              : t("chat.draftHint")}
        </span>
        <span className="flex-1" />
        <button
          type="button"
          disabled={text === ""}
          onClick={copy}
          className="rounded border border-border/60 px-2 py-0.5 text-[10px] hover:bg-accent/40 disabled:opacity-50"
        >
          {t("chat.copyDraft")}
        </button>
        {primary === "stop" ? (
          <button
            type="button"
            disabled={busy}
            onClick={stop}
            className="rounded border border-destructive/50 px-2 py-0.5 text-[10px] text-destructive hover:bg-destructive/10 disabled:opacity-50"
          >
            {t("chat.stop")}
          </button>
        ) : (
          <button
            type="button"
            disabled={!canSend}
            title={onSend === undefined ? (unavailable ?? undefined) : undefined}
            onClick={send}
            className="rounded bg-primary/20 px-2 py-0.5 text-[10px] disabled:opacity-50"
          >
            {t("chat.send")}
          </button>
        )}
      </div>
    </div>
  );
}
