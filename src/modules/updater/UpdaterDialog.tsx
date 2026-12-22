import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Progress } from "@/components/ui/progress";
import { useT } from "@/modules/i18n";
import { memo } from "react";
import { formatSize } from "./formatSize";
import { useUpdater } from "./useUpdater";

/**
 * "A newer release exists", with the way to it.
 *
 * The button fetches the installer into the download folder, through the mirrors in `app_update.rs`;
 * it does not replace the running program. There is no signing key for this project, so the last step
 * is Windows' own prompt on the file, which is what the "ready" state says. While the download runs
 * the dialog stays open with the bar, and once it is done the file can be shown in its folder or
 * started again.
 */
export const UpdaterDialog = memo(function UpdaterDialog() {
  const { status, install, run, reveal, dismiss } = useUpdater({
    // The dialog is the interruption, so it opens only for news; "up to date" is the About page's
    // sentence to say, and it says it when asked.
    silentWhenLatest: true,
  });
  const t = useT();

  const percent =
    status.kind === "downloading" && status.progress.total > 0
      ? Math.min(
          100,
          Math.round((status.progress.written / status.progress.total) * 100),
        )
      : 0;

  return (
    <Dialog open={status.kind !== "idle"} onOpenChange={(open) => !open && dismiss()}>
      <DialogContent className="sm:max-w-[420px]">
        {status.kind === "available" && (
          <>
            <DialogHeader>
              <DialogTitle>
                {t("updater.available", { version: status.version })}
              </DialogTitle>
              <DialogDescription>
                {t("updater.manualHint", { version: status.version })}
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="ghost" size="sm" onClick={dismiss}>
                {t("updater.later")}
              </Button>
              <Button size="sm" onClick={() => void install()}>
                {t("updater.downloadPackage")}
              </Button>
            </DialogFooter>
          </>
        )}

        {status.kind === "downloading" && (
          <>
            <DialogHeader>
              <DialogTitle>
                {t("updater.downloading", { version: status.version })}
              </DialogTitle>
              <DialogDescription>
                {status.progress.total > 0
                  ? t("updater.downloadingSize", {
                      done: formatSize(status.progress.written),
                      total: formatSize(status.progress.total),
                    })
                  : t("updater.downloadingUnknown")}
              </DialogDescription>
            </DialogHeader>
            <Progress
              value={status.progress.total > 0 ? percent : undefined}
              aria-label={t("updater.downloading", { version: status.version })}
            />
            <DialogFooter>
              <Button variant="ghost" size="sm" onClick={dismiss}>
                {t("updater.hide")}
              </Button>
            </DialogFooter>
          </>
        )}

        {status.kind === "ready" && (
          <>
            <DialogHeader>
              <DialogTitle>
                {t("updater.readyTitle", { version: status.version })}
              </DialogTitle>
              <DialogDescription>
                {status.installer.launched
                  ? t("updater.readyRunning")
                  : t("updater.readyManual")}
              </DialogDescription>
            </DialogHeader>
            <p className="font-mono text-[10.5px] break-all text-muted-foreground">
              {status.installer.path}
            </p>
            <DialogFooter>
              <Button variant="ghost" size="sm" onClick={() => void reveal()}>
                {t("updater.openFolder")}
              </Button>
              {status.installer.launched ? null : (
                <Button size="sm" onClick={() => void run()}>
                  {t("updater.runInstaller")}
                </Button>
              )}
            </DialogFooter>
          </>
        )}

        {status.kind === "error" && (
          <>
            <DialogHeader>
              <DialogTitle>{t("updater.failedTitle")}</DialogTitle>
              <DialogDescription className="font-mono text-[10.5px] break-all whitespace-pre-wrap">
                {t(status.message)}
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="ghost" size="sm" onClick={dismiss}>
                {t("updater.later")}
              </Button>
              <Button size="sm" onClick={() => void install()}>
                {t("updater.retry")}
              </Button>
            </DialogFooter>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
});
