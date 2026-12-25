import { useT } from "@/modules/i18n";
import { openSettingsWindow } from "@/modules/settings/openSettingsWindow";
import { memo, useEffect, useRef } from "react";
import { toast } from "sonner";
import { useUpdater } from "./useUpdater";

/**
 * The notice that a newer release exists, in the main window.
 *
 * A toast rather than a dialog: the update is read and taken in one place - Settings -> About, which
 * holds the notes, the download and the silent install - so the notice only has to say that there is
 * one and take the person there. Clicking it opens the settings window on that tab.
 *
 * It checks at startup and then every `updateCheckHours` (the preference the About page sets), and
 * names each version once: a check that finds the same release again does not raise a second toast.
 */
export const UpdateNotice = memo(function UpdateNotice() {
  const { status } = useUpdater({ silentWhenLatest: true });
  const t = useT();
  const announced = useRef<string | null>(null);

  useEffect(() => {
    if (status.kind !== "available") return;
    const version = status.version;
    if (announced.current === version) return;
    announced.current = version;
    const id = `update-${version}`;
    toast.custom(
      () => (
        <button
          type="button"
          onClick={() => {
            toast.dismiss(id);
            void openSettingsWindow("about");
          }}
          className="flex w-full cursor-pointer flex-col gap-0.5 rounded-lg border border-border bg-popover px-3 py-2.5 text-left text-popover-foreground shadow-lg transition-colors hover:bg-accent"
        >
          <span className="text-[12.5px] font-medium">
            {t("updater.available", { version })}
          </span>
          <span className="text-[11px] text-muted-foreground">
            {t("updater.noticeHint")}
          </span>
        </button>
      ),
      { id, duration: Number.POSITIVE_INFINITY },
    );
  }, [status, t]);

  return null;
});
