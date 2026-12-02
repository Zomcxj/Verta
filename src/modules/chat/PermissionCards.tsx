import { useT } from "@/modules/i18n";
import type { PermissionRequest } from "@/lib/native";
import { useState } from "react";

type Decision = "once" | "always" | "reject";

type Props = {
  requests: PermissionRequest[];
  onReply: (requestId: string, decision: Decision) => Promise<void>;
};

/**
 * What the agent is waiting for.
 *
 * A tool that needs approval has stopped until one of these is answered, so the card says what
 * would be done and nothing else: the action and the resources, as the service named them.
 */
export function PermissionCards({ requests, onReply }: Props) {
  const t = useT();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  if (requests.length === 0) return null;

  const reply = (requestId: string, decision: Decision) => {
    setBusy(requestId);
    setError(null);
    void onReply(requestId, decision)
      .catch((failure: unknown) => {
        // A reply that did not land keeps the card up: the request is still pending, and the
        // reader needs to see why their answer did nothing.
        setError(String(failure));
      })
      .finally(() => {
        setBusy(null);
      });
  };

  return (
    <div className="flex flex-col gap-1.5 pb-2">
      {requests.map((request) => (
        <div
          key={request.id}
          data-chat-permission=""
          className="rounded-md border border-amber-500/40 bg-amber-500/10 px-2 py-1.5 text-[11px]"
        >
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="text-muted-foreground">
              {t("chat.permissionTitle")}
            </span>
            <span className="truncate font-mono">{request.action}</span>
            {request.resources.length > 0 ? (
              <span className="truncate font-mono text-muted-foreground">
                {request.resources.join(" · ")}
              </span>
            ) : null}
            {request.message === null ? null : (
              <span className="text-muted-foreground">{request.message}</span>
            )}
          </div>
          <div className="mt-1 flex flex-wrap gap-1.5">
            {(
              [
                ["once", t("chat.permissionAllowOnce")],
                ["always", t("chat.permissionAllowAlways")],
                ["reject", t("chat.permissionReject")],
              ] as const
            ).map(([decision, label]) => (
              <button
                key={decision}
                type="button"
                disabled={busy !== null}
                onClick={() => reply(request.id, decision)}
                className="rounded border border-border/60 px-2 py-0.5 text-[10px] hover:bg-accent/40 disabled:opacity-50"
              >
                {label}
              </button>
            ))}
          </div>
        </div>
      ))}
      {error === null ? null : (
        <p className="text-[10px] text-destructive">
          {t("chat.permissionFailed", { error })}
        </p>
      )}
    </div>
  );
}
