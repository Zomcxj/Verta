import { readFile } from "node:fs/promises";
import type { GhosttyTerminalModelApi } from "@/modules/terminal/ghostty/GhosttyTerminalModel";
import { VertaGhostty } from "@verta/ghostty-core/adapted";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeElement, FakeTextArea } from "./fakeTextArea";
import {
  GhosttyInputController,
  isPasteShortcut,
  terminalMouseModifiers,
} from "./GhosttyInputController";

/**
 * Which key a paste is.
 *
 * Ctrl+V is the key a Windows Terminal user presses, and it used to be forwarded to the program as
 * `^V`. `opencode` and `pi` read the clipboard on that key themselves, so they kept working; Claude
 * Code binds it to "attach the clipboard image", so nothing happened there. Ctrl+Shift+V is still
 * accepted, because that is what this app asked for until now.
 */
describe("isPasteShortcut", () => {
  it("takes Ctrl+V and Ctrl+Shift+V on Windows and Linux", () => {
    expect(
      isPasteShortcut(keyboardEvent({ code: "KeyV", ctrlKey: true }), false),
    ).toBe(true);
    expect(
      isPasteShortcut(
        keyboardEvent({ code: "KeyV", ctrlKey: true, shiftKey: true }),
        false,
      ),
    ).toBe(true);
  });

  it("leaves Ctrl+C, Ctrl+A and a bare V alone", () => {
    expect(
      isPasteShortcut(keyboardEvent({ code: "KeyC", ctrlKey: true }), false),
    ).toBe(false);
    expect(
      isPasteShortcut(keyboardEvent({ code: "KeyA", ctrlKey: true }), false),
    ).toBe(false);
    expect(isPasteShortcut(keyboardEvent({ code: "KeyV" }), false)).toBe(false);
  });

  it("keeps Alt+V and Win+V for the program and the system", () => {
    // AltGr arrives as Ctrl+Alt, and Win+V is the system clipboard history.
    expect(
      isPasteShortcut(
        keyboardEvent({ code: "KeyV", ctrlKey: true, altKey: true }),
        false,
      ),
    ).toBe(false);
    expect(
      isPasteShortcut(keyboardEvent({ code: "KeyV", metaKey: true }), false),
    ).toBe(false);
  });

  it("stays Cmd+V on macOS, where Ctrl+V is a control character", () => {
    expect(
      isPasteShortcut(keyboardEvent({ code: "KeyV", metaKey: true }), true),
    ).toBe(true);
    expect(
      isPasteShortcut(keyboardEvent({ code: "KeyV", ctrlKey: true }), true),
    ).toBe(false);
  });
});

describe("terminalMouseModifiers", () => {
  it("encodes xterm Shift, Alt, and Control bits", () => {
    expect(
      terminalMouseModifiers({ shiftKey: true, altKey: true, ctrlKey: true }),
    ).toBe(28);
  });

  it("does not confuse the macOS Command modifier with Alt", () => {
    const commandOnly = {
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: true,
    };
    expect(terminalMouseModifiers(commandOnly)).toBe(0);
  });
});

