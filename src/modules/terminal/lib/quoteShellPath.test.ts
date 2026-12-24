import { describe, expect, it, vi } from "vitest";

vi.mock("@/lib/platform", () => ({ IS_WINDOWS: false }));

import { quoteShellArg } from "@/lib/shellQuote";
import { formatDroppedPaths, quoteShellPath } from "./quoteShellPath";

describe("quoteShellPath", () => {
  it("passes a clean path through unquoted so apps can resolve it", () => {
    expect(quoteShellPath("/Users/me/img.png")).toBe("/Users/me/img.png");
  });

  it("quotes a path containing spaces", () => {
    expect(quoteShellPath("/Users/me/My Photos/a.png")).toBe(
      "'/Users/me/My Photos/a.png'",
    );
  });

  it("escapes single quotes inside the path", () => {
    expect(quoteShellPath("/tmp/it's a file")).toBe(`'/tmp/it'\\''s a file'`);
  });

  it("leaves a clean Windows drive path unquoted", () => {
    expect(quoteShellPath("C:\\Users\\me\\img.png", true)).toBe(
      "C:\\Users\\me\\img.png",
    );
  });

  it("quotes a path with shell metacharacters", () => {
    expect(quoteShellPath("/tmp/$(whoami).png")).toBe("'/tmp/$(whoami).png'");
  });

  it("joins multiple paths with a trailing space", () => {
    expect(formatDroppedPaths(["/a/b.png", "/c/d.png"])).toBe(
      "/a/b.png /c/d.png ",
    );
  });

  it.each([
    "$(Get-Date).txt",
    "$variable.txt",
    "tick`name.txt",
    "with space.txt",
    "it's.txt",
  ])("keeps PowerShell %s literal", (name) => {
    const path = `C:\\Downloads\\${name}`;
    expect(quoteShellPath(path, true)).toBe(quoteShellArg(path, true));
  });
});
