import { describe, expect, it } from "vitest";
import { type MessageKey, translate } from "@/modules/i18n";
import { searchSettings } from "./settingsSearch";

const zh = (key: MessageKey) => translate("zh", key);
const en = (key: MessageKey) => translate("en", key);

describe("searchSettings", () => {
  it("returns nothing for a blank query", () => {
    expect(searchSettings("", en)).toEqual([]);
    expect(searchSettings("   ", en)).toEqual([]);
  });

  it("finds a setting by its label in either language", () => {
    expect(searchSettings("scrollback", en).map((i) => i.id)).toContain(
      "settings.scrollback.title",
    );
    expect(searchSettings("回滚", zh).map((i) => i.id)).toContain(
      "settings.scrollback.title",
    );
    expect(searchSettings("界面语言", zh).map((i) => i.id)).toContain(
      "settings.language.title",
    );
  });

  it("finds a setting by words in its description", () => {
    // "回滚" is the title; "行数" only appears in its description.
    expect(searchSettings("行数", zh).map((i) => i.id)).toContain(
      "settings.scrollback.title",
    );
  });

  it("matches words in any order and needs all of them", () => {
    const found = searchSettings("font size", en);
    expect(found.length).toBeGreaterThan(0);
    expect(searchSettings("zzz size", en)).toEqual([]);
  });

  it("ranks a label match above a description match", () => {
    const found = searchSettings("cursor", en);
    expect(found[0]?.id).toBe("settings.cursorStyle.title");
  });

  it("lets the page itself be found by name", () => {
    const pages = searchSettings("themes", en).map((i) => i.id);
    expect(pages).toContain("themes");
  });

  it("caps the number of results", () => {
    expect(searchSettings("a", en, 3).length).toBeLessThanOrEqual(3);
  });
});
