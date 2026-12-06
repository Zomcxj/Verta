import { cn } from "@/lib/utils";
import { copyToClipboard } from "@/lib/clipboard";
import { type Attachment, native, type SessionPanel } from "@/lib/native";
import { useT } from "@/modules/i18n";
import type { ChatTool } from "@/modules/chat/lib/tools";
import {
  ArrowUp01Icon,
  Copy01Icon,
  PlusSignIcon,
  StopIcon,
} from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { useCallback, useEffect, useRef, useState } from "react";
import { droppedFiles, pastedFiles, pickFiles, type PickedFile } from "./lib/attachments";
import { composerChipClass, composerChipClassLg, composerListClass, JobsChips } from "./SessionStatus";
import {
  draftKey,
  isDraftSaveShortcut,
  loadDraft,
  loadStash,
  newStashId,
  saveDraft,
  saveStash,
  stashKey,
  type StashedDraft,
} from "./lib/drafts";

type Props = {
  tool: ChatTool;
  sessionId: string;
  /** Sends the text and whatever is attached; absent for a tool this pane cannot send to. */
  onSend?: (text: string, attachments: Attachment[]) => Promise<void>;
  /**
   * Present while a turn is running: a stop button appears beside the send button.
   *
   * Beside, not instead of: both agents take a message while they are working - opencode delivers
   * it before its next model call, claude queues it - and having to stop a turn to say one more
   * thing is a cost the reader should not pay for the button's simplicity.
   */
  onStop?: () => Promise<void>;
  /** Why sending is unavailable, shown as the disabled button's own explanation. */
  unavailable?: string | null;
  /** Drawn along the box's bottom row, beside the attach button: a session's model and effort. */
  settings?: React.ReactNode;
  /** Drawn at the box's top-left: what the session left running beside this conversation. */
  panel?: SessionPanel | null;
};

/** How long "saved" or "copied" stays up. */
const HINT_MS = 2000;

/**
 * The box under the transcript.
 *
 * One rounded surface holding everything a message needs: the words, what is attached, what the
 * turn will run with, and one round button that sends or stops. The shape is the point - a message
 * is composed in one place, so the controls that decide what it means sit inside the box rather
 * than in a toolbar above it and a footer below it.
 *
 * A message typed here goes through the service or the process that owns the session, so the pane
 * never writes a store. The draft is kept per session and saved on `Ctrl+S`: a half-written thought
 * outlives the tab, the window and a send that failed.
 */
