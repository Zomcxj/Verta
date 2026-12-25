import { existsSync, readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FALLBACK_CHAIN, resolveFontFamily } from "./fonts";

// Read the chain from the module instead of copying it: the CJK tail is part of
// the contract, and a copy here would let the two drift apart silently.
const FALLBACK = FALLBACK_CHAIN;

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("terminal font availability", () => {
  it("does not accept an absent font when FontFaceSet.check returns true", async () => {
    const context = {
      font: "",
      measureText: () => ({
        width:
          context.font.endsWith("serif") && !context.font.endsWith("monospace")
            ? 110
            : 100,
      }),
    };
    vi.stubGlobal("document", {
      fonts: { check: () => true },
      createElement: () => ({ getContext: () => context }),
    });
    const { detectMonoFontFamily } = await import("./fonts");
    expect(detectMonoFontFamily()).toBe(FALLBACK);
  });

  it("finds an installed later candidate and caches its measurements", async () => {
    const context = {
      font: "",
      measureText: vi.fn(() => ({
        width: context.font.includes('"Hack Nerd Font"')
          ? 130
          : context.font.endsWith(", serif") || context.font === "16px serif"
            ? 110
            : 100,
      })),
    };
    vi.stubGlobal("document", {
      createElement: () => ({ getContext: () => context }),
    });
    const { detectMonoFontFamily } = await import("./fonts");
    expect(detectMonoFontFamily()).toBe(`"Hack Nerd Font", ${FALLBACK}`);
    const calls = context.measureText.mock.calls.length;
    detectMonoFontFamily();
    expect(context.measureText).toHaveBeenCalledTimes(calls);
  });

  it("loads text fonts before canvas rasterization, only once per window", async () => {
    const load = vi.fn(async (_spec: string, _text?: string) => []);
    vi.stubGlobal("document", { fonts: { load } });
    const { ensureMonoFontsLoaded } = await import("./fonts");
    const first = ensureMonoFontsLoaded();
    expect(ensureMonoFontsLoaded()).toBe(first);
    await first;
    // Both weights in both styles: the terminal bakes a rasterised glyph into its atlas, so a face
    // that arrives late leaves the browser's sheared stand-in in the picture.
    expect(load).toHaveBeenCalledWith('400 14px "JetBrains Mono"');
    expect(load).toHaveBeenCalledWith('700 14px "JetBrains Mono"');
    expect(load).toHaveBeenCalledWith('italic 400 14px "JetBrains Mono"');
    expect(load).toHaveBeenCalledWith('italic 700 14px "JetBrains Mono"');
    // The bundled symbol face too, or the first terminal bakes missing-glyph boxes into its atlas.
    // Asked for with private-use samples so the fetch is actually started: `FontFaceSet.load`
    // with no text asks for a space, which is outside the face's `unicode-range`.
    expect(load).toHaveBeenCalledWith(
      '400 14px "Verta Terminal Symbols"',
      "\ue0a0\ue0c0\ue718\uf07b\ue0a0",
    );
    expect(load).toHaveBeenCalledTimes(5);
    expect(
      load.mock.calls.filter(([spec]) => spec.includes("italic")).length,
    ).toBe(2);
  });
});

describe("resolveFontFamily", () => {
  it("quotes a bare family and appends the mono fallback", () => {
    expect(resolveFontFamily("JetBrainsMono Nerd Font")).toBe(
      `"JetBrainsMono Nerd Font", ${FALLBACK}`,
    );
  });

  it("does not double-quote an already-quoted family", () => {
    expect(resolveFontFamily('"Fira Code"')).toBe(`"Fira Code", ${FALLBACK}`);
  });

  it("passes a comma-separated stack through and still appends fallback", () => {
    expect(resolveFontFamily("Foo, Bar")).toBe(`Foo, Bar, ${FALLBACK}`);
  });

  it("strips stray internal quotes to avoid a malformed token", () => {
    expect(resolveFontFamily('Foo"Bar')).toBe(`"FooBar", ${FALLBACK}`);
  });

  it("keeps an apostrophe inside a family name", () => {
    expect(resolveFontFamily("Foo's Mono")).toBe(`"Foo's Mono", ${FALLBACK}`);
  });

  it("keeps a trailing apostrophe that is part of the name", () => {
    expect(resolveFontFamily("Designers'")).toBe(`"Designers'", ${FALLBACK}`);
  });

  it("strips quotes surrounding a pasted family name", () => {
    expect(resolveFontFamily("'Fira Code'")).toBe(`"Fira Code", ${FALLBACK}`);
  });

  it("trims surrounding whitespace before quoting", () => {
    expect(resolveFontFamily("  Hack Nerd Font  ")).toBe(
      `"Hack Nerd Font", ${FALLBACK}`,
    );
  });

  it("falls back to the mono chain for empty input", () => {
    expect(resolveFontFamily("")).toBe(FALLBACK);
    expect(resolveFontFamily("   ")).toBe(FALLBACK);
  });
});

