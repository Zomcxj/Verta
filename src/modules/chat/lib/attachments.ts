/**
 * Attaching files to a message.
 *
 * Three ways in, because that is how a reader actually has a file: the system's picker, a paste
 * from the clipboard, and a drop onto the box. All three end in a path, and Rust is what decides
 * whether that path can travel - a video picked by mistake must be refused with a sentence, not
 * discovered halfway through a turn.
 */

/** What a dropped or pasted file has to look like before it is worth asking Rust about. */
export type PickedFile = {
  path: string;
  name: string;
};

/** The dialog's own file filter, matching what `attachment::classify` accepts. */
const FILTERS = [
  {
    name: "Images, PDFs and text",
    extensions: [
      "png",
      "jpg",
      "jpeg",
      "gif",
      "webp",
      "pdf",
      "txt",
      "md",
      "markdown",
      "csv",
      "tsv",
      "json",
      "yaml",
      "yml",
      "toml",
      "xml",
      "html",
      "htm",
      "css",
      "js",
      "mjs",
      "cjs",
      "ts",
      "tsx",
      "rs",
      "py",
      "go",
      "java",
      "kt",
      "c",
      "h",
      "cc",
      "cpp",
      "hpp",
      "sh",
      "bash",
      "zsh",
      "ps1",
      "sql",
      "log",
      "ini",
      "cfg",
      "conf",
    ],
  },
];

/**
 * Let the reader pick files with the system dialog.
 *
 * The dialog plugin loads on demand, the way the project picker does, so it stays out of the
 * startup graph. A cancelled dialog is an empty list, not an error.
 */
export async function pickFiles(title: string): Promise<PickedFile[]> {
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({
    multiple: true,
    directory: false,
    title,
    filters: FILTERS,
  });
  if (picked === null) return [];
  const paths = Array.isArray(picked) ? picked : [picked];
  return paths.map((path) => ({ path, name: nameOf(path) }));
}

/**
 * The files a paste carried.
 *
 * A screenshot arrives as a `File` with no path on disk, so it is written to the paste directory
 * first - the same one a terminal paste uses, so there is one place to clear. A copied file
 * arrives with its path, and needs no writing.
 */
export async function pastedFiles(
  clipboard: DataTransfer | null,
): Promise<PickedFile[]> {
  if (clipboard === null) return [];
  const out: PickedFile[] = [];
  for (const item of Array.from(clipboard.files)) {
    const path = pathOf(item);
    if (path !== null) {
      out.push({ path, name: item.name });
      continue;
    }
    // A clipboard image has no path: it only exists in memory, and the far side needs a file.
    const written = await writeClipboardImage();
    if (written !== null) out.push(written);
  }
  return out;
}

/** A file dragged from the OS, as the webview reports it. */
export function droppedFiles(paths: string[]): PickedFile[] {
  return paths.map((path) => ({ path, name: nameOf(path) }));
}

/** The name a path ends with, on either separator. */
export function nameOf(path: string): string {
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return cut >= 0 ? path.slice(cut + 1) : path;
}

/**
 * The on-disk path of a pasted file, when the webview knows one.
 *
 * Tauri's webview reports a copied file as a `File` whose name is its absolute path on Windows,
 * and as a `file://` URI elsewhere. A clipboard image has neither, which is how the two are told
 * apart.
 */
function pathOf(file: File): string | null {
  const name = file.name;
  if (name === "" || name === "image.png" || name === "blob") return null;
  if (/^[a-zA-Z]:[\\/]/.test(name) || name.startsWith("/")) return name;
  if (name.startsWith("file://")) return decodeURIComponent(name.slice(7));
  return null;
}

/** A clipboard image, written to disk by the same command the terminal paste uses. */
async function writeClipboardImage(): Promise<PickedFile | null> {
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    const path = await invoke<string | null>("clipboard_image_path");
    return path === null ? null : { path, name: nameOf(path) };
  } catch {
    // A clipboard without an image, or a webview that will not answer: nothing to attach.
    return null;
  }
}
