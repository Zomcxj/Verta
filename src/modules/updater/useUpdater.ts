import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { useCallback, useEffect, useRef, useState } from "react";
import type { MessageKey } from "@/modules/i18n";
import { usePreferencesStore } from "@/modules/settings/preferences";

/**
 * The update check, as the About page and the update dialog use it.
 *
 * `app_update_check` answers the newest release (version, page, notes); `app_update_download` fetches
 * its installer into `updates` beside the executable; `app_update_install` runs it silently into the
 * directory this build runs from and then quits, and the installer starts the new build again.
 *
 * While `autoCheck` is on the hook checks on mount and then once per `updateCheckHours` (a preference,
 * six hours by default). The check is a small read against GitHub's API; the download is the only
 * large one, and only when a person clicks it.
 *
 * The network work is Rust's, in `app_update.rs`: the window's CSP has no `api.github.com` in
 * `connect-src`, so a `fetch` from this page is refused before it leaves, the logged-in `gh` is what
 * spends no anonymous quota on the check, and the mirrors the download falls back through belong
 * where the request is made.
 */

/** The shape `app_update_check` answers with (`UpdateCheck` in Rust, camelCase serialized). */
interface UpdateCheck {
  latestVersion: string | null;
  currentVersion: string;
  hasUpdate: boolean;
  releaseUrl: string;
  /** The release notes as written on GitHub; empty when the release has none. */
  body: string;
}

/** The shape `app_update_download` answers with: where the installer landed. */
export interface UpdateInstaller {
  path: string;
  version: string;
  /** The mirror that answered; empty for GitHub itself. */
  mirror: string;
}

/** One progress event of `app_update_download`. `total` is 0 when the server did not say. */
interface UpdateProgress {
  id: string;
  written: number;
  total: number;
}

const PROGRESS_EVENT = "verta://update-download";

/** How far the installer has come, as the bar reads it. */
export interface UpdaterProgress {
  written: number;
  /** 0 while the size is unknown, and the bar is then indeterminate. */
  total: number;
}

export type UpdaterStatus =
  | { kind: "idle" }
  | { kind: "checking" }
  | { kind: "uptodate"; version: string }
  | {
      kind: "available";
      version: string;
      releaseUrl: string;
      notes: string;
    }
  // The repository has published nothing: not a failure, and not "up to date" either.
  | { kind: "norelease" }
  | { kind: "downloading"; version: string; progress: UpdaterProgress }
  | { kind: "ready"; version: string; installer: UpdateInstaller }
  // The installer is running silently; the app is about to quit and the new build start itself.
  | { kind: "installing"; version: string }
  // A message key when the sentence is ours, and the text itself when it came from the network:
  // the lookup falls back to the key, so one field carries both (see `themeFiles.ts`).
  | { kind: "error"; message: MessageKey };

interface Options {
  /** Skip the throttle on automatic startup checks. */
  manual?: boolean;
}

interface HookOptions {
  /**
   * When false, the hook does not check by itself: the About page asks on a click. When true it
   * checks on mount and again every `updateCheckHours`.
   */
  autoCheck?: boolean;
  /**
   * Whether to stay quiet once the result is "up to date". The dialog wants that: it should not open
   * over the window to say there is nothing to say. The About page shows the answer it asked for.
   */
  silentWhenLatest?: boolean;
  /** Called when the check finds a newer release, whether or not the status shows it. */
  onAvailable?: (version: string) => void;
}

