import { describe, expect, it } from "vitest";
import { escapeForShell, relativePath } from "./contextActions";

describe("relativePath", () => {
  it("returns '.' when the path is the root itself", () => {
    expect(relativePath("/a/b", "/a/b")).toBe(".");
  });

  it("strips the root prefix for a descendant path", () => {
    expect(relativePath("/a/b", "/a/b/c/d")).toBe("c/d");
  });

  it("does not relativize a sibling that only shares the root prefix", () => {
    expect(relativePath("/a/b", "/a/bc/d")).toBe("/a/bc/d");
  });

  it("returns an unrelated path unchanged", () => {
    expect(relativePath("/a/b", "/x/y")).toBe("/x/y");
  });
});

describe("escapeForShell", () => {
  it.each([
    "$(Get-Date).txt",
    "$variable.txt",
    "tick`name.txt",
    "with space.txt",
    "it's.txt",
  ])("quotes PowerShell %s as a literal", (name) => {
    const path = `C:\\Downloads\\${name}`;
    expect(escapeForShell(path, true)).toBe(`'${path.replace(/'/g, "''")}'`);
  });

  it("leaves a plain Windows path unquoted", () => {
    expect(escapeForShell("C:\\Users\\me\\a.txt", true)).toBe(
      "C:\\Users\\me\\a.txt",
    );
  });

  it("escapes POSIX shell syntax with backslashes", () => {
    expect(escapeForShell("/tmp/My Folder/a$b.txt", false)).toBe(
      "/tmp/My\\ Folder/a\\$b.txt",
    );
  });

  it("leaves a clean POSIX path unquoted", () => {
    expect(escapeForShell("/tmp/a/b.txt", false)).toBe("/tmp/a/b.txt");
  });
});