describe("GhosttyInputController", () => {
  it.each(["ghostty-vt.wasm", "ghostty-vt-scalar.wasm"])(
    "leaves macOS Command shortcuts to the application in legacy and Kitty modes (%s)",
    async (artifact) => {
      const bytes = await readFile(
        new URL(
          `../../../../../packages/ghostty-core/adapted/${artifact}`,
          import.meta.url,
        ),
      );
      const core = await VertaGhostty.loadBytes(Uint8Array.from(bytes).buffer);
      const terminal = core.createTerminal(80, 24);
      const input = new FakeTextArea();
      const onData = vi.fn();
      const encodeKey = vi.fn<GhosttyTerminalModelApi["encodeKey"]>((event) =>
        terminal.encodeKey(event),
      );
      const controller = new GhosttyInputController({
        model: { ...inputModel(), encodeKey },
        input: input as unknown as HTMLTextAreaElement,
        pointerTarget: new FakeElement() as unknown as HTMLElement,
        cellSize: () => ({ width: 10, height: 20 }),
        isMac: true,
        onCopy: () => false,
        onData,
      });
      try {
        for (const mode of [0, 1, 11, 31]) {
          terminal.write(new TextEncoder().encode(`\x1b[=${mode}u`));
          for (const values of [
            { key: "q", code: "KeyQ" },
            { key: "h", code: "KeyH" },
            { key: "m", code: "KeyM" },
            { key: "h", code: "KeyH", altKey: true },
            { key: "c", code: "KeyC" },
          ]) {
            for (const type of ["keydown", "keyup"]) {
              const event = keyboardEvent({ ...values, metaKey: true }, type);
              const stopPropagation = vi.spyOn(event, "stopPropagation");
              input.dispatchEvent(event);
              expect(event.defaultPrevented).toBe(false);
              expect(stopPropagation).not.toHaveBeenCalled();
            }
          }
        }
        expect(encodeKey).not.toHaveBeenCalled();
        expect(onData).not.toHaveBeenCalled();
      } finally {
        controller.dispose();
        terminal.dispose();
      }
    },
  );

  it("preserves explicit macOS editing shortcuts and non-macOS Super encoding", () => {
    for (const isMac of [true, false]) {
      const input = new FakeTextArea();
      const onData = vi.fn();
      const onCopy = vi.fn(() => true);
      const encodeKey = vi.fn(() => new Uint8Array([27, 113]));
      const controller = new GhosttyInputController({
        model: { ...inputModel(), encodeKey },
        input: input as unknown as HTMLTextAreaElement,
        pointerTarget: new FakeElement() as unknown as HTMLElement,
        cellSize: () => ({ width: 10, height: 20 }),
        isMac,
        onCopy,
        onData,
      });
      try {
        if (isMac) {
          const copy = keyboardEvent({ key: "c", code: "KeyC", metaKey: true });
          input.dispatchEvent(copy);
          expect(copy.defaultPrevented).toBe(true);
          expect(onCopy).toHaveBeenCalledOnce();
          expect(onData).not.toHaveBeenCalled();
          for (const [key, sequence] of [
            ["ArrowLeft", "\x01"],
            ["ArrowRight", "\x05"],
            ["Backspace", "\x15"],
          ]) {
            const event = keyboardEvent({ key, code: key, metaKey: true });
            input.dispatchEvent(event);
            expect(event.defaultPrevented).toBe(true);
            expect(new TextDecoder().decode(onData.mock.lastCall?.[0])).toBe(
              sequence,
            );
          }
          expect(encodeKey).not.toHaveBeenCalled();
        } else {
          const event = keyboardEvent({
            key: "q",
            code: "KeyQ",
            metaKey: true,
          });
          input.dispatchEvent(event);
          expect(event.defaultPrevented).toBe(true);
          expect(encodeKey).toHaveBeenCalledOnce();
          expect(onData).toHaveBeenCalledWith(new Uint8Array([27, 113]));
        }
      } finally {
        controller.dispose();
      }
    }
  });

  it.each(["ghostty-vt.wasm", "ghostty-vt-scalar.wasm"])(
    "preserves Control through Fish's Kitty keyboard mode (%s)",
    async (artifact) => {
      const bytes = await readFile(
        new URL(
          `../../../../../packages/ghostty-core/adapted/${artifact}`,
          import.meta.url,
        ),
      );
      const core = await VertaGhostty.loadBytes(Uint8Array.from(bytes).buffer);
      const terminal = core.createTerminal(80, 24);
      const input = new FakeTextArea();
      const onData = vi.fn();
      const controller = new GhosttyInputController({
        model: {
          ...inputModel(),
          encodeKey: (event) => terminal.encodeKey(event),
        },
        input: input as unknown as HTMLTextAreaElement,
        pointerTarget: new FakeElement() as unknown as HTMLElement,
        cellSize: () => ({ width: 10, height: 20 }),
        isMac: true,
        onCopy: () => false,
        onData,
      });
      try {
        terminal.write(new TextEncoder().encode("\x1b[>1u"));
        input.dispatchEvent(
          keyboardEvent({ key: "c", code: "KeyC", ctrlKey: true }),
        );
        expect(new TextDecoder().decode(onData.mock.calls[0][0])).toBe(
          "\x1b[99;5u",
        );
        terminal.write(new TextEncoder().encode("\x1b[<u"));
        input.dispatchEvent(
          keyboardEvent({ key: "c", code: "KeyC", ctrlKey: true }),
        );
        expect(onData.mock.calls[1][0]).toEqual(new Uint8Array([3]));
        terminal.write(new TextEncoder().encode("\x1b[>11u"));
        input.dispatchEvent(keyboardEvent({ key: "x", code: "KeyX" }));
        input.dispatchEvent(
          Object.assign(new Event("keyup", { cancelable: true }), {
            key: "x",
            code: "KeyX",
            ctrlKey: false,
            altKey: false,
            metaKey: false,
            shiftKey: false,
            getModifierState: () => false,
          }),
        );
        expect(new TextDecoder().decode(onData.mock.calls[2][0])).toBe(
          "\x1b[120u",
        );
        expect(new TextDecoder().decode(onData.mock.calls[3][0])).toBe(
          "\x1b[120;1:3u",
        );
      } finally {
        controller.dispose();
        terminal.dispose();
      }
    },
  );

  it("routes prompt paste to the command editor without also sending PTY bytes", () => {
    const model = inputModel();
    const onData = vi.fn();
    const onPaste = vi.fn(() => true);
    const controller = new GhosttyInputController({
      model,
      input: new FakeTextArea() as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      isMac: true,
      onCopy: () => false,
      onData,
      onPaste,
    });
    controller.paste("echo text");
    expect(onPaste).toHaveBeenCalledWith("echo text");
    expect(onData).not.toHaveBeenCalled();
    onPaste.mockReturnValue(false);
    controller.paste("process input");
    expect(new TextDecoder().decode(onData.mock.calls[0][0])).toBe(
      "process input",
    );
    controller.dispose();
  });

  it("routes keys and composed text back to the prompt after a native menu", () => {
    const input = new FakeTextArea();
    const onKeyDown = vi.fn(() => true);
    const onText = vi.fn(() => true);
    const onData = vi.fn();
    const controller = new GhosttyInputController({
      model: inputModel(),
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      isMac: true,
      onCopy: () => false,
      onKeyDown,
      onText,
      onData,
    });
    const interrupt = keyboardEvent({ key: "c", code: "KeyC", ctrlKey: true });
    input.dispatchEvent(interrupt);
    expect(onKeyDown).toHaveBeenCalledWith(interrupt);
    expect(interrupt.defaultPrevented).toBe(true);
    onKeyDown.mockReturnValue(false);
    input.dispatchEvent(keyboardEvent({ key: "x", code: "KeyX" }));
    expect(onText).toHaveBeenCalledWith("x");
    input.dispatchEvent(
      Object.assign(new Event("compositionend"), { data: "あ" }),
    );
    input.dispatchEvent(
      Object.assign(new Event("beforeinput", { cancelable: true }), {
        inputType: "insertText",
        data: "あ",
        isComposing: false,
      }),
    );
    expect(onText.mock.calls).toEqual([["x"], ["あ"]]);
    expect(onData).not.toHaveBeenCalled();
    controller.dispose();
  });

  it("delivers Ctrl+C to the terminal and leaves unencoded shortcuts unconsumed", () => {
    const input = new FakeTextArea();
    const onData = vi.fn();
    const encodeKey = vi.fn(() => new Uint8Array([3]));
    const controller = new GhosttyInputController({
      model: { ...inputModel(), encodeKey },
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      isMac: true,
      onCopy: () => true,
      onData,
    });
    const interrupt = keyboardEvent({ key: "c", code: "KeyC", ctrlKey: true });
    input.dispatchEvent(interrupt);
    expect(interrupt.defaultPrevented).toBe(true);
    expect(onData).toHaveBeenCalledWith(new Uint8Array([3]));
    encodeKey.mockReturnValue(new Uint8Array(0));
    const shortcut = keyboardEvent({ key: "p", code: "KeyP", metaKey: true });
    input.dispatchEvent(shortcut);
    expect(shortcut.defaultPrevented).toBe(false);
    const handled = keyboardEvent({ key: "c", code: "KeyC", ctrlKey: true });
    handled.preventDefault();
    input.dispatchEvent(handled);
    expect(onData).toHaveBeenCalledOnce();
    controller.dispose();
  });

  it("commits IME text once and leaves dead-key composition to the webview", () => {
    const input = new FakeTextArea();
    const onData = vi.fn();
    const model = inputModel();
    const encodeKey = vi.fn(() => new Uint8Array(0));
    const controller = new GhosttyInputController({
      model: { ...model, encodeKey },
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      onData,
      onCopy: () => false,
      isMac: false,
    });
    input.dispatchEvent(keyboardEvent({ key: "Dead", code: "Quote" }));
    expect(encodeKey).not.toHaveBeenCalled();
    input.dispatchEvent(new Event("compositionstart"));
    input.dispatchEvent(
      keyboardEvent({ key: "a", code: "KeyA", isComposing: true }),
    );
    input.dispatchEvent(
      Object.assign(new Event("beforeinput"), {
        inputType: "insertCompositionText",
        data: "あ",
        isComposing: true,
      }),
    );
    expect(onData).not.toHaveBeenCalled();
    input.dispatchEvent(
      Object.assign(new Event("compositionend"), { data: "あ" }),
    );
    input.dispatchEvent(
      Object.assign(new Event("beforeinput", { cancelable: true }), {
        inputType: "insertText",
        data: "あ",
        isComposing: false,
      }),
    );
    expect(onData).toHaveBeenCalledOnce();
    expect(new TextDecoder().decode(onData.mock.calls[0][0])).toBe("あ");
    controller.dispose();
  });

  it("encodes AltGr characters and keeps a duplicate beforeinput from typing twice", () => {
    const input = new FakeTextArea();
    const onData = vi.fn();
    const controller = new GhosttyInputController({
      model: inputModel(),
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      onData,
      onCopy: () => false,
      isMac: false,
    });
    input.dispatchEvent(
      keyboardEvent({
        key: "@",
        code: "KeyQ",
        altKey: true,
        ctrlKey: true,
        getModifierState: (key) => key === "AltGraph",
      }),
    );
    input.dispatchEvent(
      Object.assign(new Event("beforeinput", { cancelable: true }), {
        inputType: "insertText",
        data: "@",
        isComposing: false,
      }),
    );
    expect(onData).toHaveBeenCalledOnce();
    expect(new TextDecoder().decode(onData.mock.calls[0][0])).toBe("@");
    controller.dispose();
  });

  it("does not deliver a late clipboard result after the input owner is disposed", () => {
    const model = inputModel();
    const modes = vi.fn(model.modes);
    const onData = vi.fn();
    const input = new FakeTextArea();
    const controller = new GhosttyInputController({
      model: { ...model, modes },
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      onData,
      onCopy: () => false,
      isMac: false,
    });
    controller.dispose();
    controller.paste("late clipboard");
    input.dispatchEvent(keyboardEvent({ key: "x", code: "KeyX" }));
    expect(onData).not.toHaveBeenCalled();
    expect(modes).not.toHaveBeenCalled();
  });
  it("emits macOS Option-produced Unicode as text by default", () => {
    const input = new FakeTextArea();
    const pointerTarget = new FakeElement();
    const onData = vi.fn();
    const controller = new GhosttyInputController({
      model: inputModel(),
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: pointerTarget as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      onData,
      onCopy: () => false,
      isMac: true,
    });

    input.dispatchEvent(
      keyboardEvent({
        key: "å",
        code: "KeyA",
        altKey: true,
      }),
    );

    expect(new TextDecoder().decode(onData.mock.calls[0][0])).toBe("å");
    controller.dispose();
  });

  it("reports the cell that is drawn under the pointer while the grid is shifted up", () => {
    const input = new FakeTextArea();
    const pointerTarget = new FakeElement();
    const onData = vi.fn();
    let shift = 40;
    const controller = new GhosttyInputController({
      model: inputModel((mode) => mode === 1003 || mode === 1006),
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: pointerTarget as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      gridShiftY: () => shift,
      onData,
      onCopy: () => false,
      isMac: false,
    });
    const report = (clientY: number) => {
      onData.mockClear();
      pointerTarget.dispatchEvent(
        mouseEvent("mousemove", { clientX: 15, clientY }),
      );
      return new TextDecoder().decode(onData.mock.calls[0][0]);
    };
    // 25 px down with the grid moved up 40 px is 65 px into the grid: row 4 (1-based).
    expect(report(25)).toBe("\x1b[<32;2;4M");
    shift = 0;
    expect(report(31)).toBe("\x1b[<32;2;2M");
    controller.dispose();
  });

  it("deduplicates identical mouse-motion reports within a cell", () => {
    const input = new FakeTextArea();
    const pointerTarget = new FakeElement();
    const onData = vi.fn();
    const controller = new GhosttyInputController({
      model: inputModel((mode) => mode === 1003 || mode === 1006),
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: pointerTarget as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      onData,
      onCopy: () => false,
      isMac: false,
    });

    for (let index = 0; index < 2; index += 1) {
      pointerTarget.dispatchEvent(
        mouseEvent("mousemove", {
          clientX: 15,
          clientY: 25,
        }),
      );
    }

    expect(onData).toHaveBeenCalledOnce();
    expect(new TextDecoder().decode(onData.mock.calls[0][0])).toBe(
      "\x1b[<32;2;2M",
    );
    controller.dispose();
  });
});

