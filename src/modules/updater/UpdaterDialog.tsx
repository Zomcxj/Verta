import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useT } from "@/modules/i18n";
import { memo } from "react";
import { UpdateActions } from "./UpdateActions";
import { useUpdater } from "./useUpdater";

/**
 * "A newer release exists", with its notes and the way to it.
 *
 * The dialog opens by itself when the automatic check finds a release (every `updateCheckHours`, six
 * by default), and shows the release notes GitHub carries for it. The button downloads the installer
 * through the mirrors in `app_update.rs`; once it is on disk, installing runs it silently into this
 * app's own directory and the installer starts the new build again.
 */
export const UpdaterDialog = memo(function UpdaterDialog() {
  const updater = useUpdater({
    // The dialog is the interruption, so it opens only for news; "up to date" is the About page's
    // sentence to say, and it says it when asked.
    silentWhenLatest: true,
  });
  const { status, dismiss } = updater;
  const t = useT();

  const open =
    status.kind === "available" ||
    status.kind === "downloading" ||
    status.kind === "ready" ||
    status.kind === "installing" ||
    status.kind === "error";

  const version =
    status.kind === "available" ||
    status.kind === "downloading" ||
    status.kind === "ready" ||
    status.kind === "installing"
      ? status.version
      : null;

  return (
    <Dialog open={open} onOpenChange={(next) => !next && dismiss()}>
      <DialogContent className="sm:max-w-[460px]">
        <DialogHeader>
          <DialogTitle>
            {version
              ? t("updater.available", { version })
              : t("updater.failedTitle")}
          </DialogTitle>
          {version && status.kind === "available" && (
            <DialogDescription>
              {t("updater.manualHint", { version })}
            </DialogDescription>
          )}
          {status.kind === "downloading" && (
            <DialogDescription>
              {t("updater.downloading", { version: status.version })}
            </DialogDescription>
          )}
        </DialogHeader>
        <UpdateActions updater={updater} />
      </DialogContent>
    </Dialog>
  );
});
