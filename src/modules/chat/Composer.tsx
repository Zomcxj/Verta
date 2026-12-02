import { copyToClipboard } from "@/lib/clipboard";
import { useT } from "@/modules/i18n";
import type { ChatTool } from "@/modules/chat/lib/tools";
import { useCallback, useEffect, useRef, useState } from "react";
import { draftKey, isDraftSaveShortcut, loadDraft, saveDraft } from "./lib/drafts";

type Props = {
  tool: ChatTool;
  sessionId: string;
};

/** How long "saved" or "copied" stays up. */
const HINT_MS = 2000;

/**
 * The box under the transcript.
 *
 * In this step it writes and keeps a draft and nothing else: no message leaves the app. The
 * draft is what makes the pane useful before sending exists - a thought formed while reading
 * the transcript can be copied out and pasted into the terminal where the session actually
 * runs, instead of being retyped from memory.
 */
export function Composer({ tool, sessionId }: Props) {
  const t = useT();
  const key = draftKey(tool, sessionId);
  const [text, setText] = useState(() => loadDraft(key));
  const [hint, setHint] = useState<"none" | "saved" | "copied">("none");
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

  return (
    <div className="shrink-0 border-t border-border/60 px-3 py-2">
      <textarea
        value={text}
        rows={3}
        placeholder={t("chat.draftPlaceholder")}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={(event) => {
          if (!isDraftSaveShortcut(event)) return;
          event.preventDefault();
          keep();
        }}
        className="w-full resize-none rounded-md border border-border/60 bg-card px-2 py-1.5 text-xs outline-none focus:border-ring"
      />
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
        <button
          type="button"
          disabled
          title={t("chat.sendLater")}
          className="rounded bg-primary/20 px-2 py-0.5 text-[10px] text-muted-foreground"
        >
          {t("chat.send")}
        </button>
      </div>
    </div>
  );
}