describe("macOS fn navigation keys", () => {
  function fnHarness(isMac: boolean) {
    const input = new FakeTextArea();
    const encodeKey = vi.fn<
      (event: { key: number; code?: string }) => Uint8Array
    >(() => new Uint8Array([1]));
    const controller = new GhosttyInputController({
      model: { ...inputModel(), encodeKey },
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      isMac,
      onCopy: () => false,
      onData: vi.fn(),
    });
    return { controller, input, encodeKey };
  }

  it.each([
    ["Backspace", "Delete"],
    ["ArrowLeft", "Home"],
    ["ArrowRight", "End"],
    ["ArrowUp", "PageUp"],
    ["ArrowDown", "PageDown"],
  ])("routes macOS fn+%s as %s", (code, key) => {
    const mac = fnHarness(true);
    const plain = fnHarness(false);
    try {
      mac.input.dispatchEvent(keyboardEvent({ key, code }));
      const macKey = (
        mac.encodeKey.mock.calls[0]?.[0] as { key: number } | undefined
      )?.key;
      // The same combination on another platform is not a navigation key.
      plain.input.dispatchEvent(keyboardEvent({ key, code }));
      const plainKey = (
        plain.encodeKey.mock.calls[0]?.[0] as { key: number } | undefined
      )?.key;
      expect(macKey).not.toBe(plainKey);
    } finally {
      mac.controller.dispose();
      plain.controller.dispose();
    }
  });
});

