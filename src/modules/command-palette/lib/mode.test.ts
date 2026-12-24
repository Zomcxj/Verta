import { describe, expect, it } from "vitest";
import { MODE_HINTS, parseQuery } from "./mode";

describe("parseQuery", () => {
  it("defaults to commands mode with a trimmed term", () => {
    expect(parseQuery("  foo ")).toEqual({
      mode: "commands",
      term: "foo",
      raw: "  foo ",
    });
  });

  it("routes > to command history", () => {
    expect(parseQuery(">git")).toMatchObject({ mode: "history", term: "git" });
  });

  it("routes # to content search", () => {
    expect(parseQuery("# useState")).toMatchObject({
      mode: "content",
      term: "useState",
    });
  });

  it("routes ? to help", () => {
    expect(parseQuery("?")).toMatchObject({ mode: "help", term: "" });
  });

  it("routes / to file search from the commands palette", () => {
    expect(parseQuery("/app.tsx")).toMatchObject({
      mode: "files",
      term: "app.tsx",
    });
  });
});

describe("parseQuery with a files base", () => {
  it("treats a bare query as a file name", () => {
    expect(parseQuery("app.tsx", "files")).toMatchObject({
      mode: "files",
      term: "app.tsx",
    });
  });

  it("still lets a sigil switch to another mode", () => {
    expect(parseQuery("#useState", "files")).toMatchObject({
      mode: "content",
      term: "useState",
    });
    expect(parseQuery(">git", "files")).toMatchObject({
      mode: "history",
      term: "git",
    });
  });

  it("does not treat a leading slash as a sigil there", () => {
    expect(parseQuery("/src/app.tsx", "files")).toMatchObject({
      mode: "files",
      term: "/src/app.tsx",
    });
  });
});

describe("MODE_HINTS", () => {
  it("offers the file hint only where a bare query is not already files", () => {
    const files = MODE_HINTS.find((h) => h.sigil === "/");
    expect(files?.bases).toEqual(["commands"]);
    const content = MODE_HINTS.find((h) => h.sigil === "#");
    expect(content?.bases).toContain("files");
  });
});