export function Composer({
  tool,
  sessionId,
  onSend,
  onStop,
  unavailable,
  settings,
  panel = null,
}: Props) {
  const t = useT();
  const key = draftKey(tool, sessionId);
  const kept = stashKey(tool, sessionId);
  const [text, setText] = useState(() => loadDraft(key));
  /** What the reader set aside: messages that were in the box and are waiting for their turn. */
  const [stash, setStash] = useState<StashedDraft[]>(() => loadStash(kept));
  const [stashOpen, setStashOpen] = useState(false);
  const [hint, setHint] = useState<"none" | "saved" | "copied">("none");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** What is going with the next message. Rust decides whether each can travel at all. */
  const [attached, setAttached] = useState<Attachment[]>([]);
  /** Whether a file is being dragged over the box right now. */
  const [dragging, setDragging] = useState(false);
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

  // A pane pointed at another session shows that session's stash, not the one it was on.
  useEffect(() => {
    setStash(loadStash(kept));
    setStashOpen(false);
  }, [kept]);

  /**
   * Put the box's words aside.
   *
   * The draft and the stash are two different promises: the draft is "what I am writing", the
   * stash is "what I will write later". Moving text between them has to be one action, because
   * the alternative - copy, clear, paste - loses the text when the clipboard does.
   */
  const stashCurrent = useCallback(() => {
    const outgoing = text.trim();
    if (outgoing === "") return;
    const next = [...stash, { id: newStashId(), text: outgoing }];
    setStash(next);
    saveStash(kept, next);
    saveDraft(key, "");
    setText("");
  }, [kept, key, stash, text]);

  /** Bring one stashed message back into the box, taking it out of the list. */
  const restoreStashed = useCallback(
    (item: StashedDraft) => {
      // What is in the box is not thrown away to make room: it goes onto the same list, so the
      // reader can put it back after reading this one.
      const current = text.trim();
      const next = stash.filter((other) => other.id !== item.id);
      if (current !== "") next.push({ id: newStashId(), text: current });
      setStash(next);
      saveStash(kept, next);
      setText(item.text);
      saveDraft(key, item.text);
      setStashOpen(false);
    },
    [kept, key, stash, text],
  );

  const removeStashed = useCallback(
    (item: StashedDraft) => {
      const next = stash.filter((other) => other.id !== item.id);
      setStash(next);
      saveStash(kept, next);
      if (next.length === 0) setStashOpen(false);
    },
    [kept, stash],
  );

  const sendStashed = async (item: StashedDraft) => {
    if (onSend === undefined || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onSend(item.text, []);
      removeStashed(item);
    } catch (failure) {
      setError(String(failure));
    } finally {
      setBusy(false);
    }
  };

  /**
   * Ask Rust about each picked file, one at a time so the first refusal is the one reported.
   *
   * A file already attached is not attached twice: the same path twice is the same content, and
   * the far side would bill for it twice.
   */
  const attach = useCallback(async (picked: PickedFile[]) => {
    if (picked.length === 0) return;
    setError(null);
    for (const file of picked) {
      try {
        const described = await native.chatAttach(file.path);
        setAttached((current) =>
          current.some((item) => item.path === described.path)
            ? current
            : [...current, described],
        );
      } catch (failure) {
        setError(String(failure));
      }
    }
  }, []);

  const send = useCallback(() => {
    const outgoing = text.trim();
    // A picture with no words is a message; an empty box with nothing attached is not.
    if (onSend === undefined || (outgoing === "" && attached.length === 0) || busy) return;
    setBusy(true);
    setError(null);
    void onSend(outgoing, attached)
      .then(() => {
        // The draft is only cleared once the service has taken the message: a send that failed
        // must leave the reader's words where they were.
        saveDraft(key, "");
        setText("");
        setAttached([]);
      })
      .catch((failure: unknown) => {
        setError(String(failure));
      })
      .finally(() => {
        setBusy(false);
      });
  }, [attached, busy, key, onSend, text]);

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

  const canSend =
    onSend !== undefined && (text.trim() !== "" || attached.length > 0) && !busy;
  const running = onStop !== undefined;

  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: a drop target is not a control; the box is already a text field, and the attach button inside it is the keyboard's way to the same thing
    <div
      className="shrink-0 px-3 pb-2"
      onDragOver={(event) => {
        // A drop is a file being handed over, not a text drag from inside the app.
        if (!event.dataTransfer.types.includes("Files")) return;
        event.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={(event) => {
        if (!event.dataTransfer.types.includes("Files")) return;
        event.preventDefault();
        setDragging(false);
        // The webview reports the paths of OS-dropped files; nothing is read here.
        const paths = Array.from(event.dataTransfer.files)
          .map((file) => (file as File & { path?: string }).path)
          .filter((path): path is string => typeof path === "string" && path !== "");
        void attach(droppedFiles(paths));
      }}
    >
      <JobsChips
        panel={panel}
        extraChip={stash.length > 0 ? (
            <button
              type="button"
              data-chat-stash-toggle=""
              title={t("chat.stashHint")}
              aria-expanded={stashOpen}
              onClick={() => setStashOpen((current) => !current)}
              className={composerChipClassLg}
            >
              {t("chat.stashCount", { count: stash.length })}
            </button>
        ) : null}
        extraList={stashOpen && stash.length > 0 ? (
        <ul
          data-chat-stash-list=""
          className={composerListClass}
        >
          {stash.map((item) => (
            <li key={item.id} className="flex min-w-0 items-center gap-2 px-1 py-0.5 text-[10px] text-muted-foreground">
              <span className="min-w-0 flex-1 truncate font-mono" title={item.text}>{item.text}</span>
              <button
                type="button"
                disabled={busy || onSend === undefined}
                onClick={() => void sendStashed(item)}
                className={cn(composerChipClass, "disabled:opacity-40")}
              >
                {t("chat.stashSend")}
              </button>
              <button
                type="button"
                disabled={busy}
                onClick={() => restoreStashed(item)}
                title={t("chat.stashRestore")}
                className={cn(composerChipClass, "disabled:opacity-40")}
              >
                {t("chat.stashRestore")}
              </button>
              <button
                type="button"
                disabled={busy}
                onClick={() => removeStashed(item)}
                title={t("chat.stashDelete")}
                aria-label={t("chat.stashDelete")}
                className={cn(composerChipClass, "disabled:opacity-40")}
              >
                ×
              </button>
            </li>
          ))}
        </ul>
        ) : null}
      />
      <div
        data-chat-composer=""
        data-chat-dragging={dragging ? "" : undefined}
        className={cn(
          "rounded-xl border bg-card/60 px-2.5 pt-2 pb-1.5 transition-colors",
          dragging ? "border-ring bg-accent/30" : "border-border/70",
        )}
      >
        {attached.length === 0 ? null : (
          <div className="mb-1.5 flex flex-wrap gap-1">
            {attached.map((item) => (
              <span
                key={item.path}
                data-chat-attachment={item.kind}
                className="flex max-w-full items-center gap-1 rounded-md bg-accent/50 px-1.5 py-0.5 text-[10px]"
              >
                <span className="text-muted-foreground">
                  {t(`chat.kind.${item.kind}`)}
                </span>
                <span className="max-w-48 truncate">{item.name}</span>
                <button
                  type="button"
                  title={t("chat.detach")}
                  onClick={() =>
                    setAttached((current) =>
                      current.filter((other) => other.path !== item.path),
                    )
                  }
                  className="shrink-0 rounded px-0.5 text-muted-foreground hover:bg-accent"
                >
                  ×
                </button>
              </span>
            ))}
          </div>
        )}
        <textarea
          value={text}
          rows={2}
          placeholder={t("chat.draftPlaceholder")}
          onChange={(event) => setText(event.target.value)}
          onPaste={(event) => {
            // Only a paste carrying files is intercepted: pasting text must stay a paste.
            const files = event.clipboardData?.files;
            if (files === undefined || files.length === 0) return;
            event.preventDefault();
            void pastedFiles(event.clipboardData).then(attach);
          }}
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
          className="w-full resize-none bg-transparent px-0.5 text-[13px] leading-relaxed outline-none placeholder:text-muted-foreground/70"
        />
        {error === null ? null : (
          <p className="mt-1 text-[10px] text-destructive">
            {t("chat.sendFailed", { error })}
          </p>
        )}
        <div className="mt-1 flex items-center gap-1.5">
          <button
            type="button"
            disabled={onSend === undefined}
            title={t("chat.attach")}
            aria-label={t("chat.attach")}
            onClick={() => {
              void pickFiles(t("chat.attach")).then(attach);
            }}
            className="grid size-6 shrink-0 place-items-center rounded-md text-muted-foreground hover:bg-accent/60 hover:text-foreground disabled:opacity-50"
          >
            <HugeiconsIcon icon={PlusSignIcon} size={14} strokeWidth={2} />
          </button>
          {settings}
          <span className="flex-1" />
          <span className="shrink-0 text-[10px] text-muted-foreground">
            {hint === "saved"
              ? t("chat.draftSaved")
              : hint === "copied"
                ? t("chat.draftCopied")
                : null}
          </span>
          <button
            type="button"
            disabled={busy || text.trim() === ""}
            title={t("chat.stash")}
            aria-label={t("chat.stash")}
            onClick={stashCurrent}
            className="shrink-0 rounded px-1 text-[10px] text-muted-foreground hover:bg-accent/60 hover:text-foreground disabled:opacity-40"
          >
            {t("chat.stash")}
          </button>
          <button
            type="button"
            disabled={text === ""}
            title={t("chat.copyDraft")}
            aria-label={t("chat.copyDraft")}
            onClick={copy}
            className="grid size-6 shrink-0 place-items-center rounded-md text-muted-foreground hover:bg-accent/60 hover:text-foreground disabled:opacity-40"
          >
            <HugeiconsIcon icon={Copy01Icon} size={13} strokeWidth={2} />
          </button>
          {running ? (
            <button
              type="button"
              disabled={busy}
              title={t("chat.stop")}
              aria-label={t("chat.stop")}
              onClick={stop}
              className="grid size-7 shrink-0 place-items-center rounded-full border border-border/70 text-muted-foreground hover:bg-accent/60 hover:text-foreground disabled:opacity-50"
            >
              <HugeiconsIcon icon={StopIcon} size={12} strokeWidth={2} />
            </button>
          ) : null}
          <button
            type="button"
            disabled={!canSend}
            title={onSend === undefined ? (unavailable ?? undefined) : t("chat.send")}
            aria-label={t("chat.send")}
            onClick={send}
            className="grid size-7 shrink-0 place-items-center rounded-full bg-foreground text-background hover:opacity-90 disabled:opacity-30"
          >
            <HugeiconsIcon icon={ArrowUp01Icon} size={14} strokeWidth={2} />
          </button>
        </div>
      </div>
      {unavailable === null || unavailable === undefined ? null : (
        <p className="mt-1 px-1 text-[10px] text-muted-foreground">{unavailable}</p>
      )}
    </div>
  );
}