describe("numpad with Num Lock off", () => {
  function numpadHarness() {
    const input = new FakeTextArea();
    const onData = vi.fn<(bytes: Uint8Array) => void>();
    const encodeKey = vi.fn<
      (event: { key: number; utf8?: string }) => Uint8Array
    >(() => new Uint8Array([1]));
    const controller = new GhosttyInputController({
      model: { ...inputModel(), encodeKey },
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      isMac: false,
      onCopy: () => false,
      onData,
    });
    return { controller, input, encodeKey, onData };
  }

  it.each([
    ["Insert", "Numpad0"],
    ["End", "Numpad1"],
    ["ArrowDown", "Numpad2"],
    ["PageDown", "Numpad3"],
    ["ArrowLeft", "Numpad4"],
    ["ArrowRight", "Numpad6"],
    ["Home", "Numpad7"],
    ["ArrowUp", "Numpad8"],
    ["PageUp", "Numpad9"],
    ["Delete", "NumpadDecimal"],
  ])(
    "routes %s on %s as the navigation key the numpad stands for",
    (key, code) => {
      for (const [typed, pad, expected] of [
        [key, code, key],
        [key, key, key],
      ] as const) {
        const h = numpadHarness();
        try {
          h.input.dispatchEvent(keyboardEvent({ key: typed, code: pad }));
          const sent = h.encodeKey.mock.calls[0]?.[0] as
            | { key: number }
            | undefined;
          const h2 = numpadHarness();
          h2.input.dispatchEvent(
            keyboardEvent({ key: expected, code: expected }),
          );
          const want = h2.encodeKey.mock.calls[0]?.[0] as
            | { key: number }
            | undefined;
          expect(sent?.key).toBe(want?.key);
          h2.controller.dispose();
        } finally {
          h.controller.dispose();
        }
      }
    },
  );

  it("sends Begin for the Clear key of the numpad", () => {
    const h = numpadHarness();
    try {
      h.input.dispatchEvent(keyboardEvent({ key: "Clear", code: "Numpad5" }));
      expect(h.encodeKey).toHaveBeenCalledOnce();
    } finally {
      h.controller.dispose();
    }
  });

  it("keeps the keypad key when the numpad types a character", () => {
    const h = numpadHarness();
    try {
      const event = keyboardEvent({ key: "1", code: "Numpad1" });
      h.input.dispatchEvent(event);
      // A printable character goes out with its utf8 text, not as a nav key.
      const sent = h.encodeKey.mock.calls[0]?.[0] as
        | { key: number; utf8?: string }
        | undefined;
      expect(sent?.utf8).toBe("1");
    } finally {
      h.controller.dispose();
    }
  });
});

