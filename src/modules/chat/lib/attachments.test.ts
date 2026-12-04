import { describe, expect, it } from "vitest";
import { droppedFiles, nameOf } from "./attachments";

describe("nameOf", () => {
  it("takes the last segment of either separator", () => {
    expect(nameOf("D:/work/spec.pdf")).toBe("spec.pdf");
    expect(nameOf("D:\\work\\spec.pdf")).toBe("spec.pdf");
    expect(nameOf("/home/me/笔记.md")).toBe("笔记.md");
    expect(nameOf("bare.txt")).toBe("bare.txt");
  });
});

describe("droppedFiles", () => {
  it("carries each dropped path with the name it ends in", () => {
    const picked = droppedFiles(["D:/work/a.png", "D:/work/notes.md"]);
    expect(picked).toEqual([
      { path: "D:/work/a.png", name: "a.png" },
      { path: "D:/work/notes.md", name: "notes.md" },
    ]);
  });

  it("drops nothing when nothing was dropped", () => {
    expect(droppedFiles([])).toEqual([]);
  });
});
