import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { useT } from "@/modules/i18n";
import { formatSize } from "./formatSize";
import type { useUpdater } from "./useUpdater";

/**
 * The release notes and the buttons of one update, as the dialog and the About page both show them.
 *
 * It takes the hook's answer rather than calling the hook, so the two places that show an update -
 * the dialog that opens by itself and the About page's row - run the same flow and cannot drift into
 * two different sets of words for it.
 */
export function UpdateActions({
  updater,
}: {
  updater: ReturnType<typeof useUpdater>;
}) {
  const t = useT();
  const { status, install, installNow, reveal, dismiss } = updater;

  if (
    status.kind !== "available" &&
    status.kind !== "downloading" &&
    status.kind !== "ready" &&
    status.kind !== "installing" &&
    status.kind !== "error"
  ) {
    return null;
  }

  const percent =
    status.kind === "downloading" && status.progress.total > 0
      ? Math.min(
          100,
          Math.round((status.progress.written / status.progress.total) * 100),
        )
      : 0;

  return (
    <div className="flex min-w-0 flex-col gap-3">
      {status.kind === "available" && (
        <>
          {status.notes.trim() ? (
            <div className="flex flex-col gap-1.5">
              <span className="text-[11px] font-medium text-muted-foreground">
                {t("updater.releaseNotes")}
              </span>
              <div className="max-h-56 overflow-y-auto rounded-md border border-border/60 bg-muted/30 p-3 text-[11.5px] leading-relaxed break-words whitespace-pre-wrap">
                {status.notes}
              </div>
            </div>
          ) : null}
          <div className="flex justify-end gap-2">
            <Button variant="ghost" size="sm" onClick={dismiss}>
              {t("updater.later")}
            </Button>
            <Button size="sm" onClick={() => void install()}>
              {t("updater.downloadPackage")}
            </Button>
          </div>
        </>
      )}

      {status.kind === "downloading" && (
        <>
          <Progress
            value={status.progress.total > 0 ? percent : undefined}
            aria-label={t("updater.downloading", { version: status.version })}
          />
          <div className="flex items-center justify-between gap-2">
            <span className="text-[11px] text-muted-foreground">
              {status.progress.total > 0
                ? t("updater.downloadingSize", {
                    done: formatSize(status.progress.written),
                    total: formatSize(status.progress.total),
                  })
                : t("updater.downloadingUnknown")}
            </span>
            <Button variant="ghost" size="sm" onClick={dismiss}>
              {t("updater.hide")}
            </Button>
          </div>
        </>
      )}

      {status.kind === "ready" && (
        <>
          <p className="text-[11px] text-muted-foreground">
            {t("updater.readyHint", { version: status.version })}
          </p>
          <p className="font-mono text-[10.5px] break-all text-muted-foreground">
            {status.installer.path}
          </p>
          <div className="flex justify-end gap-2">
            <Button variant="ghost" size="sm" onClick={() => void reveal()}>
              {t("updater.openFolder")}
            </Button>
            <Button size="sm" onClick={() => void installNow()}>
              {t("updater.installNow")}
            </Button>
          </div>
        </>
      )}

      {status.kind === "installing" && (
        <p className="text-[11px] text-muted-foreground">
          {t("updater.installing")}
        </p>
      )}

      {status.kind === "error" && (
        <>
          <p className="font-mono text-[10.5px] break-all whitespace-pre-wrap text-destructive/80">
            {t(status.message)}
          </p>
          <div className="flex justify-end gap-2">
            <Button variant="ghost" size="sm" onClick={dismiss}>
              {t("updater.close")}
            </Button>
          </div>
        </>
      )}
    </div>
  );
}
