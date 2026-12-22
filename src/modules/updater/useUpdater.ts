import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { useCallback, useEffect, useRef, useState } from "react";
import type { MessageKey } from "@/modules/i18n";
import { updaterDownloadDir } from "./downloadDir";

/**
 * The update check, as the About page and the update dialog use it.
 *
 * This asks the application's own command (`app_update_check`) what the newest release is, and
 * `app_update_download` fetches its installer into the download folder. It does not replace the
 * running program: there is no signing key for this project (`bundle.createUpdaterArtifacts` is
 * false), so the installer is a file Windows' own prompt offers to run.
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
}

/** The shape `app_update_download` answers with, and what the dialog has when the install begins. */
export interface UpdateInstaller {
  path: string;
  version: string;
  /** The mirror that answered; empty for GitHub itself. */
  mirror: string;
  /** The installer was started and Windows' prompt is up, so the dialog offers no button to start it. */
  launched: boolean;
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
  | { kind: "available"; version: string; releaseUrl: string }
  // The repository has published nothing: not a failure, and not "up to date" either.
  | { kind: "norelease" }
  | { kind: "downloading"; version: string; progress: UpdaterProgress }
  | { kind: "ready"; version: string; installer: UpdateInstaller }
  // A message key when the sentence is ours, and the text itself when it came from the network:
  // the lookup falls back to the key, so one field carries both (see `themeFiles.ts`).
  | { kind: "error"; message: MessageKey };

interface Options {
  /** Skip the throttle on automatic startup checks. */
  manual?: boolean;
}

interface HookOptions {
  /** When false, the hook does not run an automatic check on mount. */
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

export function useUpdater({
  autoCheck = true,
  silentWhenLatest = false,
  onAvailable,
}: HookOptions = {}) {
  const [status, setStatus] = useState<UpdaterStatus>({ kind: "idle" });
  // Read inside the callbacks rather than captured, so a mounted-late listener still sees the latest
  // choice; `onAvailable` is a prop of the caller and may be recreated on every render.
  const available = useRef(onAvailable);
  available.current = onAvailable;

  const runCheck = useCallback(
    async ({ manual }: Options = {}) => {
      void manual;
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
      const dir = await updaterDownloadDir();
      const installer = await invoke<UpdateInstaller>("app_update_download", {
        id,
        version,
        dir,
      });
      setStatus({ kind: "ready", version, installer });
    } catch (err) {
      // The row that offered the download stays, so a failed attempt is one click from the next.
      setStatus({ kind: "error", message: String(err) as MessageKey });
    } finally {
      unlisten?.();
    }
  }, [status]);

  /** Starts the downloaded installer again, for a person who declined Windows' prompt. */
  const run = useCallback(async () => {
    if (status.kind !== "ready") return;
    const { path, version } = status.installer;
    const started = await invoke<boolean>("app_update_run", { path, version });
    setStatus((current) =>
      current.kind === "ready"
        ? { ...current, installer: { ...current.installer, launched: started } }
        : current,
    );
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
      current.kind === "downloading" || current.kind === "ready" ? current : { kind: "idle" },
    );
  }, []);

  useEffect(() => {
    if (!autoCheck) return;
    void runCheck();
  }, [autoCheck, runCheck]);

  return { status, check: runCheck, install, run, reveal, dismiss };
}