describe("the CJK tail", () => {
  // The fonts people pick for code carry no Han glyphs. Without a CJK entry the
  // browser's own fallback takes over, and then changing the font moves the
  // Latin text while the Chinese stays where it was: the complaint this chain
  // exists to answer.
  it("names Han faces after the Latin ones, for every stack we build", () => {
    for (const stack of [
      resolveFontFamily("Cascadia Mono"),
      resolveFontFamily(""),
    ]) {
      expect(stack).toContain("Microsoft YaHei");
      expect(stack).toContain("PingFang SC");
      expect(stack).toContain("Noto Sans CJK SC");
      // Still ends in the generic family, so an unusual character has somewhere to go.
      expect(stack.trimEnd().endsWith("monospace")).toBe(true);
    }
  });

  it("puts the Latin pick before the CJK faces, so Latin keeps its font", () => {
    const stack = resolveFontFamily("Cascadia Mono");
    expect(stack.indexOf("Cascadia Mono")).toBeLessThan(
      stack.indexOf("Microsoft YaHei"),
    );
  });
});

describe("resolveFontStack", () => {
  /** Makes detection settle on Hack Nerd Font, using the same stub as the block above. */
  const stubDetection = async () => {
    const context = {
      font: "",
      measureText: vi.fn(() => ({
        width: context.font.includes('"Hack Nerd Font"')
          ? 130
          : context.font.endsWith(", serif") || context.font === "16px serif"
            ? 110
            : 100,
      })),
    };
    vi.stubGlobal("document", {
      createElement: () => ({ getContext: () => context }),
    });
    const mod = await import("./fonts");
    expect(mod.detectMonoFontFamily()).toBe(`"Hack Nerd Font", ${FALLBACK}`);
    return mod;
  };

  it("没选字体时与老行为一致：检测到的 Nerd Font 一把抓", async () => {
    const { resolveFontStack } = await stubDetection();
    expect(resolveFontStack("")).toBe(`"Hack Nerd Font", ${FALLBACK}`);
  });

  it("选了字体：它在前，检测到的 Nerd Font 跟在后面兜图标", async () => {
    const { resolveFontStack } = await stubDetection();
    expect(resolveFontStack("Cascadia Code")).toBe(
      `"Cascadia Code", "Hack Nerd Font", ${FALLBACK}`,
    );
  });

  it("选的正好是检测到的那个字体时不重复", async () => {
    const { resolveFontStack } = await stubDetection();
    expect(resolveFontStack("hack nerd font")).toBe(
      `"hack nerd font", ${FALLBACK}`,
    );
  });

  it("拿别人给的一整串栈时原样放在最前", async () => {
    const { resolveFontStack } = await stubDetection();
    expect(resolveFontStack("Foo, Bar")).toBe(
      `Foo, Bar, "Hack Nerd Font", ${FALLBACK}`,
    );
  });

  it("本机没有任何候选 Nerd Font 时只有选中项 + 兜底链", async () => {
    // An absent font measures the same as both fallbacks, so detection should come up empty.
    const context = {
      font: "",
      measureText: vi.fn(() => ({
        width:
          context.font.endsWith("serif") && !context.font.endsWith("monospace")
            ? 110
            : 100,
      })),
    };
    vi.stubGlobal("document", {
      createElement: () => ({ getContext: () => context }),
    });
    const { resolveFontStack } = await import("./fonts");
    expect(resolveFontStack("Consolas")).toBe(`"Consolas", ${FALLBACK}`);
    expect(resolveFontStack("")).toBe(FALLBACK);
  });
});

describe("the JetBrains Mono faces the app asks for", () => {
  /**
   * The renderer composes `${italic ? "italic " : ""}${bold ? "700" : weight}`, and the glyph atlas
   * keys a cell on bold and italic independently, so these four are four states the terminal really
   * draws. A stylesheet that ships only the upright pair leaves the browser to shear the upright
   * outline for the other two, which is a different typeface rather than a missing nicety.
   */
  it("declares both weights in both styles, for both subsets", () => {
    const css = readFileSync(
      new URL("../styles/fonts.css", import.meta.url),
      "utf8",
    );
    const faces = [...css.matchAll(/@font-face\s*\{([^}]*)\}/g)].map(
      (match) => match[1],
    );
    const jetbrains = faces.filter((face) => face.includes("'JetBrains Mono'"));
    const declared = jetbrains.map((face) => {
      const style = /font-style:\s*([a-z]+)/.exec(face)?.[1];
      const weight = /font-weight:\s*(\d+)/.exec(face)?.[1];
      const subset = /jetbrains-mono-([a-z]+)-\d+-\w+\.woff2/.exec(face)?.[1];
      return { style, weight, subset };
    });
    for (const style of ["normal", "italic"]) {
      for (const weight of ["400", "700"]) {
        for (const subset of ["latin", "cyrillic"]) {
          expect(
            declared.some(
              (face) =>
                face.style === style &&
                face.weight === weight &&
                face.subset === subset,
            ),
            `${style} ${weight} ${subset} is missing`,
          ).toBe(true);
        }
      }
    }
    // And the faces load: the file each rule points at is in the package the app depends on.
    for (const face of jetbrains) {
      const file = /url\('([^']+)'\)/.exec(face)?.[1];
      if (!file) throw new Error("a face with no file");
      const path = file.replace("@fontsource/", "node_modules/@fontsource/");
      expect(
        existsSync(new URL(`../../${path}`, import.meta.url)),
        `${path} is missing`,
      ).toBe(true);
    }
  });
});