type TextStep =
  | ["keydown" | "keyup", Partial<KeyboardEvent>]
  | ["compositionstart" | "compositionupdate" | "compositionend", string?]
  | ["beforeinput" | "input", string, string?];

/** Replays the DOM event sequences real keyboards and input methods produce. */
function textHarness(
  over: { isMac?: boolean; onPaste?: (text: string) => boolean } = {},
) {
  const input = new FakeTextArea();
  const sent: string[] = [];
  const model = {
    ...inputModel(),
    encodeKey: (event: { utf8?: string }) =>
      new TextEncoder().encode(event.utf8 ?? ""),
  } as unknown as GhosttyTerminalModelApi;
  const controller = new GhosttyInputController({
    model,
    input: input as unknown as HTMLTextAreaElement,
    pointerTarget: new FakeElement() as unknown as HTMLElement,
    cellSize: () => ({ width: 10, height: 20 }),
    gridShiftY: () => 0,
    isMac: over.isMac ?? false,
    onPaste: over.onPaste,
    onCopy: () => false,
    onData: (bytes) => sent.push(new TextDecoder().decode(bytes)),
  });
  const play = (steps: readonly TextStep[]) => {
    for (const [type, a, b] of steps) {
      if (type === "keydown" || type === "keyup") {
        input.dispatchEvent(keyboardEvent(a as Partial<KeyboardEvent>, type));
      } else if (type === "beforeinput" || type === "input") {
        input.dispatchEvent(
          Object.assign(
            new Event(type, { cancelable: type === "beforeinput" }),
            {
              inputType: b ?? "insertText",
              data: a,
              isComposing: false,
            },
          ),
        );
      } else {
        input.dispatchEvent(Object.assign(new Event(type), { data: a ?? "" }));
      }
    }
  };
  return { input, controller, play, text: () => sent.join("") };
}