/** A name nothing else in this window will use, so the progress events of two downloads cannot mix. */
function downloadId(): string {
  return `update-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

/** `6` -> `6 * 60 * 60 * 1000`, kept in one place so the effect and its comment agree. */
function intervalMs(hours: number): number {
  return hours * 60 * 60 * 1000;
}

export function useUpdater({
  autoCheck = true,
  silentWhenLatest = false,
  onAvailable,
}: HookOptions = {}) {
  const [status, setStatus] = useState<UpdaterStatus>({ kind: "idle" });
  const updateCheckHours = usePreferencesStore((s) => s.updateCheckHours);
  // Read inside the callbacks rather than captured, so a mounted-late listener still sees the latest
  // choice; `onAvailable` is a prop of the caller and may be recreated on every render.
  const available = useRef(onAvailable);
  available.current = onAvailable;
  // The interval effect re-arms when this changes, and a check that was already running must not
  // clear the status a manual click set while it was out.
  const busy = useRef(false);

  const runCheck = useCallback(
    async ({ manual }: Options = {}) => {
      void manual;
      if (busy.current) return;
      busy.current = true;
      setStatus({ kind: "checking" });
      try {
        const check = await invoke<UpdateCheck>("app_update_check");
        if (!check.latestVersion) {
          // Nothing published. A repository with no release is a fact, not a broken connection, and
          // saying "check failed" over it sends people looking for a problem that is not there.
          setStatus({ kind: "norelease" });
        } else if (check.hasUpdate) {
          available.current?.(check.latestVersion);
          setStatus({
            kind: "available",
            version: check.latestVersion,
            releaseUrl: check.releaseUrl,
            notes: check.body,
          });
        } else if (silentWhenLatest) {
          setStatus({ kind: "idle" });
        } else {
          // A release older than this build is not news: say which version was found, so "up to date"
          // names a version rather than being a claim with nothing behind it.
          setStatus({ kind: "uptodate", version: check.latestVersion });
        }
      } catch (err) {
        setStatus({ kind: "error", message: String(err) as MessageKey });
      } finally {
        busy.current = false;
      }
    },
    [silentWhenLatest],
  );

  /** Fetches the installer of the release the check named. */
  const install = useCallback(async () => {
    if (status.kind !== "available") return;
    const version = status.version;
    const id = downloadId();
    let unlisten: UnlistenFn | undefined;
    try {
      // Listening before the download starts: the first chunks arrive while `invoke` is still out.
      unlisten = await listen<UpdateProgress>(PROGRESS_EVENT, (event) => {
        if (event.payload.id !== id) return;
        setStatus({
          kind: "downloading",
          version,
          progress: { written: event.payload.written, total: event.payload.total },
        });
      });
      setStatus({ kind: "downloading", version, progress: { written: 0, total: 0 } });
      // The directory is Rust's (`updates` inside the app's own folder); the frontend only names the
      // release, so there is no path for it to guess at.
      const installer = await invoke<UpdateInstaller>("app_update_download", {
        id,
        version,
      });
      setStatus({ kind: "ready", version, installer });
    } catch (err) {
      setStatus({ kind: "error", message: String(err) as MessageKey });
    } finally {
      unlisten?.();
    }
  }, [status]);

  /** Installs the downloaded installer silently into this app's own directory and quits. */
  const installNow = useCallback(async () => {
    if (status.kind !== "ready") return;
    const { path, version } = status.installer;
    setStatus({ kind: "installing", version });
    try {
      await invoke<void>("app_update_install", { path, version });
      // The process exits a moment after the reply; the installer starts the new build.
    } catch (err) {
      setStatus({ kind: "error", message: String(err) as MessageKey });
    }
  }, [status]);

  /** Shows the installer in its folder, for a person who would rather run it themselves. */
  const reveal = useCallback(async () => {
    if (status.kind !== "ready") return;
    await revealItemInDir(status.installer.path).catch(console.error);
  }, [status]);

  const dismiss = useCallback(() => {
    // A download in flight keeps its own status; closing the dialog does not cancel the fetch, so
    // reopening it shows the progress that is still coming.
    setStatus((current) =>
      current.kind === "downloading" ||
      current.kind === "ready" ||
      current.kind === "installing"
        ? current
        : { kind: "idle" },
    );
  }, []);

  // The automatic check: once when the app comes up, then every `updateCheckHours`. Changing the
  // interval in settings re-arms the timer at once rather than waiting for the old one to fire.
  useEffect(() => {
    if (!autoCheck) return;
    void runCheck();
    const timer = window.setInterval(
      () => void runCheck(),
      intervalMs(updateCheckHours),
    );
    return () => window.clearInterval(timer);
  }, [autoCheck, runCheck, updateCheckHours]);

  return { status, check: runCheck, install, installNow, reveal, dismiss };
}