describe("whether the chosen face can be used at all", () => {
  /**
   * A canvas whose measurements are whatever the test says: `width` receives the font string the code
   * set, so a test can make one family measurable and every other one indistinguishable from the
   * generic family it falls back to.
   */
  const canvasWith = (width: (font: string) => number) => {
    const context = {
      font: "",
      measureText: (text: string) => ({
        width: width(context.font) + text.length * 0,
      }),
    };
    return { createElement: () => ({ getContext: () => context }) };
  };

  it("calls a face unusable when it measures exactly like the generic family", async () => {
    // This is what an unresolvable name does: the browser draws the fallback, so the width is the
    // fallback's width. It is the only oracle that answers, because `document.fonts.check` says yes
    // for names it has never heard of and the installed list is the system's view, not the webview's.
    vi.stubGlobal(
      "document",
      canvasWith(() => 100),
    );
    const { familyResolves, effectiveMonoFamily } = await import("./fonts");
    expect(familyResolves("Cascadia Code")).toBe(false);
    expect(effectiveMonoFamily("Cascadia Code")).toEqual({
      family: "JetBrains Mono",
      fallback: true,
    });
  });

  it("keeps the asked-for face when it measures differently on either baseline", async () => {
    vi.stubGlobal(
      "document",
      canvasWith((font) => (font.includes("Cascadia Code") ? 130 : 100)),
    );
    const { familyResolves, effectiveMonoFamily } = await import("./fonts");
    expect(familyResolves("Cascadia Code")).toBe(true);
    expect(effectiveMonoFamily("Cascadia Code")).toEqual({
      family: "Cascadia Code",
      fallback: false,
    });
    // Whitespace around the name is the picker's problem, not the font's.
    expect(effectiveMonoFamily("  Cascadia Code  ")).toEqual({
      family: "Cascadia Code",
      fallback: false,
    });
  });

  it("does not turn an empty setting into a fallback", async () => {
    // "" is "auto-detect", which is a documented choice: nothing was overridden, so nothing was lost.
    vi.stubGlobal(
      "document",
      canvasWith((font) => (font.includes('"Hack Nerd Font"') ? 130 : 100)),
    );
    const { effectiveMonoFamily } = await import("./fonts");
    expect(effectiveMonoFamily("")).toEqual({
      family: "Hack Nerd Font",
      fallback: false,
    });
  });

  it("says nothing rather than guessing when there is no canvas to measure with", async () => {
    // No canvas is not evidence that the font is missing, and a warning that cannot be trusted is
    // worse than no warning.
    vi.stubGlobal("document", {
      createElement: () => ({ getContext: () => null }),
    });
    const { familyResolves, effectiveMonoFamily } = await import("./fonts");
    expect(familyResolves("Cascadia Code")).toBe(true);
    expect(effectiveMonoFamily("Cascadia Code")).toEqual({
      family: "Cascadia Code",
      fallback: false,
    });
  });

  it("measures a name once, including the case of a different spelling", async () => {
    const measureText = vi.fn((_text: string) => ({ width: 100 }));
    vi.stubGlobal("document", {
      createElement: () => ({ getContext: () => ({ font: "", measureText }) }),
    });
    const { familyResolves } = await import("./fonts");
    familyResolves("Cascadia Code");
    const calls = measureText.mock.calls.length;
    // Two baselines, each measured twice (bare and with the family in front of it).
    expect(calls).toBe(4);
    familyResolves("cascadia code");
    expect(measureText).toHaveBeenCalledTimes(calls);
  });

  it("does not call a face unusable before the document has fetched it", async () => {
    // The bundled JetBrains Mono ships as `@font-face`. A window that has never drawn the terminal -
    // the settings window - has the rule but not the bytes, and a face that has not arrived measures
    // exactly like the generic family it falls back to. So the first measurement said "unusable" about
    // a font this application ships, *and the answer was cached*: the row read "falling back to
    // MesloLGM Nerd Font" while the same window, a moment later, measured the family as present.
    const face = { family: "JetBrains Mono", status: "unloaded" };
    const fonts = Object.assign([face], { load: vi.fn(async () => [face]) });
    vi.stubGlobal("document", { ...canvasWith(() => 100), fonts });
    const { familyResolves, effectiveMonoFamily } = await import("./fonts");
    expect(familyResolves("JetBrains Mono")).toBe(true);
    expect(effectiveMonoFamily("JetBrains Mono")).toEqual({
      family: "JetBrains Mono",
      fallback: false,
    });
    // And it was asked for, so the next answer can be measured instead of guessed.
    expect(fonts.load).toHaveBeenCalled();
  });

  it("does not cache the guess a pending face forced", async () => {
    const face = { family: "Cascadia Code", status: "unloaded" };
    const fonts = Object.assign([face], { load: vi.fn(async () => []) });
    vi.stubGlobal("document", { ...canvasWith(() => 100), fonts });
    const { familyResolves } = await import("./fonts");
    expect(familyResolves("Cascadia Code")).toBe(true);
    // The face arrives, and it really is unusable: the answer is measured now, not remembered.
    face.status = "loaded";
    expect(familyResolves("Cascadia Code")).toBe(false);
  });

  it("still calls a face unusable when it failed to load", async () => {
    const face = { family: "Cascadia Code", status: "error" };
    const fonts = Object.assign([face], { load: vi.fn(async () => []) });
    vi.stubGlobal("document", { ...canvasWith(() => 100), fonts });
    const { familyResolves } = await import("./fonts");
    expect(familyResolves("Cascadia Code")).toBe(false);
  });

  it("is what the empty setting falls back to, so the name has one source", async () => {
    vi.stubGlobal(
      "document",
      canvasWith(() => 100),
    );
    const { BUNDLED_MONO_FAMILY, FALLBACK_CHAIN } = await import("./fonts");
    expect(BUNDLED_MONO_FAMILY).toBe("JetBrains Mono");
    expect(FALLBACK_CHAIN.startsWith(`"${BUNDLED_MONO_FAMILY}"`)).toBe(true);
  });
});

