/**
 * The folder an update's installer is saved into: the system Downloads folder, or the home directory
 * when there is none. Both are where a person goes looking for a file they just downloaded, which is
 * where the installer has to be for the click after this one to feel like a download.
 */
export async function updaterDownloadDir(): Promise<string> {
  const path = await import("@tauri-apps/api/path");
  try {
    return await path.downloadDir();
  } catch {
    return await path.homeDir();
  }
}
