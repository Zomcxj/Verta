# Phase 3 remaining work (terminal input and rendering)

Tracked as a backlog, not a record of what was done: the changes themselves are in
[../CHANGES.md](../CHANGES.md). Baselines: this branch is on upstream `359f492`; the list below was taken
against `E:\GitPro\terax-ai`.

## Already done in phase 3

PTY environment and shell integration, terminal input and rendering fixes, the ring buffer, the scoped
boot cleanup, quick open, markdown live reload, and the settings sidebar. Each has an entry in
[../CHANGES.md](../CHANGES.md) naming the file it touched; nothing here needs doing again.

## Remaining

### 1. `#1422` Nerd Font glyph placement (split into two halves)

Upstream commit `96d64fae` (60 files, +3703, -288). The whole commit cannot be taken: this fork is
mostly WebGPU, and the upstream change also carries a WebGL second renderer and bundled font resources
we do not have.

**Half A (independent, does not touch shaders):**

- Bundled Symbols Nerd Font: `src/assets/fonts/verta-terminal-symbols.woff2` (about 365 KB) plus the
  lazily fetched `verta-terminal-symbols-mdi.woff2` (about 349 KB); `src/lib/fonts.ts` and
  `src/styles/fonts.css` inject the `@font-face`; an installed Symbols Nerd Font is preferred. Licence
  files `LICENSE.nerd-fonts` and `OFL.txt`.
- `src/lib/terminalSymbols.ts` (new): the embedded face description and `extendedSymbolsPending()`.
- `src/modules/terminal/ghostty/gpu/GlyphPlacement.ts` (new, 281 lines) with a 359-line test: constrain
  each glyph by its code point range (`native`, `icon`, `stretch 1|2`), so a powerline separator fills
  the cell and a double-width glyph only takes the wide form when the cell to its right is empty.
- `GlyphRasterizer.ts`: wire in `placeGlyph`, `layoutGlyph` and `drawGlyph`; `rasterize(text, style,
  roomy)`.
- `legacyComputing.ts`: add the sextant and octant ranges (`U+1FB00..1FB3B`, `U+1CD00..1CDE5`) and the
  rest of Legacy Computing.
- Risk: font metric probes (`TextMetrics.actualBoundingBox*`) need measuring on Windows WebView2 before
  trusting them; hand-made glyph samples are needed to verify.

**Half B (shaders and renderers, higher risk, later):**

- `cursorText.ts` (new), the `cursor_text` uniform and `FLAG_CURSOR_BLOCK` in `shaders.ts`: text under a
  block cursor draws in a contrasting colour (`SCREEN_UNIFORM_BYTES` 192 to 208, and `cursor_cell` /
  `cursor_columns` in the shader for wide characters).
- One text contrast curve (`textContrast.ts`); automatic WebGPU to WebGL renderer fallback.
- WebGL: `WebGlCellRenderer`, `WebGlGlyphAtlas`, `WebGlPoolExhaustedError` (new).
- A right gutter so text clears an overlay scrollbar.

### 2. `#1429` lazy loading (performance), depends on item 1 half A

Upstream commit `dd4f9dc2` (27 files, +1400, -673); the main terminal chunk went from 71.4 to 68.7 kB
gzip.

- `gpu/builtin/lazyGlyphs.ts` (new): geometry, sextant, octant and Legacy Computing drawing code is
  loaded on demand while the code point ranges stay resident; when it arrives, `notifySymbolFontsChanged`
  re-rasterizes the glyph atlas.
- `GhosttySearchEngine.ts` (new), split out of `GhosttySearchController` (255 lines to a 241-line engine).
- `sessionDiagnostics.ts` (new), split out of `useGhosttyTerminalSession.ts`.
- Depends on `extendedSymbolsPending` and `notifySymbolFontsChanged` from item 1. Our `GlyphRasterizer`
  and `BuiltinGlyphs` differ in shape from upstream's, so the port needs adapting rather than copying.
- Where we stand: the chunk holding `useGhosttyTerminalSession` is about 167 KB
  (`dist/assets/useGhosttyTerminalSession-*.js`).

### 3. `#1419` key encoding, IME and paste ordering

Upstream has 85 terminal commits in this area. We lack upstream's `routeKeyDown` plus
`enqueueTerminalInput` plus `commandTracked` layer; our input routing is inline in
`GhosttyInputController.handleKeyDown`. Confirmed **not applicable**:

- `f7bee29d`, `2995bc50`, `b62dca0c`, `3db82dd2`, `bb949c44`, `28efef7b` (Ctrl+V forwarded as a key,
  unresolved paste ordering): need upstream's `pasteKeys` and asynchronous `clipboard.readText`, which we
  do not have.
- `2171dd3e` (Kitty-mode keypad Enter): needs `enqueueTerminalInput` and `commandTracked`.
- `30582c9e`, `7366c9bf` (native menu IME anchor): need the macOS native menu path.

Possibly portable, not yet assessed:

- `ca7a80ee` keep macOS input-only text commits.
- `147a441c` migration: terminal input hardening (a mixed commit).
- `c9fb6ef2` cancel a pending terminal open on page reload (Rust; needs `pending_opens`, which we do not
  have).
- `9f08c54f` input-bar follows the active shell (confirm whether we have an input bar).

### 4. Other candidates (scanned, not done)

- `c717323d` reuse the adapted WASM view (`packages/ghostty-core/lib/adapted/*` needs wiring to our
  adapted layer).
- `0f2423c5` wait for the final presented state of each PTY write (`PromptPresentationGate`,
  `SynchronizedOutputPresentationGate`).
- `5d72da86` keep drawing pending output when the animation callback stalls (12 files, +297, -135,
  touches search and the WebGL runtime).
- `406e433e` file drops keep per-session order.
- `9167ca26` copy the full native selection from menus and hints.
- `70c7aab8` main-window copy path keeps order.
- `e081e70c` native drag direction and rectangular copy rows (Rust native vt; we have no native module).
- `5f6a61d6` block duration formatting: we have no `formatDuration` (an upstream 1.0 feature).

## Constraints

- Windows is the only released platform. Gates: `pnpm check-types`, `pnpm lint`, `pnpm test`,
  `pnpm build`, `cargo clippy --all-targets -j 2 --locked -- -D warnings` and
  `cargo test --lib -j 2 --locked` (run in `src-tauri`, after `unset COLORFGBG TERM`). Use `pnpm exec`.
  No new dependencies.
- Commits: English, `type(scope): one line`, one topic each, no `Co-authored-by`, only on `main`.
- Interface text is Chinese and English in the same commit (`zh` and `en` in
  `src/modules/i18n/messages.ts`).
- Porting from upstream: translate `TERAX_*` to `VERTA_*` and `terax` to `verta`.
- Verify with hand-made temporary data, never the user's real sessions.
- A major change goes to the user for review before it is committed.
