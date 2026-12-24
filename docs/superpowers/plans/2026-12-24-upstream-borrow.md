# 借鉴上游 1.0（terax-ai）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把上游 1.0 中能独立落地的修复与功能按四期引入 Verta，先做第 1、2 期。

**Architecture:** 不改架构。第 1 期是若干互不相干的小修（纯前端函数与两个 hook），第 2 期在现有命令面板与 Markdown 预览面板上各加一个能力；第 3、4 期是独立的大块，开工前各自再展开成本计划。

**Tech Stack:** Tauri 2 + Rust，React 19 + TypeScript（Vite），Vitest，ghostty wasm 渲染核心。

**Spec:** `docs/superpowers/specs/2026-12-24-upstream-borrow-design.md`

**上游参照仓库**：`E:\GitPro\terax-ai`（HEAD `359f492`，基线 `1a68067`）。计划里提到的上游提交号只是出处，**不要** cherry-pick，按本计划的任务在自己仓库里改。

## Global Constraints

- 平台只发 Windows；不要加新依赖。
- 门禁（改前端跑前四个，改 Rust 再跑后两个）：`pnpm check-types`、`pnpm lint`、`pnpm test`、`pnpm build`；Rust 在 `src-tauri` 下先 `unset COLORFGBG TERM`，再 `cargo clippy --all-targets -j 2 --locked -- -D warnings`、`cargo test --lib -j 2 --locked`。
- 界面文案中英同笔：`src/modules/i18n/messages.ts` 里中文表和英文表都要加/改。
- 代码注释用英文；提交信息英文，`type(scope): 一句话`；一笔一主题；不加 `Co-authored-by`；只在 `main` 提交。
- `CHANGES.md`：一笔改动一行，必须点名改到的文件（含上游已有的文件）；`docs/` 下相关文档同步。
- 验收只用自造的临时数据，绝不碰用户真实会话。

## Review Focus

- `excludeNestedSources` 在 Linux 上遇到文件名里带 `\` 时不能当分隔符——`windowsPaths` 为假时必须原样比较。
- `escapeForShell` / `quoteShellPath` 的 Windows 输出必须是 PowerShell 字面量：`$(Get-Date).txt`、`$var.txt`、`` tick`name.txt ``、`it's.txt` 都要被单引号包住且内部 `'` 写成 `''`。
- `nativeDropClientPoint` 在 `pixelRatio` 为 0/1/NaN 或非 Windows 时必须原样返回同一个对象（调用方用引用相等判断）。
- `tabWheelPixels` 在按住 Ctrl/Cmd（缩放）和横向滚轮时必须返回 0，不吞掉手势。
- 快速打开在没有工作区或索引为空时，面板要给出空态而不是报错；`path:line` 里的行号要被忽略后仍能打开文件。
- Markdown 重载要在文件被外部删除时不崩，保持上一次内容或显示错误。

---

## 第 1 期：Windows 相关小修

### Task 1: 批量移动在 Windows 下保持盘符根绝对

**Files:**
- Modify: `src/modules/explorer/lib/batchMove.ts`
- Test: `src/modules/explorer/lib/batchMove.test.ts`
- Modify（调用方）: `src/modules/explorer/lib/useFileTree.ts`、`src/modules/explorer/lib/useExplorerDnd.ts`

**Interfaces:**
- Consumes: 现有 `BatchMoveDeps`、`BatchMoveOutcome`（不改）
- Produces: `excludeNestedSources(sources: string[], windowsPaths: boolean): string[]`、`executeBatchMove(sources: string[], toDir: string, windowsPaths: boolean, deps: BatchMoveDeps): Promise<BatchMoveOutcome>`

- [ ] **Step 1: 写失败测试**

在 `batchMove.test.ts` 把现有断言补上第二个参数，并加一条 Linux 语义的用例：

```ts
it("normalizes Windows descendants before filtering", () => {
  expect(excludeNestedSources(["C:\\repo\\src", "C:\\repo\\src\\a.ts"], true)).toEqual(["C:/repo/src"]);
});
it("keeps a backslash inside a POSIX file name", () => {
  expect(excludeNestedSources(["/repo/a\\b.ts", "/repo/a\\b.ts.bak"], false)).toEqual([
    "/repo/a\\b.ts",
    "/repo/a\\b.ts.bak",
  ]);
});
```