describe("text input traces", () => {
  let h: ReturnType<typeof textHarness>;
  afterEach(() => h.controller.dispose());

  it.each(["beforeinput", "input"] as const)(
    "keeps overlapping Doubao commits delivered by %s before keydown",
    (type) => {
      h = textHarness({ isMac: true });
      const typed = "qwer1234qqqq";
      for (const character of typed)
        h.play([
          [type, character],
          ["keydown", { key: character, code: "", keyCode: 229 }],
        ]);
      for (const character of typed)
        h.play([["keyup", { key: character, code: "", keyCode: 229 }]]);
      expect(h.text()).toBe(typed);
    },
  );

  it("emits one character per macOS key or composition even with both input events", () => {
    h = textHarness({ isMac: true });
    for (let i = 0; i < 2; i++)
      h.play([
        ["keydown", { key: "q", code: "KeyQ", keyCode: 81 }],
        ["beforeinput", "q"],
        ["input", "q"],
        ["keyup", { key: "q", code: "KeyQ", keyCode: 81 }],
      ]);
    h.play([
      ["compositionstart"],
      ["input", "n"],
      ["compositionend", "你"],
      ["beforeinput", "你"],
      ["input", "你"],
    ]);
    expect(h.text()).toBe("qq你");
  });

  it.each(["input", "beforeinput"] as const)(
    "keeps an identical %s commit after the preceding key was released",
    (type) => {
      h = textHarness({ isMac: type === "input" });
      h.play([
        ["keydown", { key: "q", code: "KeyQ", keyCode: 81 }],
        ["keyup", { key: "q", code: "KeyQ", keyCode: 81 }],
        [type, "q"],
        ["keydown", { key: "q", code: "", keyCode: 229 }],
      ]);
      expect(h.text()).toBe("qq");
    },
  );

  it("keeps a keystroke identical to the preceding paste", () => {
    h = textHarness({ isMac: true });
    h.controller.paste("q");
    h.play([
      ["keydown", { key: "q", code: "KeyQ", keyCode: 81 }],
      ["beforeinput", "q"],
      ["input", "q"],
    ]);
    expect(h.text()).toBe("qq");
  });

  it.each(["direct", "beforeinput"] as const)(
    "keeps the next input after a prompt handles a %s paste",
    (source) => {
      const onPaste = vi.fn(() => true);
      h = textHarness({ isMac: true, onPaste });
      h.play([["keydown", { key: "q", code: "KeyQ", keyCode: 81 }]]);
      if (source === "direct") h.controller.paste("prompt");
      else h.play([["beforeinput", "prompt", "insertFromPaste"]]);
      h.play([["input", "q"]]);
      expect(onPaste).toHaveBeenCalledExactlyOnceWith("prompt");
      expect(h.text()).toBe("qq");
    },
  );

  it("starts a separate commit after focus returns or a new composition starts", () => {
    h = textHarness({ isMac: true });
    h.play([["keydown", { key: "q", code: "KeyQ", keyCode: 81 }]]);
    h.input.dispatchEvent(new Event("blur"));
    h.input.dispatchEvent(new Event("focus"));
    h.play([["input", "q"]]);
    expect(h.text()).toBe("qq");
    h.play([["compositionstart"], ["compositionend", "q"]]);
    expect(h.text()).toBe("qqq");
    h.play([
      ["beforeinput", "q"],
      ["input", "q"],
    ]);
    expect(h.text()).toBe("qqq");
  });

  it("ignores input notifications for paste, deletion and preedit", () => {
    h = textHarness({ isMac: true });
    h.input.dispatchEvent(
      Object.assign(new Event("input"), {
        inputType: "insertText",
        data: "preedit",
        isComposing: true,
      }),
    );
    h.play([
      ["input", "pasted", "insertFromPaste"],
      ["input", "removed", "deleteContentBackward"],
      ["input", "transient", "insertCompositionText"],
    ]);
    expect(h.text()).toBe("");
  });

  it("keeps the input-only fallback scoped to macOS", () => {
    h = textHarness({ isMac: false });
    h.play([
      ["input", "ignored"],
      ["beforeinput", "committed"],
    ]);
    expect(h.text()).toBe("committed");
  });

  it("marks pasted text so keystrokes keep the reserved queue headroom", () => {
    const flags: Array<boolean | undefined> = [];
    const input = new FakeTextArea();
    const controller = new GhosttyInputController({
      model: inputModel(),
      input: input as unknown as HTMLTextAreaElement,
      pointerTarget: new FakeElement() as unknown as HTMLElement,
      cellSize: () => ({ width: 10, height: 20 }),
      isMac: false,
      onCopy: () => false,
      onData: (_bytes, paste) => flags.push(paste),
    });
    try {
      controller.paste("pasted");
      input.dispatchEvent(
        Object.assign(new Event("beforeinput", { cancelable: true }), {
          inputType: "insertText",
          data: "k",
          isComposing: false,
        }),
      );
      expect(flags).toEqual([true, false]);
    } finally {
      controller.dispose();
    }
  });
});

