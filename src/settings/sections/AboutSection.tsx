import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useT } from "@/modules/i18n";
import { UpdateActions, useUpdater } from "@/modules/updater";
import { usePreferencesStore } from "@/modules/settings/preferences";
import {
  setUpdateCheckHours,
  UPDATE_CHECK_HOURS,
  type UpdateCheckHours,
} from "@/modules/settings/store";
import { GithubIcon, Globe02Icon } from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { getName, getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { arch, platform } from "@tauri-apps/plugin-os";
import { useEffect, useState } from "react";
import { SectionHeader } from "../components/SectionHeader";
import { SettingRow } from "../components/SettingRow";

/**
 * Your repo URL and website. When empty, the "source / website" row and the "report an
 * issue" button on the About page are hidden; just fill the URLs in here on release.
 */
const REPO_URL = "https://github.com/Zomcxj/Verta";
const WEBSITE = "";

const PLATFORM_LABEL: Record<string, string> = {
  macos: "macOS",
  windows: "Windows",
  linux: "Linux",
  ios: "iOS",
  android: "Android",
  freebsd: "FreeBSD",
};

export function AboutSection() {
  const t = useT();
  const [version, setVersion] = useState("");
  const [name, setName] = useState("Verta");
  const [build, setBuild] = useState("");
  const updater = useUpdater({ autoCheck: false });
  const { status, check } = updater;
  const updateCheckHours = usePreferencesStore((s) => s.updateCheckHours);
  const checking = status.kind === "checking";
  const busy =
    status.kind === "downloading" ||
    status.kind === "ready" ||
    status.kind === "installing";
  const checkLabel =
    status.kind === "error"
      ? t("settings.about.update.failed")
      : checking
        ? t("settings.about.update.checking")
        : t("settings.about.update.check");

  useEffect(() => {
    void getVersion().then(setVersion);
    void getName().then(setName);
    try {
      const p = platform();
      const a = arch();
      const platformLabel = PLATFORM_LABEL[p] ?? p;
      setBuild(`${platformLabel} · ${a}`);
    } catch {
      setBuild("");
    }
  }, []);

  return (
    <div className="flex flex-col gap-6">
      <SectionHeader title={t("settings.about.title")} description="" />

      <div className="flex items-center gap-4 rounded-xl border border-border/60 bg-card/60 p-5">
        <img src="/logo.png" alt="" className="size-12" draggable={false} />
        <div className="flex min-w-0 flex-col">
          <span className="text-[15px] font-semibold tracking-tight">
            {name}
          </span>
          <span className="text-[11px] text-muted-foreground">
            {t("settings.about.tagline")}
          </span>
          <span className="mt-1 font-mono text-[11px] text-muted-foreground">
            v{version || "—"}
          </span>
        </div>
      </div>

      <dl className="grid grid-cols-[110px_1fr] gap-y-2.5 text-[12px]">
        <dt className="text-muted-foreground">{t("settings.about.build")}</dt>
        <dd className="font-mono text-[11.5px]">
          {build ? `${build} · v${version}` : `v${version}`}
        </dd>

        <dt className="text-muted-foreground">
          {t("settings.about.bundleId")}
        </dt>
        <dd className="font-mono text-[11.5px]">app.verta</dd>

        <dt className="text-muted-foreground">{t("settings.about.license")}</dt>
        <dd>Apache 2.0</dd>

        {REPO_URL ? (
          <>
            <dt className="text-muted-foreground">
              {t("settings.about.source")}
            </dt>
            <dd>
              <button
                type="button"
                onClick={() => void openUrl(REPO_URL)}
                className="inline-flex items-center gap-1.5 rounded-md text-[12px] underline-offset-2 hover:text-foreground hover:underline"
              >
                <HugeiconsIcon icon={GithubIcon} size={12} strokeWidth={1.75} />
                {REPO_URL}
              </button>
            </dd>
          </>
        ) : null}
        {WEBSITE ? (
          <>
            <dt className="text-muted-foreground">
              {t("settings.about.website")}
            </dt>
            <dd>
              <button
                type="button"
                onClick={() => void openUrl(WEBSITE)}
                className="inline-flex items-center gap-1.5 rounded-md text-[12px] underline-offset-2 hover:text-foreground hover:underline"
              >
                <HugeiconsIcon
                  icon={Globe02Icon}
                  size={12}
                  strokeWidth={1.75}
                />
                {WEBSITE}
              </button>
            </dd>
          </>
        ) : null}
      </dl>

      <div className="flex flex-col gap-3">
        <SettingRow
          title={t("settings.about.update.autoCheck")}
          description={t("settings.about.update.autoCheckHint")}
        >
          <Select
            value={String(updateCheckHours)}
            onValueChange={(value) =>
              void setUpdateCheckHours(Number(value) as UpdateCheckHours)
            }
          >
            <SelectTrigger size="sm" className="h-8 w-32 text-[12px]">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {UPDATE_CHECK_HOURS.map((hours) => (
                <SelectItem
                  key={hours}
                  value={String(hours)}
                  className="text-[12px]"
                >
                  {t("settings.about.update.everyHours", { hours })}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </SettingRow>

        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            onClick={() => void check({ manual: true })}
            disabled={checking || busy}
          >
            {checkLabel}
          </Button>
          {REPO_URL ? (
            <>
              <Button
                variant="outline"
                size="sm"
                onClick={() => void openUrl(REPO_URL)}
                className="gap-1.5"
              >
                <HugeiconsIcon icon={GithubIcon} size={12} strokeWidth={1.75} />
                {t("settings.about.github")}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => void openUrl(`${REPO_URL}/issues/new`)}
              >
                {t("settings.about.issue")}
              </Button>
            </>
          ) : null}
        </div>

        <UpdateActions updater={updater} />

        {status.kind === "uptodate" && (
          <p className="text-[11px] text-muted-foreground">
            {t("settings.about.update.onVersion", { version: status.version })}
          </p>
        )}
        {status.kind === "norelease" && (
          <p className="text-[11px] text-muted-foreground">
            {t("settings.about.update.noRelease")}
          </p>
        )}
      </div>
    </div>
  );
}