describe("the lazily loaded symbol face", () => {
  /** A fresh module: the loading state is module-level, so each case needs its own. */
  async function fresh(spec: {
    load: (spec: string, text?: string) => Promise<unknown>;
  }) {
    vi.resetModules();
    vi.stubGlobal("document", {
      fonts: Object.assign([], { load: vi.fn(spec.load) }),
    });
    return import("./fonts");
  }

  it("reports pending and asks for the face on the first call", async () => {
    const load = vi.fn(async () => []);
    const fonts = await fresh({ load });
    expect(fonts.extendedSymbolsPending()).toBe(true);
    expect(load).toHaveBeenCalledWith(
      '400 14px "Verta Terminal Symbols MDI"',
      "\u{f024b}",
    );
    // A second ask while it is in flight does not start another fetch.
    expect(fonts.extendedSymbolsPending()).toBe(true);
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("settles and bumps the epoch when the face arrives, so atlases rebuild", async () => {
    let settle: (value: unknown) => void = () => undefined;
    const load = vi.fn(
      () => new Promise<unknown>((resolve) => (settle = resolve)),
    );
    const fonts = await fresh({ load });
    const listener = vi.fn();
    fonts.subscribeSymbolFonts(listener);
    const before = fonts.symbolFontEpoch();
    expect(fonts.extendedSymbolsPending()).toBe(true);
    settle([]);
    await Promise.resolve();
    await Promise.resolve();
    expect(fonts.extendedSymbolsPending()).toBe(false);
    expect(fonts.symbolFontEpoch()).toBe(before + 1);
    expect(listener).toHaveBeenCalledTimes(1);
  });

  it("unsubscribes", async () => {
    const fonts = await fresh({ load: async () => [] });
    const listener = vi.fn();
    const off = fonts.subscribeSymbolFonts(listener);
    off();
    fonts.extendedSymbolsPending();
    off(); // idempotent
    expect(listener).not.toHaveBeenCalled();
  });

  it("settles when the face cannot load, so the glyph falls back to the system", async () => {
    let fail: (error: Error) => void = () => undefined;
    const load = vi.fn(
      () => new Promise<unknown>((_resolve, reject) => (fail = reject)),
    );
    const fonts = await fresh({ load });
    expect(fonts.extendedSymbolsPending()).toBe(true);
    fail(new Error("offline"));
    await Promise.resolve();
    await Promise.resolve();
    expect(fonts.extendedSymbolsPending()).toBe(false);
  });

  it("settles immediately where there is no font loading at all", async () => {
    vi.resetModules();
    vi.stubGlobal("document", {});
    const fonts = await import("./fonts");
    expect(fonts.extendedSymbolsPending()).toBe(false);
  });
});