`executeBatchMove` 的调用在测试里补 `false`（POSIX 用例）与 `true`（Windows 用例）。

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm exec vitest run src/modules/explorer/lib/batchMove.test.ts`
Expected: FAIL（`excludeNestedSources` 只接受一个参数，`windowsPaths` 被忽略，第二条断言失败）

- [ ] **Step 3: 实现**

`normalizePath(path, windowsPaths)`：`windowsPaths ? path.replace(/\\/g, "/") : path`。`excludeNestedSources` 与 `executeBatchMove` 加参数并往下传。两个调用方传 `IS_WINDOWS`（`@/lib/platform`）。

- [ ] **Step 4: 跑测试与调用方类型检查**

Run: `pnpm exec vitest run src/modules/explorer/lib/batchMove.test.ts` → PASS；`pnpm check-types` → 干净

- [ ] **Step 5: 提交**

```bash
git add src/modules/explorer/lib/batchMove.ts src/modules/explorer/lib/batchMove.test.ts \
        src/modules/explorer/lib/useFileTree.ts src/modules/explorer/lib/useExplorerDnd.ts
git commit -m "fix(explorer): keep Windows drive roots absolute when finding parents"
```

### Task 2: 复制的路径能直接粘进终端

**Files:**
- Modify: `src/modules/explorer/lib/contextActions.ts`
- Test: `src/modules/explorer/lib/contextActions.test.ts`
- Modify（调用点）: `src/modules/explorer/FileExplorer.tsx`、`src/modules/explorer/ExplorerSearch.tsx`、`src/modules/source-control/SourceControlPanel.tsx`

**Interfaces:**
- Consumes: 现有 `copyToClipboard(text)`
- Produces: `escapeForShell(path: string, isWindows?: boolean): string`、`copyPathToClipboard(path: string, isWindows?: boolean): Promise<void>`

- [ ] **Step 1: 写失败测试**

```ts
it.each(["$(Get-Date).txt", "$variable.txt", "tick`name.txt", "with space.txt", "it's.txt"])(
  "quotes PowerShell %s as a literal",
  (name) => {
    const path = `C:\\Downloads\\${name}`;
    expect(escapeForShell(path, true)).toBe(`'${path.replace(/'/g, "''")}'`);
  },
);
it("leaves a plain Windows path unquoted", () => {
  expect(escapeForShell("C:\\Users\\me\\a.txt", true)).toBe("C:\\Users\\me\\a.txt");
});
it("escapes POSIX shell syntax with backslashes", () => {
  expect(escapeForShell("/tmp/My Folder/a$b.txt", false)).toBe("/tmp/My\\ Folder/a\\$b.txt");
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm exec vitest run src/modules/explorer/lib/contextActions.test.ts`
Expected: FAIL（`escapeForShell` 未导出）

- [ ] **Step 3: 实现**

`WINDOWS_UNQUOTED_SAFE = /^[A-Za-z0-9_.:\\/~+-]+$/`，不安全就 `'…'` 并把 `'` 写成 `''`；POSIX 用 `/([\\\s"'$`!&;|<>()[\]{}*?#~])/g` 前加 `\`。`copyPathToClipboard` = `copyToClipboard(escapeForShell(path))`。把「复制路径」菜单项改成调 `copyPathToClipboard`（三处调用点）。

- [ ] **Step 4: 跑测试**

Run: `pnpm exec vitest run src/modules/explorer/lib/contextActions.test.ts` → PASS

- [ ] **Step 5: 提交**

```bash
git add src/modules/explorer/lib/contextActions.ts src/modules/explorer/lib/contextActions.test.ts \
        src/modules/explorer/FileExplorer.tsx src/modules/explorer/ExplorerSearch.tsx \
        src/modules/source-control/SourceControlPanel.tsx
git commit -m "fix(explorer): quote a copied path so it pastes into the terminal as one argument"
```

### Task 3: 拖进终端的路径按 PowerShell 字面量加引号

**Files:**
- Modify: `src/modules/terminal/lib/quoteShellPath.ts`
- Test: `src/modules/terminal/lib/quoteShellPath.test.ts`

**Interfaces:**
- Consumes: `quoteShellArg(value, windows)`（`src/lib/shellQuote.ts`，已有）
- Produces: `quoteShellPath(path: string, windows?: boolean): string`、`formatDroppedPaths(paths: string[], windows?: boolean): string`

- [ ] **Step 1: 写失败测试**

```ts
it.each(["$(Get-Date).txt", "$variable.txt", "tick`name.txt", "with space.txt", "it's.txt"])(
  "keeps PowerShell %s literal",
  (name) => {
    const path = `C:\\Downloads\\${name}`;
    expect(quoteShellPath(path, true)).toBe(quoteShellArg(path, true));
  },
);
it("leaves a clean Windows drive path unquoted", () => {
  expect(quoteShellPath("C:\\Users\\me\\img.png", true)).toBe("C:\\Users\\me\\img.png");
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm exec vitest run src/modules/terminal/lib/quoteShellPath.test.ts`
Expected: FAIL（Windows 分支给的是双引号）

- [ ] **Step 3: 实现**

`quoteShellPath(path, windows = IS_WINDOWS)`：安全字符直接返回（现有 `SAFE_PATH`），否则 `quoteShellArg(path, windows)`；`formatDroppedPaths` 把 `windows` 传下去。

- [ ] **Step 4: 跑测试**

Run: `pnpm exec vitest run src/modules/terminal/lib/quoteShellPath.test.ts` → PASS

- [ ] **Step 5: 提交**

```bash
git add src/modules/terminal/lib/quoteShellPath.ts src/modules/terminal/lib/quoteShellPath.test.ts
git commit -m "fix(terminal): quote dropped paths as literal shell arguments"
```

### Task 4: 原生拖放坐标在 Windows 下归一化

**Files:**
- Create: `src/lib/nativeDropPoint.ts`
- Test: `src/lib/nativeDropPoint.test.ts`
- Modify: `src/modules/terminal/lib/useTerminalFileDrop.ts`、`src/modules/explorer/lib/useExplorerFileDrop.ts`

**Interfaces:**
- Produces: `nativeDropClientPoint(position: { x: number; y: number }, isWindows: boolean, pixelRatio: number): { x: number; y: number }`

- [ ] **Step 1: 写失败测试**

```ts
it("converts Windows drag coordinates even when the physical point fits inside the viewport", () => {
  expect(nativeDropClientPoint({ x: 300, y: 150 }, true, 1.5)).toEqual({ x: 200, y: 100 });
});
it("leaves logical Cocoa and GTK coordinates unchanged", () => {
  const p = { x: 300, y: 150 };
  expect(nativeDropClientPoint(p, false, 2)).toBe(p);
});
it.each([0, 1, Number.NaN])("preserves coordinates when the scale is %s", (ratio) => {
  const p = { x: 300, y: 150 };
  expect(nativeDropClientPoint(p, true, ratio)).toBe(p);
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm exec vitest run src/lib/nativeDropPoint.test.ts`
Expected: FAIL（模块不存在）

- [ ] **Step 3: 实现**

非 Windows、或 `pixelRatio` 非有限 / ≤0 / ===1 时原样返回 `position`；否则 `{ x: position.x / pixelRatio, y: position.y / pixelRatio }`。两个 hook 里删掉原来的「超出视口才除以 dpr」判断，改调它。

- [ ] **Step 4: 跑测试**

Run: `pnpm exec vitest run src/lib/nativeDropPoint.test.ts src/modules/terminal/lib/useTerminalFileDrop.test.ts` → PASS

- [ ] **Step 5: 提交**

```bash
git add src/lib/nativeDropPoint.ts src/lib/nativeDropPoint.test.ts \
        src/modules/terminal/lib/useTerminalFileDrop.ts src/modules/explorer/lib/useExplorerFileDrop.ts
git commit -m "fix(drag-drop): normalize native Windows drop coordinates"
```

### Task 5: 标签条滚轮按增量单位滚动

**Files:**
- Create: `src/modules/tabs/lib/tabWheel.ts`
- Test: `src/modules/tabs/lib/tabWheel.test.ts`
- Modify: `src/modules/tabs/TabBar.tsx`

**Interfaces:**
- Produces: `tabWheelPixels(event: Pick<WheelEvent, "deltaMode" | "deltaX" | "deltaY" | "ctrlKey" | "metaKey">, viewportWidth: number): number`

- [ ] **Step 1: 写失败测试**

```ts
it("maps pixel and line deltas", () => {
  expect(tabWheelPixels({ deltaMode: 0, deltaX: 0, deltaY: 40, ctrlKey: false, metaKey: false }, 500)).toBe(40);
  expect(tabWheelPixels({ deltaMode: 1, deltaX: 0, deltaY: 3, ctrlKey: false, metaKey: false }, 500)).toBe(48);
  expect(tabWheelPixels({ deltaMode: 2, deltaX: 0, deltaY: 1, ctrlKey: false, metaKey: false }, 500)).toBe(500);
});
it("ignores zoom and horizontal gestures", () => {
  expect(tabWheelPixels({ deltaMode: 0, deltaX: 0, deltaY: 40, ctrlKey: true, metaKey: false }, 500)).toBe(0);
  expect(tabWheelPixels({ deltaMode: 0, deltaX: 60, deltaY: 10, ctrlKey: false, metaKey: false }, 500)).toBe(0);
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm exec vitest run src/modules/tabs/lib/tabWheel.test.ts`
Expected: FAIL（模块不存在）

- [ ] **Step 3: 实现**

`LINE_PIXELS = 16`；`deltaMode` 1 乘 16、2 乘 `viewportWidth`、0 乘 1；`ctrlKey || metaKey || |deltaY| <= |deltaX|` 返回 0；非有限数返回 0。`TabBar` 的 `onWheel` 改用它，并在 `e.defaultPrevented` 时直接返回。

- [ ] **Step 4: 跑测试**

Run: `pnpm exec vitest run src/modules/tabs/lib/tabWheel.test.ts` → PASS

- [ ] **Step 5: 提交**

```bash
git add src/modules/tabs/lib/tabWheel.ts src/modules/tabs/lib/tabWheel.test.ts src/modules/tabs/TabBar.tsx
git commit -m "fix(tabs): honor wheel delta units in the tab strip"
```

### Task 6: 第 1 期收尾（文档与门禁）

- [ ] `CHANGES.md` 的 `2026-12-24` 组补一行，点名上面改到的文件；`docs/` 相关说明同步（如 `docs/ui-conventions.md` 提到快捷键或面板行为时）。
- [ ] 跑 `pnpm check-types`、`pnpm lint`、`pnpm test`、`pnpm build`。
- [ ] 提交 `docs(changes): record the Windows fixes borrowed from upstream`。

---

## 第 2 期：快速打开与 Markdown 实时预览

### Task 7: Ctrl+P 快速打开文件

**Files:**
- Modify: `src/modules/command-palette/types.ts`（`PaletteMode` 加 `"files"`）
- Modify: `src/modules/command-palette/lib/mode.ts`（前缀 `@` → `files`，`MODE_HINTS` 加一项）
- Create: `src/modules/command-palette/hooks/useFileSearch.ts`
- Modify: `src/modules/command-palette/CommandPalette.tsx`（`files` 模式的结果组、空态、回车打开）
- Modify: `src/modules/shortcuts/shortcuts.ts`（`quickOpen.files` = Ctrl+P；`commandPalette.open` = Ctrl+Shift+P；`commandPalette.content` = Ctrl+Shift+H）
- Modify: `src/modules/i18n/messages.ts`（`palette.placeholder.files`、`palette.group.files`、`palette.mode.files`、`shortcut.quickOpen` 中英各一条）
- Test: `src/modules/command-palette/lib/mode.test.ts`（`@foo` 解析为 files 模式）

**Interfaces:**
- Consumes: `fs_search`（模糊搜索，已有）、`openFileTab(path, pin?)`（工作区）
- Produces: `useFileSearch({ enabled, term }): AsyncQueryState<FileHit>`，`FileHit = { path: string; name: string }`

- [ ] **Step 1: 写失败测试**：`parseQuery("@app.tsx")` 得到 `{ mode: "files", term: "app.tsx" }`；`parseQuery("app.tsx")` 仍是 `commands`。
- [ ] **Step 2: 跑测试确认失败**（`pnpm exec vitest run src/modules/command-palette/lib/mode.test.ts`）。
- [ ] **Step 3: 实现**：`useFileSearch` 调 `fs_search({ root: 工作区根, query: term, limit: 50 })`，把结果映射成 `FileHit`；`CommandPalette` 在 `files` 模式下渲染 `CommandGroup`（标题 `palette.group.files`），选中时去掉 `:行号` 后调 `openFileTab`；空工作区给空态文案。
- [ ] **Step 4: 跑测试**：`pnpm exec vitest run src/modules/command-palette` → PASS。
- [ ] **Step 5: 提交**：`feat(palette): open a file by name with Ctrl+P`。

### Task 8: Markdown 预览随磁盘变化重载

**Files:**
- Modify: `src/modules/markdown/MarkdownPreviewPane.tsx`
- Test: `src/modules/markdown/MarkdownPreviewPane.test.tsx`（新建）

**Interfaces:**
- Consumes: `watchAdd([], [path])` / `watchRemove([], [path])` / `listenFsChanged`（`src/modules/explorer/lib/watch.ts`）

- [ ] **Step 1: 写失败测试**：挂载面板、读文件一次；触发 `listenFsChanged` 回调带该路径时，再调一次 `fs_read_file`，且滚动容器 `scrollTop` 保持不变。
- [ ] **Step 2: 跑测试确认失败**。
- [ ] **Step 3: 实现**：`useEffect` 里 `watchAdd([], [path])` 并 `listenFsChanged`，回调命中该路径就重读；卸载时 `watchRemove` 并取消监听；重读前记下 `scrollTop`，重读后恢复。
- [ ] **Step 4: 跑测试** → PASS。
- [ ] **Step 5: 提交**：`feat(markdown): reload the preview when the file changes on disk`。

### Task 9: 第 2 期收尾（文档与门禁）

- [ ] `CHANGES.md`、`docs/architecture.md`（命令面板模式）、`docs/ui-conventions.md`（快捷键）同步。
- [ ] 跑四项前端门禁，提交 `docs(changes): record quick open and the live markdown preview`。

---

## 第 3 期：终端输入与 Nerd Font 渲染（开工前展开成独立计划）

上游参照：`64734180`（键盘/IME/粘贴/滚轮）、`96d64fae`（渲染/字体/Nerd Font）、`dd4f9dc2`（按需加载）、`d7e32cb6`（Num Lock 导航键）、`fb4b6438`（大粘贴分片）。

- **Task 10**：`GhosttyInputController` 的键盘编码（legacy/kitty、Shift 符号、AltGr、死键）与测试。
- **Task 11**：IME 组合期间保持锚定；`useGhosttyTerminalSession` 大粘贴分片写入。
- **Task 12**：滚轮按行 + 备选屏滚动；trackpad 增量累计。
- **Task 13**：Nerd Font 字形摆放（Powerline 分隔符满格、双格规则）与随包 Symbols Nerd Font。
- **Task 14**：稀有字形/搜索/诊断拆包懒加载，`pnpm size` 与 `dist-budget.test.ts` 同步。

**验收**：终端相关测试全绿；`pnpm size` 不超预算；Windows 上手动验一次 IME 与 Nerd Font。

## 第 4 期：Git 块/行级操作与每回合检查点（开工前展开成独立计划）

上游参照：`ac94eb0a`（review/worktree/checkpoint 后端）、`290d9182`、`66f205d2`。

- **Task 15**：Rust 侧 diff 范围（未提交/暂存/未暂存/分支区间/某次提交/检查点）与结构化 hunk，含纯函数 patch 构建器与模糊测试。
- **Task 16**：按文件/块/行 stage、unstage、revert 的命令与测试。
- **Task 17**：私有索引检查点（`refs/verta/checkpoints`），恢复前先打安全 ref，不碰用户 index/HEAD/hooks。
- **Task 18**：仓库变化防抖监听事件与前端「自上次查看以来」的审阅面板。

**验收**：`cargo test --lib` 与新增集成测试全绿；不改变用户仓库的 index/HEAD/hooks（有测试证明）；界面能按块撤销并回到某个检查点。