function inputModel(
  mode: (value: number) => boolean = () => false,
): GhosttyTerminalModelApi {
  return {
    cols: 80,
    rows: 24,
    modes: () => ({
      alternateScreen: false,
      bracketedPaste: false,
      focusReporting: false,
      mouseTracking: true,
      synchronizedOutput: false,
    }),
    mode,
    scrollToBottom: () => false,
    scrollPosition: () => ({ offset: 0, history: 0 }),
    scrollBy: () => false,
    encodeKey: () => new Uint8Array(0),
  } as unknown as GhosttyTerminalModelApi;
}

describe("mouse wheel", () => {
  let h: ReturnType<typeof wheelHarness>;

  beforeEach(() => {
    // node has no WheelEvent global; the controller reads only the constants,
    // and the events themselves are plain objects with the same fields.
    vi.stubGlobal("WheelEvent", {
      DOM_DELTA_PIXEL: 0,
      DOM_DELTA_LINE: 1,
      DOM_DELTA_PAGE: 2,
    });
    h = wheelHarness();
  });

  afterEach(() => {
    h.controller.dispose();
    vi.unstubAllGlobals();
  });

  it("accumulates small pixels without layout reads or input until a tick is due", () => {
    for (let i = 0; i < 3; i++) {
      expect(h.wheel(5).defaultPrevented).toBe(true);
    }
    expect(h.onData).not.toHaveBeenCalled();
    expect(h.bounds).not.toHaveBeenCalled();
    h.wheel(5);
    expect(h.reports()).toEqual(["\x1b[<65;1;1M"]);
    expect(h.bounds).toHaveBeenCalledTimes(1);
    expect(h.scrollBy).not.toHaveBeenCalled();
  });

  it.each([
    [40, 0],
    [2000, 0],
    [Number.MAX_VALUE, 0],
    [3, 1],
    [1000, 1],
    [1, 2],
  ])(
    "emits at most one tick for delta %s in mode %s, without queued excess",
    (delta, mode) => {
      h.wheel(delta, mode);
      expect(h.reports()).toEqual(["\x1b[<65;1;1M"]);
      h.wheel(-delta, mode);
      expect(h.reports()).toEqual(["\x1b[<65;1;1M", "\x1b[<64;1;1M"]);
      h.onData.mockClear();
      h.wheel(-5);
      expect(h.onData).not.toHaveBeenCalled();
    },
  );

  it("ignores zero and non-finite motion without poisoning the remainder", () => {
    h.wheel(15);
    for (const delta of [0, Number.NaN, Infinity, -Infinity]) {
      expect(h.wheel(delta, 0).defaultPrevented).toBe(false);
    }
    expect(h.onData).not.toHaveBeenCalled();
    expect(h.bounds).not.toHaveBeenCalled();
    h.wheel(5);
    expect(h.reports()).toEqual(["\x1b[<65;1;1M"]);
  });

  it("does not make a reversed gesture work against the previous remainder", () => {
    h.wheel(15);
    for (let i = 0; i < 3; i++) h.wheel(-5);
    expect(h.onData).not.toHaveBeenCalled();
    h.wheel(-5);
    expect(h.reports()).toEqual(["\x1b[<64;1;1M"]);
    h.wheel(20);
    expect(h.reports()).toEqual(["\x1b[<64;1;1M", "\x1b[<65;1;1M"]);
  });

  it.each([true, false])(
    "keeps encoding and modifiers intact (SGR: %s)",
    (sgr) => {
      h.state.sgr = sgr;
      h.wheel(20, 0, { ctrlKey: true, altKey: true });
      expect(h.reports()).toEqual([sgr ? "\x1b[<89;1;1M" : "\x1b[My!!"]);
    },
  );

  it.each(["shift", "tracking"] as const)(
    "clears both remainders when switching through %s scrollback",
    (route) => {
      const options = route === "shift" ? { shiftKey: true } : {};
      h.wheel(15);
      if (route === "tracking") h.state.mouseTracking = false;
      h.wheel(15, 0, options);
      expect(h.scrollBy).not.toHaveBeenCalled();
      h.state.mouseTracking = true;
      h.wheel(5);
      expect(h.onData).not.toHaveBeenCalled();
      if (route === "tracking") h.state.mouseTracking = false;
      h.wheel(5, 0, options);
      expect(h.scrollBy).not.toHaveBeenCalled();
      h.wheel(15, 0, options);
      expect(h.scrollBy).toHaveBeenCalledExactlyOnceWith(1);
    },
  );

  it("preserves pixel, line and page distances in ordinary scrollback", () => {
    h.state.mouseTracking = false;
    h.wheel(40);
    h.wheel(-3, 1);
    h.wheel(1, 2);
    expect(h.scrollBy.mock.calls).toEqual([[2], [-3], [24]]);
    expect(h.onData).not.toHaveBeenCalled();
    expect(h.bounds).not.toHaveBeenCalled();
  });
});

