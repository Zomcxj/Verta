import fs from "node:fs";
import path from "node:path";
import { describe, expect, it, vi } from "vitest";

/**
 * Wiring assertions for the preview's live reload. The hook is a React effect
 * over Tauri IPC, and this suite runs in the node environment with no DOM, so
 * the behaviour that is not pure (which watch, which event, which re-read) is
 * pinned by reading the source the way the other wiring tests do.
 */

const root = path.resolve(__dirname, "..", "..", "..");
const read = (rel: string) => fs.readFileSync(path.join(root, rel), "utf8");

describe("useMarkdownDocument", () => {
  const source = read("src/modules/markdown/useMarkdownDocument.ts");

  it("watches the file's directory and the file itself while mounted", () => {
    expect(source).toContain("watchAdd([dir], [path])");
    expect(source).toContain("watchRemove([dir], [path])");
    expect(source).toContain("parentDir(path)");
  });

  it("re-reads on a file-system change that names the file", () => {
    expect(source).toContain("listenFsChanged((paths) =>");
    expect(source).toContain("if (matches(paths)) onTouched()");
    expect(source).toContain('"fs:file-written"');
    expect(source).toContain('invoke<ReadResult>("fs_read_file"');
  });

  it("coalesces a burst of events into one reload", () => {
    expect(source).toContain("createCoalescer(read)");
    expect(source).toContain("coalescer.poke()");
  });

  it("keeps the last good text when a reload fails", () => {
    expect(source).toContain('prev.kind === "loading"');
  });

  it("does not re-render when the content is unchanged", () => {
    expect(source).toContain("prev.content === next.content");
  });

  it("pins the matcher to both the tab's spelling and the canonical path", () => {
    expect(source).toContain("fs_canonicalize");
    expect(source).toContain("touchesPath(paths, canonical)");
  });
});

describe("MarkdownPreviewPane", () => {
  const source = read("src/modules/markdown/MarkdownPreviewPane.tsx");

  it("reads through the live document hook", () => {
    expect(source).toContain("useMarkdownDocument(path, visible)");
    expect(source).not.toContain("fs_read_file");
  });

  it("restores the scroll position after the content is replaced", () => {
    expect(source).toContain("scrollTopRef");
    expect(source).toContain("el.scrollTop = scrollTopRef.current");
  });
});

describe("live reload", () => {
  it("loads as a module", async () => {
    vi.resetModules();
    const mod = await import("./lib/liveReload");
    expect(typeof mod.createCoalescer).toBe("function");
    expect(typeof mod.touchesPath).toBe("function");
  });
});