function wheelHarness() {
  const state = { mouseTracking: true, history: 100, sgr: true };
  const pointer = new FakeElement();
  const bounds = vi.spyOn(pointer, "getBoundingClientRect");
  const onData = vi.fn<(bytes: Uint8Array) => void>();
  const scrollBy = vi.fn(() => true);
  const base = inputModel((mode) => state.sgr && mode === 1006);
  const controller = new GhosttyInputController({
    model: {
      ...base,
      modes: () => ({ ...base.modes(), mouseTracking: state.mouseTracking }),
      scrollPosition: () => ({ offset: 0, history: state.history }),
      scrollBy,
    },
    input: new FakeTextArea() as unknown as HTMLTextAreaElement,
    pointerTarget: pointer as unknown as HTMLElement,
    cellSize: () => ({ width: 10, height: 20 }),
    isMac: true,
    onCopy: () => false,
    onData,
  });
  return {
    state,
    controller,
    onData,
    scrollBy,
    bounds,
    reports: () =>
      onData.mock.calls.map(([bytes]) => new TextDecoder().decode(bytes)),
    wheel(deltaY: number, deltaMode = 0, options: Partial<WheelEvent> = {}) {
      const event = Object.assign(new Event("wheel", { cancelable: true }), {
        deltaX: 0,
        deltaY,
        deltaMode,
        clientX: 5,
        clientY: 5,
        shiftKey: false,
        ctrlKey: false,
        altKey: false,
        ...options,
      });
      pointer.dispatchEvent(event);
      return event;
    },
  };
}

function keyboardEvent(
  values: Partial<KeyboardEvent>,
  type = "keydown",
): KeyboardEvent {
  return Object.assign(new Event(type, { bubbles: true, cancelable: true }), {
    altKey: false,
    code: "",
    ctrlKey: false,
    getModifierState: () => false,
    isComposing: false,
    key: "",
    keyCode: 0,
    metaKey: false,
    repeat: false,
    shiftKey: false,
    ...values,
  }) as KeyboardEvent;
}

function mouseEvent(type: string, values: Partial<MouseEvent>): MouseEvent {
  return Object.assign(new Event(type, { bubbles: true, cancelable: true }), {
    altKey: false,
    button: 0,
    clientX: 0,
    clientY: 0,
    ctrlKey: false,
    metaKey: false,
    shiftKey: false,
    ...values,
  }) as MouseEvent;
}
